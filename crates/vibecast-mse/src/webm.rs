//! Frame complete WebM elements across arbitrary appends. Symphonia demuxes
//! the track and packets. Repackage the compressed samples using the same MP4
//! path as native fMP4 input, including windows, offsets and DASH periods.
mod opus;
use super::{remux, Bytes, BytesMut, TimeRange, Timeline, Track, LIMIT};
use mp4_atom::{Codec, TrunEntry, Visual, Vp08, Vp09, VpcC};
use std::io::Cursor;
use symphonia_core::{
    codecs::video::{
        well_known::{CODEC_ID_VP8, CODEC_ID_VP9},
        VideoCodecId,
    },
    formats::FormatReader,
    io::MediaSourceStream,
};
use symphonia_format_mkv::MkvReader;

const EBML: u32 = 0x1a45dfa3;
const SEGMENT: u32 = 0x18538067;
const TRACKS: u32 = 0x1654ae6b;
const CLUSTER: u32 = 0x1f43b675;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WebmCodec {
    Opus,
    Vp8,
    Vp9,
    /// An unspecified codec on a player supporting both formats.
    Vp8OrVp9,
}

impl WebmCodec {
    pub(super) fn kind(self) -> &'static str {
        if self == Self::Opus {
            "audio"
        } else {
            "video"
        }
    }
    fn accepts(self, codec: VideoCodecId) -> bool {
        match codec {
            CODEC_ID_VP8 => matches!(self, Self::Vp8 | Self::Vp8OrVp9),
            CODEC_ID_VP9 => matches!(self, Self::Vp9 | Self::Vp8OrVp9),
            _ => false,
        }
    }
}

#[derive(Clone)]
enum Detected {
    Video(VideoCodecId),
    Opus(opus::Clock),
}

#[derive(Clone, Default)]
pub(super) struct Input {
    header: Bytes,
    codec: Option<Detected>,
    pending: BytesMut,
    scanned: usize,
    sequence: u32,
}

impl Input {
    pub fn len(&self) -> usize {
        self.header.len() + self.pending.len()
    }

    pub fn abort(&mut self) -> usize {
        self.scanned = 0;
        if let Some(Detected::Opus(clock)) = &mut self.codec {
            clock.next = None;
        }
        std::mem::take(&mut self.pending).len()
    }

    pub fn parsing(&self) -> bool {
        !self.pending.is_empty()
    }

    fn next(&mut self, codec: WebmCodec) -> Option<Option<Bytes>> {
        while let Some((id, len, _)) = element(&self.pending[self.scanned..])? {
            self.scanned += len;
            if self.scanned > 1024 * 1024 && (id == EBML || self.scanned > len) {
                return None;
            }
            match id {
                EBML if self.scanned == len => continue,
                SEGMENT if self.scanned > len => continue,
                TRACKS if self.scanned > len => {
                    // Do not retain the backing allocation of an entire movie.
                    let header = Bytes::copy_from_slice(&self.pending.split_to(self.scanned));
                    self.scanned = 0;
                    let (init, detected) = initialization(&header, codec)?;
                    self.header = header;
                    self.codec = Some(detected);
                    return Some(Some(init));
                }
                CLUSTER if self.scanned == len => {
                    let detected = self.codec.as_mut()?;
                    let cluster = self.pending.split_to(len);
                    self.scanned = 0;
                    self.sequence = self.sequence.wrapping_add(1);
                    return Some(Some(match detected {
                        Detected::Video(id) if codec.accepts(*id) => {
                            fragment(&self.header, &cluster, *id, self.sequence)?
                        }
                        Detected::Opus(clock) if codec == WebmCodec::Opus => {
                            clock.fragment(&self.header, &cluster, self.sequence)?
                        }
                        _ => return None,
                    }));
                }
                // Info, SeekHead, Cues, Tags, Void and CRC-32.
                0x1549a966 | 0x114d9b74 | 0x1c53bb6b | 0x1254c367 | 0xec | 0xbf => {
                    if self.scanned == len {
                        let _ = self.pending.split_to(len);
                        self.scanned = 0;
                    }
                }
                _ => return None,
            }
        }
        Some(None)
    }
}

// Read only the EBML ID and size prefix. The Segment is a container for
// subsequent appends and its advertised size may exceed the buffer budget.
fn element(data: &[u8]) -> Option<Option<(u32, usize, usize)>> {
    let Some(&first) = data.first() else {
        return Some(None);
    };
    let n = first.leading_zeros() as usize + 1;
    if n > 4 {
        return None;
    }
    let Some(&size) = data.get(n) else {
        return Some(None);
    };
    let m = size.leading_zeros() as usize + 1;
    if m > 8 {
        return None;
    }
    let Some(header) = data.get(..n + m) else {
        return Some(None);
    };
    let id = header[..n]
        .iter()
        .fold(0u32, |v, &b| (v << 8) | u32::from(b));
    if id == SEGMENT {
        return Some(Some((id, n + m, n + m)));
    }
    let raw = header[n..]
        .iter()
        .fold(0u64, |v, &b| (v << 8) | u64::from(b));
    let marker = 1u64 << (7 * m);
    // Only Segment supports an unknown length in this parser.
    if raw == 2 * marker - 1 {
        return None;
    }
    let payload = usize::try_from(raw ^ marker).ok()?;
    if payload > LIMIT - n - m {
        return None;
    }
    let len = n + m + payload;
    Some((data.len() >= len).then_some((id, len, n + m)))
}

