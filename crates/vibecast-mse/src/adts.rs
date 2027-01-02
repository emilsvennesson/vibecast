//! W3C MPEG audio byte streams. ADTS headers delimit complete AAC access
//! units. Each output run starts at zero and the sequence clock places it.
use super::{remux, Bytes, BytesMut, TimeRange, Timeline, Track, LIMIT};
use mp4_atom::{esds::DecoderSpecific, Audio, Codec, Esds, Mp4a, TrunEntry};
use symphonia_common::mpeg::audio::{get_mpeg4_audio_sample_rate_by_index, Mpeg4AudioSampleRate};

#[derive(Clone, Default)]
pub(super) struct Input {
    pending: BytesMut,
    config: Option<Config>,
    sequence: u32,
}

#[derive(Clone, Copy, PartialEq)]
struct Config {
    frequency: u8,
    channels: u8,
}

impl Config {
    fn initialization(self) -> Option<Bytes> {
        let Mpeg4AudioSampleRate::SampleRate(rate) =
            get_mpeg4_audio_sample_rate_by_index(self.frequency.into())
        else {
            return None;
        };
        let mut esds = Esds::default();
        esds.es_desc.es_id = 1;
        let decoder = &mut esds.es_desc.dec_config;
        decoder.object_type_indication = 0x40;
        decoder.stream_type = 5;
        decoder.dec_specific = Some(DecoderSpecific {
            profile: 2,
            freq_index: self.frequency,
            chan_conf: self.channels,
            ..Default::default()
        });
        let codec = Codec::Mp4a(Mp4a {
            audio: Audio {
                data_reference_index: 1,
                channel_count: self.channels.into(),
                sample_size: 16,
                sample_rate: u16::try_from(rate).ok()?.into(),
            },
            esds,
            btrt: None,
            taic: None,
        });
        remux::initialization(1, rate, None, codec, None)
    }
}

impl Input {
    pub fn len(&self) -> usize {
        self.pending.len()
    }
    pub fn abort(&mut self) -> usize {
        std::mem::take(&mut self.pending).len()
    }

    // Consume metadata even when it occurs between two audio frames.
    fn next(&mut self) -> Option<Option<Bytes>> {
        let mut samples = Vec::new();
        let mut data = Vec::new();
        while self.pending.len() >= 7 && samples.len() < 48 {
            let b = &self.pending[..];
            let skip = if b.starts_with(b"TAG") {
                128
            } else if b.starts_with(b"ID3") {
                if b.len() < 10 {
                    break;
                }
                let mut size = 0;
                for &byte in &b[6..10] {
                    if byte >= 128 {
                        return None;
                    }
                    size = size * 128 + usize::from(byte);
                }
                size + if b[3] == 4 && b[5] & 16 != 0 { 20 } else { 10 }
            } else if b.starts_with(b"ICY ") {
                let Some(end) = b.windows(4).position(|w| w == b"\r\n\r\n") else {
                    if b.len() > 65536 {
                        return None;
                    }
                    break;
                };
                end + 4
            } else {
                // One AAC-LC raw_data_block per frame, mono or stereo.
                let config = Config {
                    frequency: (b[2] >> 2) & 15,
                    channels: (b[2] & 1) << 2 | b[3] >> 6,
                };
                let header = if b[1] & 1 == 0 { 9 } else { 7 };
                let size =
                    usize::from(u16::from_be_bytes([b[3] & 3, b[4]])) * 8 + usize::from(b[5] >> 5);
                if b[0] != 255
                    || b[1] & 0xf6 != 0xf0
                    || b[2] >> 6 != 1
                    || b[6] & 3 != 0
                    || !matches!(config.channels, 1 | 2)
                    || size <= header
                {
                    return None;
                }
                if self.config != Some(config) {
                    if !samples.is_empty() {
                        break;
                    }
                    let init = config.initialization()?;
                    self.config = Some(config);
                    return Some(Some(init));
                }
                if size > b.len() {
                    break;
                }
                data.extend_from_slice(&b[header..size]);
                samples.push(TrunEntry {
                    size: Some((size - header) as u32),
                    duration: Some(1024),
                    flags: Some(0x02000000),
                    cts: None,
                });
                size
            };
            if skip > LIMIT {
                return None;
            }
            if skip > b.len() {
                break;
            }
            let _ = self.pending.split_to(skip);
        }
        if samples.is_empty() {
            return Some(None);
        }
        self.sequence = self.sequence.wrapping_add(1);
        Some(Some(remux::fragment(1, self.sequence, 0, samples, &data)?))
    }
}

impl Track {
    pub(super) fn append_adts(
        &mut self,
        data: &[u8],
        window: TimeRange,
        timeline: &mut Timeline,
        used: &mut usize,
    ) -> Option<()> {
        self.adts.pending.extend_from_slice(data);
        loop {
            let before = self.adts.len();
            let next = self.adts.next();
            *used -= before - self.adts.len();
            let Some(bytes) = next? else { return Some(()) };
            if bytes.len() > LIMIT - *used {
                return None;
            }
            *used += bytes.len();
            self.append("audio", &bytes, window, timeline, used)?;
            if let Some((end, duration, scale)) = self.last_decode {
                timeline.offset = (end + u64::from(duration)) as f64 / f64::from(scale);
            }
        }
    }
}
