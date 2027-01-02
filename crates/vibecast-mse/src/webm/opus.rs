//! Preserve the Opus 48 kHz sample clock across coarse WebM timestamps.
use super::remux::opus_samples as samples;
use super::{remux, Bytes, Detected, MkvReader, MkvTrack, Packet, TrunEntry};
use symphonia_core::{codecs::audio::well_known::CODEC_ID_OPUS, formats::FormatReader};

const RATE: u32 = 48000;

#[derive(Clone)]
pub(super) struct Clock {
    skip: u16,
    kid: Option<[u8; 16]>,
    scale: u32,
    pub(super) next: Option<u64>,
}

pub(super) fn initialization(
    mkv: &MkvReader<'_>,
    track: &MkvTrack,
    kid: Option<[u8; 16]>,
) -> Option<(Bytes, Detected)> {
    let params = track.codec_params.as_ref()?.audio()?;
    let extra = params.extra_data.as_deref()?;
    if params.codec != CODEC_ID_OPUS || track.id == 0 {
        return None;
    }
    let dops = remux::opus_head(extra)?;
    let skip = dops.pre_skip;
    let codec = remux::opus(dops);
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
            skip,
            kid,
            scale: base.denom.get(),
            next: None,
        }),
    ))
}

fn end_padding(cluster: &[u8], audio: u32) -> Option<u32> {
    let ns = u128::from(super::end_padding_ns(cluster, audio)?);
    u32::try_from((ns * u128::from(RATE) + 500_000_000) / 1_000_000_000).ok()
}

// Full-sample encryption hides the Opus TOC. Use the block duration or
// the following timestamp. Opus packets span multiples of 2.5 ms, while
// WebM rounds block boundaries to track ticks.
fn packet_samples(ticks: u64, scale: u32) -> Option<u32> {
    let scale = u64::from(scale);
    if scale < 1000 {
        return None;
    }
    let scaled = ticks.checked_mul(400)?;
    let units = scaled.checked_add(scale / 2)? / scale;
    // The difference between two rounded timestamps can be off by one tick.
    if !(1..=48).contains(&units) || scaled.abs_diff(units * scale) > 400 {
        return None;
    }
    Some(units as u32 * 120)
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
        let mut entries = Vec::with_capacity(packets.len());
        let mut data = Vec::with_capacity(packets.len());
        let mut first = None;
        let mut next = self.next.unwrap_or(0);
        let mut records = Vec::new();
        let mut packets = packets.iter().peekable();
        while let Some(packet) = packets.next() {
            let pts = packet.pts.get().checked_mul(RATE.into())? / i64::from(self.scale);
            let dts = pts.checked_add(self.skip.into())?;
            if i128::from(dts).abs_diff(next.into()) > tolerance.into() {
                if first.is_some() {
                    return None;
                }
                next = dts.try_into().ok()?;
            }
            first.get_or_insert(next);
            let (duration, payload) = if let Some(key_id) = self.kid {
                let [1, rest @ ..] = packet.data.as_ref() else {
                    return None;
                };
                let (iv, payload) = rest.split_at_checked(8)?;
                if payload.is_empty() {
                    return None;
                }
                let ticks = if packet.dur.get() != 0 {
                    packet.dur.get()
                } else {
                    packets
                        .peek()?
                        .pts
                        .get()
                        .checked_sub(packet.pts.get())?
                        .try_into()
                        .ok()?
                };
                let duration = packet_samples(ticks, self.scale)?;
                records.push((
                    crate::CencSample {
                        key_id,
                        iv: iv.to_vec(),
                        subsamples: Vec::new(),
                    },
                    payload.len(),
                ));
                (duration, payload)
            } else {
                (samples(&packet.data)?, packet.data.as_ref())
            };
            next = next.checked_add(duration.into())?;
            entries.push(TrunEntry {
                duration: Some(duration),
                size: Some(payload.len().try_into().ok()?),
                flags: Some(0x02000000),
                cts: None,
            });
            data.push(payload);
        }
        let padding = end_padding(cluster, id)?;
        let last = entries.last_mut()?;
        last.duration = Some(last.duration?.checked_sub(padding).filter(|&d| d > 0)?);
        self.next = Some(next.checked_sub(padding.into())?);
        super::encode(id, sequence, first?, entries, &data, &records)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypted_duration_requires_unambiguous_packet_timing() {
        assert_eq!(packet_samples(2, 1000), Some(120));
        assert_eq!(packet_samples(3, 1000), Some(120));
        assert_eq!(packet_samples(21, 1000), Some(960));
        assert_eq!(packet_samples(0, 1000), None);
        assert_eq!(packet_samples(123, 1000), None);
        assert_eq!(packet_samples(1, 100), None);
        assert_eq!(packet_samples(900, 48000), None);
        assert_eq!(packet_samples(u64::MAX, 48000), None);
    }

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
