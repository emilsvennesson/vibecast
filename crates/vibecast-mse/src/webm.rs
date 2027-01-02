//! Frame complete WebM elements across arbitrary appends. Symphonia demuxes
//! the track and packets. Repackage the compressed samples using the same MP4
//! path as native fMP4 input, including windows, offsets and DASH periods.
mod encryption;
mod opus;
pub(super) mod vorbis;
use super::{remux, Bytes, BytesMut, Init, State, TimeRange, Timeline, Track, LIMIT};
use mp4_atom::{Codec, Decode, Ftyp, Moof, Moov, TrunEntry, Visual, Vp08, Vp09, VpcC};
use std::io::Cursor;
use symphonia_core::{
    codecs::video::{
        well_known::{CODEC_ID_VP8, CODEC_ID_VP9},
        VideoCodecId,
    },
    formats::{FormatReader, Track as MkvTrack},
    io::MediaSourceStream,
    packet::Packet,
};
use symphonia_format_mkv::MkvReader;

const EBML: u32 = 0x1a45dfa3;
const SEGMENT: u32 = 0x18538067;
const TRACKS: u32 = 0x1654ae6b;
const CLUSTER: u32 = 0x1f43b675;

/// WebM codecs available for the requested SourceBuffer track set.
#[derive(Clone, Copy, Default)]
pub struct WebmCodecs {
    vp8: bool,
    vp9: bool,
    opus: bool,
    vorbis: bool,
}

impl WebmCodecs {
    pub fn from_tokens(tokens: &str) -> Option<Self> {
        let mut supported = Self::default();
        for token in tokens.split(',') {
            match token {
                "vp8" => supported.vp8 = true,
                "vp9" => supported.vp9 = true,
                "opus" => supported.opus = true,
                "vorbis" => supported.vorbis = true,
                _ => return None,
            }
        }
        Some(supported)
    }

    pub fn kind(self) -> &'static str {
        match (self.vp8 || self.vp9, self.opus || self.vorbis) {
            (true, true) => "mux",
            (true, false) => "video",
            _ => "audio",
        }
    }

    fn accepts(self, codec: VideoCodecId) -> bool {
        match codec {
            CODEC_ID_VP8 => self.vp8,
            CODEC_ID_VP9 => self.vp9,
            _ => false,
        }
    }
}

#[derive(Clone)]
enum Detected {
    Video(VideoCodecId, Option<[u8; 16]>),
    Opus(opus::Clock),
    Vorbis(u64),
}

#[derive(Clone, Default)]
pub(super) struct Input {
    header: Bytes,
    tracks: Vec<(u32, Detected)>,
    pending: BytesMut,
    scanned: usize,
    sequence: u32,
}

