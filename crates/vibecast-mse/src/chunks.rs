//! Package WebCodecs chunks in decode order for the MP4 append path.
//! The supported codecs have no presentation reordering in this mode.
use super::{remux, CencSample, Presentation, TimeRange, LIMIT, MAX_SEGMENTS};
use mp4_atom::{Codec, Dops, Encode, TrunEntry, Visual, Vp09, VpcC};
use symphonia_core::io::{BitReaderLtr, ReadBitsLtr};

#[derive(Clone, Copy)]
pub enum ChunkConfig<'a> {
    Vp9 {
        level: u8,
        coded_size: Option<(u16, u16)>,
    },
    Opus {
        channels: u8,
    },
    OpusHead {
        channels: u8,
        description: &'a [u8],
    },
}

impl ChunkConfig<'_> {
    /// Check the Opus identification header before creating a SourceBuffer.
    pub fn supports_opus_header(channels: u8, description: &[u8]) -> bool {
        remux::opus_head(description).is_some_and(|dops| {
            dops.output_channel_count == channels && dops.encode(&mut Vec::new()).is_ok()
        })
    }
}

pub struct EncodedChunk {
    pub key: bool,
    pub timestamp_us: u64,
    pub duration_us: u32,
    pub data: Vec<u8>,
    pub protection: Option<CencSample>,
}

// VP9 uncompressed key frame header, profile 0 (8-bit 4:2:0).
fn vp9(data: &[u8], level: u8) -> Option<Codec> {
    let mut bits = BitReaderLtr::new(data.get(1..)?);
    if bits.read_bits_leq32(24).ok()? != 0x498342 || bits.read_bits_leq32(3).ok()? == 7 {
        return None;
    }
    let full = bits.read_bits_leq32(1).ok()? != 0;
    let mut dimension = || u16::try_from(bits.read_bits_leq32(16).ok()? + 1).ok();
    Some(video(level, (dimension()?, dimension()?), full))
}

fn video(level: u8, (width, height): (u16, u16), full: bool) -> Codec {
    Codec::Vp09(Vp09 {
        visual: Visual {
            width,
            height,
            ..Default::default()
        },
        vpcc: VpcC {
            level,
            chroma_subsampling: 1,
            video_full_range_flag: full,
            ..Default::default()
        },
        ..Default::default()
    })
}

