//! Preserve the Opus 48 kHz sample clock across coarse WebM timestamps.
use super::{element, remux, Bytes, Detected, MkvReader, MkvTrack, Packet, TrunEntry, CLUSTER};
use mp4_atom::{Audio, Codec, Dops, Opus};
use symphonia_common::xiph::audio::opus::OpusHead;
use symphonia_core::{
    codecs::audio::well_known::CODEC_ID_OPUS, formats::FormatReader, io::BufReader,
};

const RATE: u32 = 48000;

#[derive(Clone)]
pub(super) struct Clock {
    skip: u16,
    scale: u32,
    pub(super) next: Option<u64>,
}

pub(super) fn initialization(mkv: &MkvReader<'_>, track: &MkvTrack) -> Option<(Bytes, Detected)> {
    let params = track.codec_params.as_ref()?.audio()?;
    let extra = params.extra_data.as_deref()?;
    if params.codec != CODEC_ID_OPUS || extra.get(18) != Some(&0) || track.id == 0 {
        return None;
    }
    let head = OpusHead::read(&mut BufReader::new(extra), 1).ok()?;
    let channels = u8::try_from(head.channels.count()).ok()?;
    let codec = Codec::Opus(Opus {
        audio: Audio {
            data_reference_index: 1,
            channel_count: channels.into(),
            sample_size: 16,
            sample_rate: 48000u16.into(),
        },
        dops: Dops {
            output_channel_count: channels,
            pre_skip: head.pre_skip,
            input_sample_rate: head.original_sample_rate,
            output_gain: head.gain,
            channel_mapping: None,
        },
        btrt: None,
    });
    let base = track.time_base?;
    if base.numer.get() != 1 {
        return None;
    }
    let duration = mkv
        .media_info()
        .duration
        .and_then(|d| d.get().checked_mul(RATE.into()))
        .map(|t| t / u64::from(base.denom.get()));
    let bytes = remux::initialization(track.id, RATE, duration, codec, None)?;
    Some((
        bytes,
        Detected::Opus(Clock {
            skip: head.pre_skip,
            scale: base.denom.get(),
            next: None,
        }),
    ))
}

// RFC 6716 §3.1. WebM BlockDuration is optional and rounded to whole ticks.
fn samples(data: &[u8]) -> Option<u32> {
    let config = data.first()? >> 3;
    let frame = match config {
        0..=11 => [480, 960, 1920, 2880][usize::from(config & 3)],
        12..=15 => [480, 960][usize::from(config & 1)],
        _ => 120 << (config & 3),
    };
    let count = match data[0] & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => data.get(1)? & 63,
    };
    let n = frame * u32::from(count);
    (1..=5760).contains(&n).then_some(n)
}

// Symphonia demuxes the packets but does not expose BlockGroup DiscardPadding.
fn child<'a>(input: &mut &'a [u8]) -> Option<(u32, &'a [u8])> {
    let (id, len, prefix) = element(input)??;
    let (item, rest) = input.split_at(len);
    *input = rest;
    Some((id, &item[prefix..]))
}

// A Block or SimpleBlock starts with the EBML variable-length track number.
fn track_number(block: &[u8]) -> Option<u32> {
    let n = block.first()?.leading_zeros() as usize + 1;
    if n > 8 {
        return None;
    }
    let raw = block
        .get(..n)?
        .iter()
        .fold(0u64, |v, &b| (v << 8) | u64::from(b));
    u32::try_from(raw ^ (1u64 << (7 * n))).ok()
}

fn end_padding(mut cluster: &[u8], audio: u32) -> Option<u32> {
    let (CLUSTER, mut body) = child(&mut cluster)? else {
        return None;
    };
    let mut padding = None;
    while !body.is_empty() {
        let (id, mut group) = child(&mut body)?;
        if id == 0xa3 && padding.is_some() && track_number(group)? == audio {
            return None;
        }
        if id != 0xa0 {
            continue;
        }
        let mut track = None;
        let mut discard = None;
        while !group.is_empty() {
            let (field, value) = child(&mut group)?;
            match field {
                0xa1 if track.is_none() => track = Some(track_number(value)?),
                0x75a2 if discard.is_none() => discard = Some(value),
                0xa1 | 0x75a2 => return None,
                _ => (),
            }
        }
        if track? != audio {
            continue;
        }
        if padding.is_some() {
            return None;
        }
        if let Some(value) = discard {
            if value.len() > 8 || value.first()? & 0x80 != 0 {
                return None;
            }
            let ns = value.iter().fold(0u128, |n, &b| (n << 8) | u128::from(b));
            padding =
                Some(u32::try_from((ns * u128::from(RATE) + 500_000_000) / 1_000_000_000).ok()?);
        }
    }
    Some(padding.unwrap_or(0))
}

impl Clock {
    pub(super) fn fragment(
        &mut self,
        id: u32,
        packets: Vec<Packet>,
        cluster: &[u8],
        sequence: u32,
    ) -> Option<Bytes> {
        // CodecDelay and block timestamps round independently to WebM ticks.
        let tolerance = 2 * u64::from(RATE.div_ceil(self.scale));
        let mut entries = Vec::new();
        let mut data = Vec::new();
        let mut first = None;
        let mut next = self.next.unwrap_or(0);
        for packet in packets {
            let pts = packet.pts.get().checked_mul(RATE.into())? / i64::from(self.scale);
            let dts = pts.checked_add(self.skip.into())?;
            if i128::from(dts).abs_diff(next.into()) > tolerance.into() {
                if first.is_some() {
                    return None;
                }
                next = dts.try_into().ok()?;
            }
            first.get_or_insert(next);
            let duration = samples(&packet.data)?;
            next = next.checked_add(duration.into())?;
            entries.push(TrunEntry {
                duration: Some(duration),
                size: Some(packet.data.len().try_into().ok()?),
                flags: Some(0x02000000),
                cts: None,
            });
            data.extend_from_slice(&packet.data);
        }
        let padding = end_padding(cluster, id)?;
        let last = entries.last_mut()?;
        last.duration = Some(last.duration?.checked_sub(padding).filter(|&d| d > 0)?);
        self.next = Some(next.checked_sub(padding.into())?);
        remux::fragment(id, sequence, first?, entries, &data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toc_limits_packets_to_120_ms() {
        assert_eq!(samples(&[0x80]), Some(120));
        assert_eq!(samples(&[0x19]), Some(5760));
        assert_eq!(samples(&[0x62]), Some(960));
        assert_eq!(samples(&[0x83, 0xb0]), Some(5760));
        for data in [&[][..], &[3], &[3, 0], &[0x83, 49], &[0x1b, 3]] {
            assert_eq!(samples(data), None);
        }
    }

    #[test]
    fn reject_leading_or_interior_padding() {
        // A 1 ms audio discard followed by a video block is valid.
        let mut cluster = [
            0x1f, 0x43, 0xb6, 0x75, 0x8e, 0xa0, 0x89, 0xa1, 0x81, 0x82, 0x75, 0xa2, 0x83, 0x0f,
            0x42, 0x40, 0xa3, 0x81, 0x81,
        ];
        assert_eq!(end_padding(&cluster, 2), Some(48));
        assert_eq!(end_padding(&cluster, 1), Some(0));
        cluster[18] = 0x82;
        assert_eq!(end_padding(&cluster, 2), None);
        cluster[18] = 0x81;
        cluster[13] = 0xff;
        assert_eq!(end_padding(&cluster, 2), None);
    }
}
