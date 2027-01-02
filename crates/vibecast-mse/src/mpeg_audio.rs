//! W3C MPEG audio byte streams. ADTS and Layer III frames delimit access
//! units. Each output run starts at zero and the sequence clock places it.
use super::{remux, Bytes, BytesMut, TimeRange, Timeline, Track, LIMIT};
use mp4_atom::{esds::DecoderSpecific, Audio, Codec, Esds, Mp4a, TrunEntry};
use symphonia_bundle_mp3::MpaReader;
use symphonia_common::mpeg::audio::{
    get_mpeg4_audio_channels_by_config_index, get_mpeg4_audio_sample_rate_by_index,
    Mpeg4AudioChannels, Mpeg4AudioSampleRate,
};
use symphonia_core::{
    codecs::audio::well_known::CODEC_ID_MP3,
    formats::FormatReader,
    io::{MediaSourceStream, ReadBytes, ReadOnlySource},
};

#[derive(Clone, Default)]
pub(super) struct Input {
    pending: BytesMut,
    config: Option<Config>,
    sequence: u32,
    // VBR streams typically cycle through a few frame headers. Reuse
    // Symphonia's packet layout without reopening a reader for every frame.
    layouts: std::collections::BTreeMap<[u8; 4], Frame>,
}

#[derive(Clone, Copy)]
pub(super) enum Format {
    Adts,
    Mp3,
}

#[derive(Clone, Copy, PartialEq)]
enum Config {
    Aac { frequency: u8, layout: u8 },
    Mp3 { rate: u32, channels: u8 },
}