impl Presentation {
    /// Append a homogeneous sequence with explicit microsecond timestamps.
    /// Validate and package the entire batch before publishing any part of it.
    pub fn append_encoded(
        &self,
        config: ChunkConfig<'_>,
        chunks: &[EncodedChunk],
        window: TimeRange,
    ) -> Option<()> {
        if chunks.is_empty() || chunks.len() > MAX_SEGMENTS {
            return None;
        }
        let (kind, id, scale) = match config {
            ChunkConfig::Vp9 { .. } => ("video", 1, 1_000_000),
            ChunkConfig::Opus { channels: 1 | 2 } | ChunkConfig::OpusHead { .. } => {
                ("audio", 2, 48_000)
            }
            _ => return None,
        };
        let mut state = self.0.lock().ok()?;
        let track = state.tracks.get(kind);
        let id = track
            .and_then(|t| t.init.as_ref())
            .map_or(id, |init| init.defaults.track_id);
        let mut protection = track
            .and_then(|t| t.init.as_ref())
            .and_then(|i| i.protection.as_ref())
            .map(|p| p.identity());
        let mut sequence = track.map_or(0, |t| t.chunk_sequence);
        let mut bytes = Vec::new();
        for (i, chunk) in chunks.iter().enumerate() {
            if chunk.data.is_empty()
                || chunk.duration_us == 0
                || chunk.data.len() > LIMIT.checked_sub(bytes.len())?
            {
                return None;
            }
            let ticks = |us: u64| {
                us.checked_mul(u64::from(scale))?
                    .checked_add(500_000)?
                    .checked_div(1_000_000)
            };
            let first = ticks(chunk.timestamp_us)?;
            let duration = u32::try_from(ticks(chunk.duration_us.into())?).ok()?;
            let sample = chunk.protection.as_ref();
            let identity = sample.map(|s| (s.key_id, s.iv.len()));
            if !chunk.key && identity.is_some() != protection.is_some() {
                return None;
            }
            let clear = match sample {
                None => chunk.data.as_slice(),
                Some(s) => chunk
                    .data
                    .get(..s.subsamples.first().map_or(0, |pair| usize::from(pair.0)))?,
            };
            let codec = match config {
                ChunkConfig::Vp9 { level, coded_size } => {
                    if let Some(&tag) = clear.first() {
                        if tag & 0xf8 != 0x80 || chunk.key != (tag & 4 == 0) {
                            return None;
                        }
                    }
                    if !chunk.key {
                        None
                    } else if clear.len() >= 9 {
                        let codec = vp9(clear, level)?;
                        let v = codec.visual()?;
                        if coded_size.is_some_and(|s| s != (v.width, v.height)) {
                            return None;
                        }
                        Some(codec)
                    } else if sample.is_some() {
                        // Never interpret ciphertext as a VP9 frame header.
                        let (w, h) = coded_size?;
                        if w == 0 || h == 0 {
                            return None;
                        }
                        Some(video(level, (w, h), false))
                    } else {
                        return None;
                    }
                }
                ChunkConfig::Opus { channels } | ChunkConfig::OpusHead { channels, .. } => {
                    // Opus code 3 carries the packet frame count in a second byte.
                    let header_visible = clear
                        .first()
                        .is_some_and(|tag| tag & 3 != 3 || clear.len() >= 2);
                    if !chunk.key
                        || !matches!(duration, 120..=5760)
                        || duration % 120 != 0
                        || ((sample.is_none() || header_visible)
                            && remux::opus_samples(clear)? != duration)
                    {
                        return None;
                    }
                    if i == 0 || identity != protection {
                        let dops = if let ChunkConfig::OpusHead { description, .. } = config {
                            remux::opus_head(description)
                                .filter(|d| d.output_channel_count == channels)?
                        } else {
                            Dops {
                                output_channel_count: channels,
                                pre_skip: 0,
                                input_sample_rate: scale,
                                output_gain: 0,
                                channel_mapping: None,
                            }
                        };
                        Some(remux::opus(dops))
                    } else {
                        None
                    }
                }
            };
            if let Some(codec) = codec {
                let dimensions = codec.visual().map(|v| (v.width, v.height));
                let init = remux::initialization(id, scale, None, codec, dimensions)?;
                if let Some(sample) = sample {
                    bytes.extend(CencSample::initialization(
                        &init,
                        &sample.key_id,
                        sample.iv.len(),
                    )?);
                } else {
                    bytes.extend_from_slice(&init);
                }
                protection = identity;
            }
            let entry = TrunEntry {
                size: Some(chunk.data.len().try_into().ok()?),
                duration: Some(duration),
                flags: Some(if chunk.key { 0x02000000 } else { 0x01010000 }),
                cts: None,
            };
            sequence = sequence.checked_add(1)?;
            let mut moof = remux::movie_fragment(id, sequence, first, vec![entry]);
            if let Some(sample) = sample {
                sample.attach(&mut moof.traf[0], chunk.data.len(), protection?)?;
            }
            bytes.extend_from_slice(&super::trim::encode_fragment(moof, &chunk.data)?);
        }
        Self::append_locked(
            &mut state,
            kind,
            bytes.into(),
            window,
            super::InputFormat::Mp4,
        )?;
        state.tracks.get_mut(kind)?.chunk_sequence = sequence;
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn opus_batch_uses_packet_clock_and_rejects_invalid_durations() {
        let p = Presentation::default();
        let config = ChunkConfig::Opus { channels: 2 };
        let packet = |timestamp_us, duration_us| EncodedChunk {
            key: true,
            timestamp_us,
            duration_us,
            data: vec![0xfc, 0xff, 0xfe],
            protection: None,
        };
        let window = TimeRange { start: 0., end: 1. };
        assert!(p
            .append_encoded(config, &[packet(0, 20000), packet(20000, 10000)], window)
            .is_none());
        assert!(p.ranges("audio").is_empty());
        p.append_encoded(config, &[packet(0, 20000), packet(20000, 20000)], window)
            .unwrap();
        assert_eq!(p.ranges("audio"), [0., 0.04]);
        assert!(p.remove("audio", 0., 0.02));
        assert_eq!(p.ranges("audio"), [0.02, 0.04]);
        let last = p.read("audio-960.m4s").unwrap().0;
        assert!(p.remove("audio", 0.02, 0.04));
        assert!(p.read("audio.mp4").is_some());
        // The long-lived init must not pin the removed packet batch.
        assert!(last.is_unique());
    }
}
