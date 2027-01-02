//! Package clear WebCodecs chunks in decode order for the MP4 append path.
//! The supported codecs have no presentation reordering in this mode.
use super::{remux, Presentation, TimeRange, LIMIT, MAX_SEGMENTS};
use mp4_atom::{Codec, Dops, TrunEntry, Visual, Vp09, VpcC};
use symphonia_core::io::{BitReaderLtr, ReadBitsLtr};

#[derive(Clone, Copy)]
pub enum ChunkConfig {
    Vp9 { level: u8 },
    Opus { channels: u8 },
}

pub struct EncodedChunk {
    pub key: bool,
    pub timestamp_us: u64,
    pub duration_us: u32,
    pub data: Vec<u8>,
}

// VP9 uncompressed key frame header, profile 0 (8-bit 4:2:0).
fn vp9(data: &[u8], level: u8) -> Option<Codec> {
    let mut bits = BitReaderLtr::new(data.get(1..)?);
    if bits.read_bits_leq32(24).ok()? != 0x498342 || bits.read_bits_leq32(3).ok()? == 7 {
        return None;
    }
    let full = bits.read_bits_leq32(1).ok()? != 0;
    let mut dimension = || u16::try_from(bits.read_bits_leq32(16).ok()? + 1).ok();
    Some(Codec::Vp09(Vp09 {
        visual: Visual {
            width: dimension()?,
            height: dimension()?,
            ..Default::default()
        },
        vpcc: VpcC {
            level,
            chroma_subsampling: 1,
            video_full_range_flag: full,
            ..Default::default()
        },
        ..Default::default()
    }))
}

impl Presentation {
    /// Append a homogeneous sequence with explicit microsecond timestamps.
    /// Validate and package the entire batch before publishing any part of it.
    pub fn append_encoded(
        &self,
        config: ChunkConfig,
        chunks: &[EncodedChunk],
        window: TimeRange,
    ) -> Option<()> {
        if chunks.is_empty() || chunks.len() > MAX_SEGMENTS {
            return None;
        }
        let (kind, id, scale) = match config {
            ChunkConfig::Vp9 { .. } => ("video", 1, 1_000_000),
            ChunkConfig::Opus { channels: 1 | 2 } => ("audio", 2, 48_000),
            _ => return None,
        };
        let mut state = self.0.lock().ok()?;
        let track = state.tracks.get(kind);
        let id = track
            .and_then(|t| t.init.as_ref())
            .map_or(id, |init| init.defaults.track_id);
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
            let codec = match config {
                ChunkConfig::Vp9 { level } => {
                    let tag = chunk.data[0];
                    if tag & 0xf8 != 0x80 || chunk.key != (tag & 4 == 0) {
                        return None;
                    }
                    if chunk.key {
                        Some(vp9(&chunk.data, level)?)
                    } else {
                        None
                    }
                }
                ChunkConfig::Opus { channels } => {
                    if !chunk.key || remux::opus_samples(&chunk.data)? != duration {
                        return None;
                    }
                    (i == 0).then(|| {
                        remux::opus(Dops {
                            output_channel_count: channels,
                            pre_skip: 0,
                            input_sample_rate: scale,
                            output_gain: 0,
                            channel_mapping: None,
                        })
                    })
                }
            };
            if let Some(codec) = codec {
                let dimensions = codec.visual().map(|v| (v.width, v.height));
                bytes
                    .extend_from_slice(&remux::initialization(id, scale, None, codec, dimensions)?);
            }
            let entry = TrunEntry {
                size: Some(chunk.data.len().try_into().ok()?),
                duration: Some(duration),
                flags: Some(if chunk.key { 0x02000000 } else { 0x01010000 }),
                cts: None,
            };
            sequence = sequence.checked_add(1)?;
            bytes.extend_from_slice(&remux::fragment(
                id,
                sequence,
                first,
                vec![entry],
                &chunk.data,
            )?);
        }
        Self::append_locked(&mut state, kind, &bytes, window, super::InputFormat::Mp4)?;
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
    }
}