impl Config {
    fn initialization(self) -> Option<Bytes> {
        let mut esds = Esds::default();
        esds.es_desc.es_id = 1;
        let decoder = &mut esds.es_desc.dec_config;
        decoder.stream_type = 5;
        let (rate, channels) = match self {
            Self::Aac { frequency, layout } => {
                let Mpeg4AudioChannels::Channels(channels) =
                    get_mpeg4_audio_channels_by_config_index(layout.into())
                else {
                    return None;
                };
                let Mpeg4AudioSampleRate::SampleRate(rate) =
                    get_mpeg4_audio_sample_rate_by_index(frequency.into())
                else {
                    return None;
                };
                decoder.object_type_indication = 0x40;
                decoder.dec_specific = Some(DecoderSpecific {
                    profile: 2,
                    freq_index: frequency,
                    chan_conf: layout,
                    ..Default::default()
                });
                (rate, u16::try_from(channels.count()).ok()?)
            }
            Self::Mp3 { rate, channels } => {
                decoder.object_type_indication = if rate >= 32000 { 0x6b } else { 0x69 };
                (rate, u16::from(channels))
            }
        };
        let codec = Codec::Mp4a(Mp4a {
            audio: Audio {
                data_reference_index: 1,
                channel_count: channels,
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

#[derive(Clone, Copy)]
struct Frame {
    config: Config,
    size: usize,
    header: usize,
    duration: u32,
}

fn adts(b: &[u8]) -> Option<Frame> {
    let frequency = (b[2] >> 2) & 15;
    let layout = (b[2] & 1) << 2 | b[3] >> 6;
    let header = if b[1] & 1 == 0 { 9 } else { 7 };
    let size = usize::from(u16::from_be_bytes([b[3] & 3, b[4]])) * 8 + usize::from(b[5] >> 5);
    if b[0] != 255
        || b[1] & 0xf6 != 0xf0
        || b[2] >> 6 != 1
        || b[6] & 3 != 0
        || layout == 0 // Layout is supplied by an in-band program config element.
        || size <= header
    {
        return None;
    }
    Some(Frame {
        config: Config::Aac { frequency, layout },
        size,
        header,
        duration: 1024,
    })
}

// Symphonia validates a new stream against the following header when one
// is available. Bound the reader at a possible metadata or format change
// so that a complete final packet is also accepted on its own.
fn mp3(
    b: &[u8],
    layouts: &mut std::collections::BTreeMap<[u8; 4], Frame>,
) -> Option<Option<Frame>> {
    let key = *b.first_chunk::<4>()?;
    if let Some(frame) = layouts.get(&key) {
        if b.len() < frame.size {
            return Some(None);
        }
        // Headers alone do not distinguish a Xing/Info or VBRI packet.
        if !b[..frame.size.min(40)]
            .windows(4)
            .any(|w| matches!(w, b"Xing" | b"Info" | b"VBRI"))
        {
            return Some(Some(*frame));
        }
    }
    if b[0] != 0xff
        || b[1] & 0xe6 != 0xe2
        || b[1] & 0x18 == 8
        || b[2] & 0x0c == 0x0c
        || matches!(b[2] >> 4, 0 | 15)
    {
        return None;
    }
    const MAX_FRAME: usize = 2881;
    let data = &b[..b.len().min(MAX_FRAME)];
    let candidates = (4..data.len().saturating_sub(3)).filter(|&i| {
        let p = &data[i..];
        p.starts_with(b"TAG")
            || p.starts_with(b"ID3")
            || p.starts_with(b"ICY ")
            || (p[0] == 255
                && p[1] & 0xe0 == 0xe0
                && (p[1] & 0xfe != b[1] & 0xfe
                    || p[2] & 12 != b[2] & 12
                    || (p[3] >> 6 == 3) != (b[3] >> 6 == 3)))
    });
    for end in candidates.take(8).chain(std::iter::once(data.len())) {
        let stream = MediaSourceStream::new(
            Box::new(ReadOnlySource::new(&data[..end])),
            Default::default(),
        );
        let Ok(mut reader) = MpaReader::try_new(stream, Default::default()) else {
            continue;
        };
        let track = reader.tracks().first()?;
        let params = track.codec_params.as_ref()?.audio()?;
        if params.codec != CODEC_ID_MP3 {
            return None;
        }
        let config = Config::Mp3 {
            rate: params.sample_rate?,
            channels: params.channels.as_ref()?.count().try_into().ok()?,
        };
        // Xing/Info and VBRI are metadata. A non-seekable reader never
        // estimates the frame count and leaves its cursor after the tag.
        if track.num_frames.is_some() {
            let size = Box::new(reader).into_inner().pos() as usize;
            if size == 0 {
                return None;
            }
            return Some(Some(Frame {
                config,
                size,
                header: 0,
                duration: 0,
            }));
        }
        let packet = reader.next_packet().ok()??;
        if !data.starts_with(&packet.data) {
            return None;
        }
        let frame = Frame {
            config,
            size: packet.data.len(),
            header: 0,
            duration: packet.block_dur().get().try_into().ok()?,
        };
        if layouts.len() >= 64 {
            layouts.clear();
        }
        layouts.insert(key, frame);
        return Some(Some(frame));
    }
    (b.len() < MAX_FRAME).then_some(None)
}

impl Input {
    pub fn parsing(&self) -> bool {
        !self.pending.is_empty()
            && ![b"TAG", b"ID3", b"ICY"]
                .iter()
                .any(|tag| self.pending.starts_with(*tag))
    }

    pub fn len(&self) -> usize {
        self.pending.len()
    }
    pub fn abort(&mut self) -> usize {
        std::mem::take(&mut self.pending).len()
    }

    // Consume metadata even when it occurs between two audio frames.
    fn next(&mut self, format: Format) -> Option<Option<Bytes>> {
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
                let frame = match format {
                    Format::Adts => adts(b)?,
                    Format::Mp3 => {
                        let Some(frame) = mp3(b, &mut self.layouts)? else {
                            break;
                        };
                        frame
                    }
                };
                let Frame {
                    config,
                    size,
                    header,
                    duration,
                } = frame;
                if duration == 0 {
                    let _ = super::take_prefix(&mut self.pending, size);
                    continue;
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
                    duration: Some(duration),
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
            let _ = super::take_prefix(&mut self.pending, skip);
        }
        if samples.is_empty() {
            return Some(None);
        }
        self.sequence = self.sequence.wrapping_add(1);
        Some(Some(remux::fragment(1, self.sequence, 0, samples, &data)?))
    }
}

impl Track {
    pub(super) fn append_mpeg_audio(
        &mut self,
        format: Format,
        data: std::borrow::Cow<'_, [u8]>,
        window: TimeRange,
        timeline: &mut Timeline,
        used: &mut usize,
    ) -> Option<()> {
        super::enqueue(&mut self.mpeg_audio.pending, data);
        loop {
            let before = self.mpeg_audio.len();
            let next = self.mpeg_audio.next(format);
            *used -= before - self.mpeg_audio.len();
            let Some(bytes) = next? else { return Some(()) };
            if bytes.len() > LIMIT - *used {
                return None;
            }
            *used += bytes.len();
            self.append(
                "audio",
                Vec::from(bytes).into(),
                window,
                timeline,
                used,
                None,
            )?;
            if let Some((end, duration, scale)) = self.last_decode {
                timeline.offset = (end + u64::from(duration)) as f64 / f64::from(scale);
            }
        }
    }
}