enum Output {
    Init(std::collections::BTreeMap<String, Init>),
    Media(Vec<(&'static str, Bytes)>),
}

impl Input {
    pub fn len(&self) -> usize {
        self.header.len() + self.pending.len()
    }

    pub fn abort(&mut self) -> usize {
        self.scanned = 0;
        for (_, codec) in &mut self.tracks {
            if let Detected::Opus(clock) = codec {
                clock.next = None;
            }
        }
        std::mem::take(&mut self.pending).len()
    }

    pub fn parsing(&self) -> bool {
        !self.pending.is_empty()
    }

    fn initialize(
        &mut self,
        header: Bytes,
        codec: WebmCodecs,
        keys: &[(u32, [u8; 16])],
    ) -> Option<Output> {
        let mkv = reader(&header, &[0x1f, 0x43, 0xb6, 0x75, 0x80])?;
        let mux = codec.kind() == "mux";
        if keys
            .iter()
            .any(|(id, _)| !mkv.tracks().iter().any(|t| t.id == *id))
        {
            return None;
        }
        if mkv.tracks().len() != 1 + usize::from(mux) {
            return None;
        }
        if mux && mkv.tracks()[0].time_base != mkv.tracks()[1].time_base {
            return None;
        }
        let mut detected = Vec::new();
        let mut tracks = std::collections::BTreeMap::new();
        for track in mkv.tracks() {
            let kid = keys
                .iter()
                .find(|(id, _)| *id == track.id)
                .map(|(_, key)| *key);
            let audio = track.codec_params.as_ref()?.audio().is_some();
            let kind = if audio { "audio" } else { "video" };
            if (!mux && kind != codec.kind())
                || tracks.contains_key(kind)
                || detected.iter().any(|(id, _)| *id == track.id)
            {
                return None;
            }
            let (init, format) = if audio && codec.vorbis && vorbis::accepts(track) {
                if kid.is_some() {
                    return None;
                }
                let init = vorbis::init(&mkv, track, &header)?;
                let format = Detected::Vorbis(init.media_time);
                (init, format)
            } else {
                let (bytes, format) = if audio && codec.opus {
                    opus::initialization(&mkv, track, kid)?
                } else {
                    initialization(&mkv, track, codec, kid)?
                };
                let bytes = if let Some(key_id) = kid {
                    crate::CencSample::initialization(&bytes, &key_id, 8)?.into()
                } else {
                    bytes
                };
                let mut cursor = bytes.as_ref();
                Ftyp::decode(&mut cursor).ok()?;
                let mut init = Init::parse_mp4(kind, Moov::decode(&mut cursor).ok()?, &bytes)?;
                init.bytes = bytes;
                (init, format)
            };
            tracks.insert(kind.to_string(), init);
            detected.push((track.id, format));
        }
        self.header = header;
        self.tracks = detected;
        Some(Output::Init(tracks))
    }

    fn cluster(&mut self, cluster: &[u8], codec: WebmCodecs) -> Option<Output> {
        let mut mkv = reader(&self.header, cluster)?;
        let mut packets = [Vec::new(), Vec::new()];
        let mut last = i64::MIN;
        while let Some(packet) = mkv.next_packet().ok()? {
            let index = self
                .tracks
                .iter()
                .position(|(id, _)| *id == packet.track_id)?;
            // Compare presentation times after Symphonia applies CodecDelay.
            let timestamp = packet.pts.get();
            if timestamp < last || packets[index].len() >= 65536 {
                return None;
            }
            last = timestamp;
            packets[index].push(packet);
        }
        let mut tracks = Vec::new();
        for ((id, format), packets) in self.tracks.iter_mut().zip(packets) {
            if packets.is_empty() {
                return None;
            }
            tracks.push(match format {
                Detected::Video(v, kid) if codec.accepts(*v) => {
                    ("video", fragment(*id, packets, *v, self.sequence, *kid)?)
                }
                Detected::Opus(clock) if codec.opus => (
                    "audio",
                    clock.fragment(*id, packets, cluster, self.sequence)?,
                ),
                Detected::Vorbis(delay) if codec.vorbis => (
                    "audio",
                    vorbis::fragment(
                        &mkv,
                        *id,
                        packets,
                        self.sequence,
                        *delay,
                        end_padding_ns(cluster, *id)?,
                    )?,
                ),
                _ => return None,
            });
        }
        if tracks.is_empty() {
            return None;
        }
        Some(Output::Media(tracks))
    }

    fn next(
        &mut self,
        codec: WebmCodecs,
        events: &mut super::cenc::InitData,
    ) -> Option<Option<Output>> {
        while let Some((id, len, prefix)) = element(&self.pending[self.scanned..])? {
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
                    let keys = encryption::key_ids(&header[header.len() - len + prefix..])?;
                    if events.groups.len() + keys.len() > 128 {
                        return None;
                    }
                    let output = self.initialize(header, codec, &keys)?;
                    events
                        .groups
                        .extend(keys.into_iter().map(|(_, kid)| kid.to_vec()));
                    return Some(Some(output));
                }
                CLUSTER if self.scanned == len => {
                    let cluster = self.pending.split_to(len);
                    self.scanned = 0;
                    self.sequence = self.sequence.wrapping_add(1);
                    return self.cluster(&cluster, codec).map(Some);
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

// WebM CodecPrivate feature 2 carries the VP9 level. Without it, signal
// the minimum level required by the coded picture instead of undefined 00,
// which browsers can reject for MP4. Dimensions alone cannot prove bitrate
// or sample rate conformance. https://www.webmproject.org/vp9/levels/
fn vp9_level(width: u16, height: u16, mut private: &[u8]) -> Option<u8> {
    while !private.is_empty() {
        let (&id, tail) = private.split_first()?;
        let (&len, tail) = tail.split_first()?;
        let (value, rest) = tail.split_at_checked(len.into())?;
        if id == 2 {
            let &[level] = value else { return None };
            if level != 0 {
                return Some(level);
            }
        }
        private = rest;
    }
    let pixels = u32::from(width) * u32::from(height);
    [
        (10, 36864, 512),
        (11, 73728, 768),
        (20, 122880, 960),
        (21, 245760, 1344),
        (30, 552960, 2048),
        (31, 983040, 2752),
        (40, 2228224, 4160),
        (50, 8912896, 8384),
        (60, 35651584, 16832),
    ]
    .into_iter()
    .find_map(|(level, area, side)| (pixels <= area && width.max(height) <= side).then_some(level))
}

#[test]
fn vp9_level_uses_webm_metadata_or_picture_bounds() {
    assert_eq!(vp9_level(3840, 2160, &[1, 1, 0, 2, 1, 51]), Some(51));
    assert_eq!(vp9_level(3840, 2026, &[]), Some(50));
    assert_eq!(vp9_level(1920, 1080, &[]), Some(40));
    assert_eq!(vp9_level(640, 338, &[]), Some(21));
    assert_eq!(vp9_level(640, 338, &[2, 1]), None);
}

fn initialization(
    mkv: &MkvReader<'_>,
    track: &MkvTrack,
    expected: WebmCodecs,
    kid: Option<[u8; 16]>,
) -> Option<(Bytes, Detected)> {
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
            vpcc: VpcC {
                level: vp9_level(
                    params.width?,
                    params.height?,
                    params.extra_data.first().map_or(&[], |d| &d.data),
                )?,
                ..vpcc
            },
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
    if kid.is_some() && params.codec != CODEC_ID_VP9 {
        return None;
    }
    Some((bytes, Detected::Video(params.codec, kid)))
}

fn fragment(
    track_id: u32,
    packets: Vec<Packet>,
    codec: VideoCodecId,
    sequence_number: u32,
    kid: Option<[u8; 16]>,
) -> Option<Bytes> {
    let mut records = Vec::new();
    let mut data = Vec::with_capacity(packets.iter().map(|p| p.data.len()).sum());
    let mut samples: Vec<TrunEntry> = Vec::with_capacity(packets.len());
    let mut first = None;
    let mut previous = 0;
    for packet in packets {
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
        let payload = if let Some(key) = kid {
            let (sample, payload) = encryption::packet(key, &packet.data)?;
            records.push((sample, payload.len()));
            payload
        } else {
            &packet.data
        };
        let tag = *payload.first()?;
        let sync = match codec {
            CODEC_ID_VP8 => tag & 1 == 0,
            CODEC_ID_VP9 if tag & 0xf0 == 0x80 => tag & 0x0c == 0,
            _ => return None,
        };
        samples.push(TrunEntry {
            size: Some(payload.len().try_into().ok()?),
            duration: Some(packet.dur.get().try_into().ok()?),
            flags: Some(if sync { 0x02000000 } else { 0x01010000 }),
            cts: None,
        });
        data.extend_from_slice(payload);
    }
    encode(track_id, sequence_number, first?, samples, &data, &records)
}

fn encode(
    track_id: u32,
    sequence_number: u32,
    first: u64,
    samples: Vec<TrunEntry>,
    data: &[u8],
    records: &[(crate::CencSample, usize)],
) -> Option<Bytes> {
    let mut moof = remux::movie_fragment(track_id, sequence_number, first, samples);
    if !records.is_empty() {
        crate::CencSample::attach_records(
            &mut moof.traf[0],
            records.iter().map(|(record, size)| (record, *size)),
        )?;
    }
    super::trim::encode_fragment(moof, data)
}

impl Track {
    pub(super) fn append_webm(
        &mut self,
        codec: WebmCodecs,
        data: super::Cow<'_, [u8]>,
        window: TimeRange,
        timeline: &mut Timeline,
        used: &mut usize,
    ) -> Option<super::cenc::InitData> {
        let mut events = super::cenc::InitData::default();
        let input = self.webm.get_or_insert_with(Input::default);
        super::enqueue(&mut input.pending, data);
        loop {
            let input = self.webm.as_mut()?;
            let before = input.len();
            let next = input.next(codec, &mut events);
            *used -= before - input.len();
            let Some(output) = next? else {
                return Some(events);
            };
            match output {
                Output::Init(mut tracks) => {
                    let init = tracks.remove(codec.kind())?;
                    if init.bytes.len() > LIMIT - *used
                        || self.init.as_ref().is_some_and(|old| !old.accepts(&init))
                    {
                        *used -= input.len();
                        *input = Input::default();
                        return None;
                    }
                    *used += init.bytes.len();
                    self.initialize(init, used);
                    timeline.pending_init = false;
                }
                Output::Media(tracks) => {
                    let (_, bytes) = tracks.into_iter().next()?;
                    if bytes.len() > LIMIT - *used {
                        return None;
                    }
                    *used += bytes.len();
                    self.append(
                        codec.kind(),
                        Vec::from(bytes).into(),
                        window,
                        timeline,
                        used,
                        None,
                    )?;
                }
            }
        }
    }
}

impl State {
    pub(super) fn append_webm_mux(
        &mut self,
        codec: WebmCodecs,
        data: super::Cow<'_, [u8]>,
        window: TimeRange,
    ) -> Option<super::cenc::InitData> {
        if self.mux.is_none() && !self.tracks.is_empty() {
            return None;
        }
        if !self.mux.get_or_insert_default().bytes.is_empty() {
            return None;
        }
        let mut input = self.webm_mux.take().unwrap_or_default();
        self.used -= input.len();
        super::enqueue(&mut input.pending, data);
        let result = self.split_webm(&mut input, codec, window);
        if result.is_none() {
            input.abort();
            self.timelines.entry("mux".into()).or_default().reset();
        }
        self.used += input.len();
        self.webm_mux = Some(input);
        result
    }

    fn split_webm(
        &mut self,
        input: &mut Input,
        codec: WebmCodecs,
        window: TimeRange,
    ) -> Option<super::cenc::InitData> {
        let mut events = super::cenc::InitData::default();
        while let Some(output) = input.next(codec, &mut events)? {
            match output {
                Output::Init(tracks) => {
                    if self.install_mux(tracks, input.len()).is_none() {
                        // A rejected initialization cannot authorize subsequent clusters.
                        *input = Input::default();
                        return None;
                    }
                }
                Output::Media(tracks) => {
                    let mut inputs = Vec::new();
                    for (kind, bytes) in tracks {
                        let moof = Moof::decode(&mut bytes.as_ref()).ok()?;
                        let init = self.tracks.get(kind)?.init.as_ref()?;
                        inputs.push((kind.to_string(), init.fragment(&moof, |_| {})?, bytes));
                    }
                    self.commit_mux(inputs, input.len(), window)?;
                }
            }
        }
        Some(events)
    }
}

fn child<'a>(input: &mut &'a [u8]) -> Option<(u32, &'a [u8])> {
    let (id, len, prefix) = element(input)??;
    let (item, rest) = input.split_at(len);
    *input = rest;
    Some((id, &item[prefix..]))
}

// Symphonia demuxes the packets but does not expose BlockGroup DiscardPadding.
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

fn end_padding_ns(mut cluster: &[u8], audio: u32) -> Option<u64> {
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
            padding = Some(value.iter().fold(0u64, |n, &b| (n << 8) | u64::from(b)));
        }
    }
    Some(padding.unwrap_or(0))
}