// A WebM Segment may have unknown size or reference media outside the
// append. Give the demuxer a bounded, seekable document containing just
// the initialization metadata and one complete Cluster.
fn reader(header: &[u8], cluster: &[u8]) -> Option<MkvReader<'static>> {
    let (EBML, n, _) = element(header)?? else {
        return None;
    };
    let (SEGMENT, m, _) = element(&header[n..])?? else {
        return None;
    };
    let mut bytes = header[..n].to_vec();
    bytes.extend_from_slice(&SEGMENT.to_be_bytes());
    let offset = bytes.len();
    bytes.extend_from_slice(&[0; 8]);
    let mut rest = &header[n + m..];
    while !rest.is_empty() {
        let (id, len, _) = element(rest)??;
        if matches!(id, 0x1549a966 | TRACKS) {
            bytes.extend_from_slice(&rest[..len]);
        }
        rest = &rest[len..];
    }
    bytes.extend_from_slice(cluster);
    let len = (bytes.len() - offset - 8) as u64 | (1 << 56);
    bytes[offset..offset + 8].copy_from_slice(&len.to_be_bytes());
    let input = MediaSourceStream::new(Box::new(Cursor::new(bytes)), Default::default());
    MkvReader::try_new(input, Default::default()).ok()
}

fn initialization(header: &[u8], expected: WebmCodec) -> Option<(Bytes, Detected)> {
    let mkv = reader(header, &[0x1f, 0x43, 0xb6, 0x75, 0x80])?;
    let [track] = mkv.tracks() else { return None };
    if expected == WebmCodec::Opus {
        return opus::initialization(&mkv);
    }
    let params = track.codec_params.as_ref()?.video()?;
    let clock = track.time_base?;
    if !expected.accepts(params.codec) || clock.numer.get() != 1 || track.id == 0 {
        return None;
    }
    let visual = Visual {
        width: params.width?,
        height: params.height?,
        ..Default::default()
    };
    let vpcc = VpcC {
        chroma_subsampling: 1,
        ..Default::default()
    };
    let codec = match params.codec {
        CODEC_ID_VP8 => Codec::Vp08(Vp08 {
            visual,
            vpcc,
            ..Default::default()
        }),
        CODEC_ID_VP9 => Codec::Vp09(Vp09 {
            visual,
            vpcc,
            ..Default::default()
        }),
        _ => return None,
    };
    let bytes = remux::initialization(
        track.id,
        clock.denom.get(),
        mkv.media_info().duration.map(|d| d.get()),
        codec,
        Some((params.width?, params.height?)),
    )?;
    Some((bytes, Detected::Video(params.codec)))
}

fn fragment(
    header: &[u8],
    cluster: &[u8],
    codec: VideoCodecId,
    sequence_number: u32,
) -> Option<Bytes> {
    let mut mkv = reader(header, cluster)?;
    let track_id = mkv.tracks().first()?.id;
    let mut data = Vec::new();
    let mut samples: Vec<TrunEntry> = Vec::new();
    let mut first = None;
    let mut previous = 0;
    while let Some(packet) = mkv.next_packet().ok()? {
        if packet.track_id != track_id || samples.len() >= 65536 {
            return None;
        }
        let pts = u64::try_from(packet.pts.get()).ok()?;
        first.get_or_insert(pts);
        if let Some(last) = samples.last_mut() {
            let duration = u32::try_from(pts.checked_sub(previous)?).ok()?;
            if duration == 0 {
                return None;
            }
            last.duration = Some(duration);
        }
        previous = pts;
        // VP8 frame tag and VP9 profile-0 uncompressed frame header.
        let tag = *packet.data.first()?;
        let sync = match codec {
            CODEC_ID_VP8 => tag & 1 == 0,
            CODEC_ID_VP9 if tag & 0xf0 == 0x80 => tag & 0x0c == 0,
            _ => return None,
        };
        samples.push(TrunEntry {
            size: Some(packet.data.len().try_into().ok()?),
            duration: Some(packet.dur.get().try_into().ok()?),
            flags: Some(if sync { 0x02000000 } else { 0x01010000 }),
            cts: None,
        });
        data.extend_from_slice(&packet.data);
    }
    remux::fragment(track_id, sequence_number, first?, samples, &data)
}

impl Track {
    pub(super) fn append_webm(
        &mut self,
        codec: WebmCodec,
        data: &[u8],
        window: TimeRange,
        timeline: &mut Timeline,
        used: &mut usize,
    ) -> Option<()> {
        let input = self.webm.get_or_insert_with(Input::default);
        input.pending.extend_from_slice(data);
        loop {
            let input = self.webm.as_mut()?;
            let before = input.len();
            let next = input.next(codec);
            *used -= before - input.len();
            let Some(bytes) = next? else { return Some(()) };
            if bytes.len() > LIMIT - *used {
                return None;
            }
            *used += bytes.len();
            self.append(codec.kind(), &bytes, window, timeline, used)?;
        }
    }
}
