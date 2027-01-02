//! fMP4, WebM and MPEG audio SourceBuffers, exposed to players as a growing DASH presentation.
#![forbid(unsafe_code)]

mod cenc;
mod chunks;
mod clock;
mod dash;
mod iamf;
mod mpeg_audio;
mod mux;
mod payload;
mod remux;
mod timing;
mod trim;
mod video;
mod webm;
use bytes::{Bytes, BytesMut};
pub use cenc::CencSample;
pub use chunks::{ChunkConfig, EncodedChunk};
use mp4_atom::{Codec, Decode, Header, Moof, Moov, Stsd, Trex};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Mutex;
use symphonia_common::mpeg::audio::{AudioObjectType, AudioSpecificConfig};
use timing::Timeline;
pub use webm::WebmCodecs;

/// Audio track keys in initial selection order. A presentation also has one video slot.
pub const AUDIO_SLOTS: [&str; 8] = [
    "audio", "audio2", "audio3", "audio4", "audio5", "audio6", "audio7", "audio8",
];

// A slot identifies the stored samples and DASH URLs. Two slots can
// have the same media type without sharing initialization or timing.
fn media_kind(slot: &str) -> &str {
    if AUDIO_SLOTS.contains(&slot) {
        "audio"
    } else {
        slot
    }
}

// Standalone ISO BMFF metadata is outside the initialization and media
// segments. In particular a trailing random access index must not become
// the prefix of a subsequent append or keep the parser in a partial box.
fn standalone_box(kind: &[u8; 4]) -> bool {
    matches!(
        kind,
        b"mfra" | b"pdin" | b"free" | b"skip" | b"meta" | b"uuid"
    )
}

// A fresh append can give its entire allocation to the parser. Only
// partial boxes or clusters need to join an existing pending buffer.
fn enqueue(pending: &mut BytesMut, data: Cow<'_, [u8]>) {
    if pending.is_empty() {
        if let Cow::Owned(bytes) = data {
            *pending = Bytes::from(bytes).into();
            return;
        }
    }
    pending.extend_from_slice(&data);
}

// split_to(len) leaves an empty handle sharing the allocation. Drop that
// reference at the end of a batch so eviction can release the backing store.
fn take_prefix(pending: &mut BytesMut, len: usize) -> BytesMut {
    if len == pending.len() {
        std::mem::take(pending)
    } else {
        pending.split_to(len)
    }
}

// Initialization data can outlive every media fragment from the same append.
fn take_header(pending: &mut BytesMut, len: usize) -> Bytes {
    let header = take_prefix(pending, len).freeze();
    if header.is_unique() {
        header
    } else {
        Bytes::copy_from_slice(&header)
    }
}

enum InputFormat {
    Mp4,
    Webm(WebmCodecs),
    MpegAudio(mpeg_audio::Format),
}

/// A retained interval in presentation seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimeRange {
    pub start: f64,
    pub end: f64,
}

const LIMIT: usize = 64 * 1024 * 1024;
const MIN_TARGET: usize = 16 * 1024 * 1024;
const MAX_SEGMENTS: usize = 4096;

#[derive(Default)]
pub struct Presentation(Mutex<State>);

/// MP4 sample entries and coded frame sizes supported by the selected decoder.
pub struct Mp4Limits {
    pub sample_entries: Vec<String>,
    /// Complete RFC 6381 IAMF strings. A bare inner codec is insufficient.
    pub iamf_codecs: Vec<String>,
    /// Bit N allows HEVC profile N (Main = 1, Main 10 = 2). Zero means unspecified.
    pub hevc_profiles: u32,
    /// Highest AVC level_idc, for example 41 for level 4.1.
    pub max_avc_level_idc: Option<u8>,
    /// Highest HEVC general_level_idc, for example 153 for level 5.1.
    pub max_hevc_level_idc: Option<u8>,
    /// Highest VP9 vpcC level, for example 41 for level 4.1.
    pub max_vp9_level: Option<u8>,
    /// Highest AV1 seq_level_idx_0, for example 9 for level 4.1.
    pub max_av1_level_idx: Option<u8>,
    pub max_width: u32,
    pub max_height: u32,
}

impl Mp4Limits {
    fn supports_hevc(&self, config: &mp4_atom::Hvcc) -> bool {
        self.max_hevc_level_idc
            .is_none_or(|max| config.general_level_idc <= max)
            && video::supports_hevc(config, self.hevc_profiles)
    }
}

#[derive(Default)]
struct State {
    mp4_limits: Option<Mp4Limits>,
    timelines: BTreeMap<String, Timeline>,
    availability_start: Option<time::OffsetDateTime>,
    period_start: f64,
    tracks: BTreeMap<String, Track>,
    mux: Option<mux::Input>,
    webm_mux: Option<webm::Input>,
    used: usize,
    ended: bool,
}

#[derive(Clone, Default)]
struct Track {
    chunk_sequence: u32,
    mpeg_audio: mpeg_audio::Input,
    webm: Option<webm::Input>,
    disabled: bool,
    decode_bias: i64,
    last_decode: Option<(u64, u32, u32)>,
    pending: BytesMut,
    scanned: usize,
    init: Option<Init>,
    previous: BTreeMap<u64, Init>,
    fragment: Option<Box<PendingFragment>>,
    need_sync: bool,
    segments: Vec<(Fragment, Bytes)>,
    last_growth: usize,
    sequence: u64,
    target: u64,
}

#[derive(Clone)]
struct Init {
    protection: Option<cenc::Protection>,
    language: String,
    id: u64,
    duration: f64,
    bytes: Bytes,
    defaults: Trex,
    description: Stsd,
    scale: u32,
    divisor: u64,
    media_time: u64,
    delay: u64,
    codec: String,
    dimensions: Option<(u16, u16)>,
}

#[derive(Clone)]
struct PendingFragment {
    timing: Fragment,
    payload: payload::Payload,
    moof: Moof,
    rewrite: bool,
}

#[derive(Clone)]
struct Fragment {
    init_id: u64,
    scale: u32,
    divisor: u64,
    decode: u64,
    first_pts: u64,
    last_decode: (u64, u32),
    last_pts: u64,
    starts_with_sync: bool,
    start: u64,
    end: u64,
    size: usize,
}

impl Fragment {
    fn start_seconds(&self) -> f64 {
        self.start as f64 / f64::from(self.scale)
    }

    fn end_seconds(&self) -> f64 {
        self.end as f64 / f64::from(self.scale)
    }

    fn last_seconds(&self) -> f64 {
        self.last_pts as f64 / f64::from(self.scale)
    }
}

impl Init {
    fn parse_mp4(kind: &str, mut moov: Moov, bytes: &[u8]) -> Option<Self> {
        let table = &mut moov.trak.first_mut()?.mdia.minf.stbl;
        let entries = &mut table.stsd.codecs;
        let Some((index, tag, data)) = entries.iter().enumerate().find_map(|(i, entry)| {
            let Codec::Unknown(tag, data) = entry else {
                return None;
            };
            (*tag == mp4_atom::FourCC::new(b"encv") || *tag == mp4_atom::FourCC::new(b"enca"))
                .then_some((i, tag, data))
        }) else {
            return Self::parse(kind, moov);
        };
        let (mut protection, codec) =
            cenc::Protection::parse(kind, *tag, data, bytes, &table.sgpd)?;
        // A clear lead can select a second, otherwise identical sample entry.
        // Keep both entries in the original bytes sent to the player.
        if entries.len() > 2 || (entries.len() == 2 && entries[1 - index] != codec) {
            return None;
        }
        let count = entries.len() as u32;
        entries.clear();
        entries.push(codec);
        let mut init = Self::parse(kind, moov)?;
        protection.set_descriptions(
            index as u32 + 1,
            count,
            init.defaults.default_sample_description_index,
        )?;
        init.protection = Some(protection);
        Some(init)
    }

    fn parse(kind: &str, moov: Moov) -> Option<Self> {
        let [track] = moov.trak.as_slice() else {
            return None;
        };
        let mvex = moov.mvex?;
        let duration = mvex
            .mehd
            .map(|m| m.fragment_duration)
            .or(moov.mvhd.duration)
            .filter(|&ticks| ticks > 0 && moov.mvhd.timescale > 0)
            .map_or(f64::INFINITY, |ticks| {
                ticks as f64 / f64::from(moov.mvhd.timescale)
            });
        let defaults = mvex
            .trex
            .into_iter()
            .find(|t| t.track_id == track.tkhd.track_id)?;
        let scale = track.mdia.mdhd.timescale;
        if scale == 0 {
            return None;
        }
        let mut dimensions = None;
        let codec = match (kind, track.mdia.minf.stbl.stsd.codecs.as_slice()) {
            ("audio", [Codec::Unknown(tag, data)]) if *tag == mp4_atom::FourCC::new(b"iamf") => {
                iamf::codec(data)?
            }
            ("audio", [Codec::Opus(a)]) if scale == 48000 => {
                let family = a.dops.channel_mapping.as_ref().map_or(0, |m| m.family);
                match (family, a.dops.output_channel_count) {
                    (0, 1 | 2) | (1, 1..=8) => "Opus".into(),
                    _ => return None,
                }
            }
            ("audio", [Codec::Ac3(a)]) if a.dac3.fscod != 3 => "ac-3".into(),
            ("audio", [Codec::Eac3(a)]) if !a.dec3.substreams.is_empty() => "ec-3".into(),
            ("audio", [Codec::Flac(a)]) => {
                let mp4_atom::FlacMetadataBlock::StreamInfo { sample_rate, .. } =
                    a.dfla.blocks.first()?
                else {
                    return None;
                };
                if *sample_rate == 0 {
                    return None;
                }
                "fLaC".into()
            }
            ("audio", [Codec::Mp4a(a)]) => {
                let config = &a.esds.es_desc.dec_config;
                match config.object_type_indication {
                    0x40 if config.dec_specific.as_ref()?.profile == 2 => "mp4a.40.2".into(),
                    0x40 if config.dec_specific.as_ref()?.profile == 5 => {
                        let asc =
                            AudioSpecificConfig::read(&config.dec_specific.as_ref()?.raw).ok()?;
                        if !asc.sbr_present || asc.object_type != AudioObjectType::Lc {
                            return None;
                        }
                        "mp4a.40.5".into()
                    }
                    0x67 if config.dec_specific.as_ref().is_none_or(|d| d.profile == 2) => {
                        "mp4a.67".into()
                    }
                    0x69 => "mp4a.69".into(),
                    0x6b => "mp4a.6B".into(),
                    _ => return None,
                }
            }
            ("video", [entry]) => {
                let visual = entry.visual()?;
                dimensions = Some((visual.width, visual.height));
                video::codec_string(entry)?
            }
            _ => return None,
        };
        // An edit can trim encoder delay from the start (e.g. 1024 AAC samples).
        // Keep the original boxes for decoding, but publish presentation times.
        let (media_time, delay) = match track
            .edts
            .as_ref()
            .and_then(|e| e.elst.as_ref())
            .map(|e| e.entries.as_slice())
        {
            None | Some([]) => (0, 0),
            Some([empty, rest @ ..]) if empty.media_time.is_none() => {
                let trim = match rest {
                    [] => 0,
                    [edit] => edit.media_time?,
                    _ => return None,
                };
                let ticks = empty.segment_duration.checked_mul(u64::from(scale))?;
                (trim, ticks.checked_div(u64::from(moov.mvhd.timescale))?)
            }
            Some([edit]) => (edit.media_time?, 0),
            _ => return None,
        };
        // Bitrate metadata can vary across compatible renditions without
        // requiring a new decoder configuration at the player.
        let mut description = track.mdia.minf.stbl.stsd.clone();
        match &mut description.codecs[0] {
            Codec::Av01(v) => v.btrt = None,
            Codec::Avc1(v) => v.btrt = None,
            Codec::Avc3(v) => v.btrt = None,
            Codec::Hev1(v) => v.btrt = None,
            Codec::Hvc1(v) => v.btrt = None,
            Codec::Vp08(v) => v.btrt = None,
            Codec::Vp09(v) => v.btrt = None,
            Codec::Opus(a) => a.btrt = None,
            Codec::Unknown(tag, _) if *tag == mp4_atom::FourCC::new(b"iamf") => (),
            Codec::Flac(_) | Codec::Ac3(_) | Codec::Eac3(_) => (),
            Codec::Mp4a(a) => {
                a.btrt = None;
                let config = &mut a.esds.es_desc.dec_config;
                config.max_bitrate = 0;
                config.avg_bitrate = 0;
            }
            _ => return None,
        }
        Some(Self {
            protection: None,
            language: track.mdia.mdhd.language.clone(),
            id: 0,
            description,
            media_time,
            delay,
            duration,
            bytes: Bytes::new(),
            divisor: clock::divisor(
                scale,
                &[
                    track.mdia.mdhd.duration.unwrap_or_default(),
                    media_time,
                    delay,
                    defaults.default_sample_duration.into(),
                ],
            ),
            defaults,
            scale,
            codec,
            dimensions,
        })
    }

    fn check_limits(&self, limits: Option<&Mp4Limits>) -> Option<()> {
        let Some(limits) = limits else {
            return Some(());
        };
        if matches!(self.codec.as_str(), "ac-3" | "ec-3")
            && !limits.sample_entries.contains(&self.codec)
        {
            return None;
        }
        if self.codec.starts_with("iamf.")
            && !limits
                .iamf_codecs
                .iter()
                .any(|c| c.eq_ignore_ascii_case(&self.codec))
        {
            return None;
        }
        if let Some((width, height)) = self.dimensions {
            let supported = match &self.description.codecs[0] {
                Codec::Avc1(v) => limits
                    .max_avc_level_idc
                    .is_none_or(|max| v.avcc.avc_level_indication <= max),
                Codec::Avc3(v) => limits
                    .max_avc_level_idc
                    .is_none_or(|max| v.avcc.avc_level_indication <= max),
                Codec::Vp09(v) => limits.max_vp9_level.is_none_or(|max| v.vpcc.level <= max),
                Codec::Av01(v) => limits
                    .max_av1_level_idx
                    .is_none_or(|max| v.av1c.seq_level_idx_0 <= max),
                Codec::Hvc1(v) => limits.supports_hevc(&v.hvcc),
                Codec::Hev1(v) => limits.supports_hevc(&v.hvcc),
                _ => true,
            };
            if !supported {
                return None;
            }
            let (tag, _) = self.codec.split_once('.')?;
            if !limits.sample_entries.iter().any(|entry| entry == tag)
                || u32::from(width) > limits.max_width
                || u32::from(height) > limits.max_height
            {
                return None;
            }
        }
        Some(())
    }

    // A decoder change starts a DASH period without replacing the track.
    fn accepts(&self, next: &Self) -> bool {
        self.dimensions.is_some() == next.dimensions.is_some()
            && self.defaults.track_id == next.defaults.track_id
    }

    fn same_config(&self, next: &Self) -> bool {
        self.scale == next.scale
            && self.defaults == next.defaults
            && self.media_time == next.media_time
            && self.delay == next.delay
            && self.description == next.description
            && self.protection.is_some() == next.protection.is_some()
            && ((self.codec != "vorbis" && self.protection.is_none()) || self.bytes == next.bytes)
    }

    fn decoder_pre_skip(&self) -> bool {
        self.media_time > 0
            && (self.codec == "vorbis"
                || matches!(self.description.codecs.as_slice(), [Codec::Opus(_)]))
    }

    // Some constant-rate video muxers write zero for the final sample
    // because there is no following DTS. Infer it only from a uniform run
    // with an explicit duration on every preceding sample.
    fn repair_tail(&self, moof: &mut Moof) -> bool {
        let [traf] = moof.traf.as_mut_slice() else {
            return false;
        };
        let [run] = traf.trun.as_mut_slice() else {
            return false;
        };
        // Re-encoding the moof could move auxiliary data offsets.
        if self.dimensions.is_none()
            || self.protection.is_some()
            || !traf.saio.is_empty()
            || run.samples.len() > 65536
        {
            return false;
        }
        let mp4_atom::TrunSamples::Explicit(entries) = &mut run.samples else {
            return false;
        };
        let Some((last, prefix)) = entries.split_last_mut() else {
            return false;
        };
        if last.duration != Some(0) || prefix.is_empty() {
            return false;
        }
        let duration = prefix[0].duration;
        if duration.unwrap_or_default() == 0 || !prefix.iter().all(|s| s.duration == duration) {
            return false;
        }
        last.duration = duration;
        true
    }

    fn fragment(&self, moof: &Moof, visit: impl FnMut(trim::Sample)) -> Option<Fragment> {
        self.fragment_from(moof, 0, visit)
    }

    // Decoder preroll before the clip's presentation origin stays outside
    // the timeline even when timestampOffset moves the clip away from zero.
    fn fragment_from(
        &self,
        moof: &Moof,
        origin: u64,
        mut visit: impl FnMut(trim::Sample),
    ) -> Option<Fragment> {
        let [traf] = moof.traf.as_slice() else {
            return None;
        };
        let h = &traf.tfhd;
        if h.track_id != self.defaults.track_id
            || h.base_data_offset.is_some()
            || (self.protection.is_none() && (traf.senc.is_some() || !traf.saio.is_empty()))
        {
            return None;
        }
        let mut dts = traf.tfdt.as_ref()?.base_media_decode_time;
        let decode = dts;
        let mut divisor = self.divisor;
        if divisor > 1 {
            divisor = num_integer::gcd(divisor, dts);
            divisor = num_integer::gcd(divisor, u64::from(h.default_sample_duration.unwrap_or(0)));
            divisor = num_integer::gcd(divisor, origin);
        }
        let mut first_pts = 0;
        let mut last_decode = (0, 0);
        let mut start = u64::MAX;
        let mut last_pts = 0u64;
        let mut end = 0u64;
        let mut size = 0usize;
        let mut index = 0;
        let mut starts_with_sync = false;
        for run in &traf.trun {
            if run.samples.len() > 65536 {
                return None;
            }
            for sample in run.samples.iter() {
                let duration = sample
                    .duration
                    .or(h.default_sample_duration)
                    .unwrap_or(self.defaults.default_sample_duration);
                let len = sample
                    .size
                    .or(h.default_sample_size)
                    .unwrap_or(self.defaults.default_sample_size);
                if duration == 0 || len == 0 {
                    return None;
                }
                if divisor > 1 {
                    divisor = num_integer::gcd(divisor, u64::from(duration));
                    divisor = num_integer::gcd(divisor, sample.cts.unwrap_or(0).unsigned_abs());
                }
                let pts = dts
                    .checked_add(self.delay)?
                    .checked_add_signed(sample.cts.unwrap_or(0))?;
                let timestamp = pts.saturating_sub(self.media_time).max(origin);
                let flags = sample
                    .flags
                    .or(h.default_sample_flags)
                    .unwrap_or(self.defaults.default_sample_flags);
                let sync = flags & 0x10000 == 0 && (flags >> 24) & 3 != 1;
                if index == 0 {
                    first_pts = timestamp;
                    starts_with_sync = sync;
                }
                last_decode = (dts, duration);
                visit(trim::Sample {
                    index,
                    dts,
                    offset: size,
                    timestamp,
                    sync,
                    duration,
                });
                index += 1;
                start = start.min(timestamp);
                last_pts = last_pts.max(timestamp);
                end = end.max(
                    pts.checked_add(u64::from(duration))?
                        .saturating_sub(self.media_time),
                );
                dts = dts.checked_add(u64::from(duration))?;
                size = size.checked_add(len as usize)?;
                if size > LIMIT {
                    return None;
                }
            }
        }
        (end > start).then_some(Fragment {
            init_id: self.id,
            scale: self.scale,
            divisor,
            first_pts,
            decode,
            last_decode,
            last_pts,
            start,
            end,
            size,
            starts_with_sync,
        })
    }
}

impl Track {
    fn config(&self, id: u64) -> Option<&Init> {
        self.init
            .as_ref()
            .filter(|init| init.id == id)
            .or_else(|| self.previous.get(&id))
    }

    // The incoming bytes are already charged to the presentation.
    fn initialize(&mut self, mut next: Init, used: &mut usize) {
        self.need_sync = true;
        if let Some(old) = self.init.take() {
            if old.same_config(&next) {
                *used -= next.bytes.len();
                self.init = Some(old);
                return;
            }
            if old.scale != next.scale {
                self.decode_bias = 0;
            }
            next.id = old.id + 1;
            self.previous.insert(old.id, old);
            self.release_unused(used);
        }
        self.init = Some(next);
    }

    fn release_unused(&mut self, used: &mut usize) {
        if self.previous.is_empty() {
            return;
        }
        let live: std::collections::BTreeSet<_> =
            self.segments.iter().map(|(f, _)| f.init_id).collect();
        self.previous.retain(|id, init| {
            if live.contains(id) {
                return true;
            }
            *used -= init.bytes.len();
            false
        });
    }

    // An append can stop inside any box or carry several complete fragments.
    // Publish only after the mdat for a parsed moof has arrived.
    fn append(
        &mut self,
        kind: &str,
        data: Cow<'_, [u8]>,
        window: TimeRange,
        timeline: &mut Timeline,
        used: &mut usize,
        limits: Option<&Mp4Limits>,
    ) -> Option<cenc::InitData> {
        let mut events = cenc::InitData::default();
        enqueue(&mut self.pending, data);
        loop {
            let input = &self.pending[self.scanned..];
            if input.len() < 8 || (input[..4] == 1u32.to_be_bytes() && input.len() < 16) {
                return Some(events);
            }
            let mut cursor = input;
            let header = Header::decode(&mut cursor).ok()?;
            let size = header.size?;
            if size > LIMIT {
                return None;
            }
            if size > cursor.len() {
                return Some(events);
            }
            let len = input.len() - cursor.len() + size;
            self.scanned += len;
            let mut atom = &input[..len];
            match &<[u8; 4]>::from(header.kind) {
                b"ftyp" if self.scanned == len => (),
                b"moov" if self.pending.get(4..8) == Some(b"ftyp") => {
                    events.encounter(&cursor[..size])?;
                    let moov = Moov::decode(&mut atom).ok()?;
                    let init_bytes = &self.pending[..self.scanned];
                    let mut init = Init::parse_mp4(kind, moov, init_bytes)?;
                    init.check_limits(limits)?;
                    if self.init.as_ref().is_some_and(|old| !old.accepts(&init)) {
                        return None;
                    }
                    init.bytes = take_header(&mut self.pending, self.scanned);
                    self.initialize(init, used);
                    timeline.pending_init = false;
                    self.scanned = 0;
                }
                kind if standalone_box(kind) && self.fragment.is_none() => {
                    if self.scanned == len {
                        let _ = take_prefix(&mut self.pending, len);
                        *used -= len;
                        self.scanned = 0;
                    }
                }
                b"styp" | b"sidx" | b"emsg" | b"prft" | b"free" => (),
                b"moof"
                    if self.fragment.is_none()
                        && !timeline.pending_init
                        && self.pending.get(4..8) != Some(b"ftyp") =>
                {
                    let init = self.init.as_ref()?;
                    events.encounter(&cursor[..size])?;
                    let raw = atom;
                    let mut moof = Moof::decode(&mut atom).ok()?;
                    if let Some(protection) = &init.protection {
                        protection.validate(
                            moof.traf.first()?,
                            raw,
                            0,
                            init.defaults.default_sample_size,
                        )?;
                    }
                    let repaired = init.repair_tail(&mut moof);
                    let payload = payload::Payload::new(self.scanned - len, &moof, |_| {
                        Some(init.defaults.default_sample_size)
                    })?;
                    self.fragment = Some(Box::new(PendingFragment {
                        timing: init.fragment(&moof, |_| {})?,
                        payload,
                        moof,
                        rewrite: repaired,
                    }));
                }
                b"mdat" => {
                    let body = self.scanned - size..self.scanned;
                    let pending = self.fragment.as_mut()?;
                    if !pending.payload.accept(body.clone())? {
                        pending.rewrite = true;
                        continue;
                    }
                    let PendingFragment {
                        timing: f,
                        payload,
                        moof,
                        rewrite,
                    } = *self.fragment.take()?;
                    let bytes = take_prefix(&mut self.pending, self.scanned).freeze();
                    self.scanned = 0;
                    *used -= bytes.len();
                    if self.init.as_ref()?.protection.is_some()
                        && (rewrite || !payload.contiguous(body.clone()))
                    {
                        return None;
                    }
                    let bytes = if !payload.contiguous(body.clone()) {
                        trim::encode_fragment(moof, &payload.collect(0, &bytes))?
                    } else if rewrite {
                        trim::encode_fragment(moof, &bytes[body])?
                    } else {
                        bytes
                    };
                    let mut next = *timeline;
                    let restart = next.begin(std::iter::once((&*self, &f)))?;
                    let prepared = self.prepare(f, bytes, window, next.offset, restart)?;
                    *used = prepared.edit.total(self, *used)?;
                    self.commit(prepared, &mut next, restart, used);
                    *timeline = next;
                }
                _ => return None,
            }
        }
    }

    fn commit(
        &mut self,
        prepared: trim::Prepared,
        timeline: &mut Timeline,
        restart: bool,
        used: &mut usize,
    ) {
        if restart {
            self.last_decode = None;
        }
        self.decode_bias = prepared.bias;
        self.need_sync = prepared.need_sync;
        let Some(index) = prepared.inserted else {
            return;
        };
        let f = &prepared.edit.kept[index].0;
        self.last_decode = Some((f.last_decode.0, f.last_decode.1, f.scale));
        timeline.advance(f);
        if self.target == 0 {
            self.target = (f.end - f.start).div_ceil(u64::from(f.scale));
        }
        let replacing = !prepared.edit.range.is_empty();
        self.segments
            .splice(prepared.edit.range, prepared.edit.kept);
        if replacing {
            self.release_unused(used);
        }
    }

    fn abort(&mut self) -> usize {
        self.last_decode = None;
        self.decode_bias = 0;
        self.need_sync = true;
        self.scanned = 0;
        self.fragment = None;
        std::mem::take(&mut self.pending).len()
            + self.mpeg_audio.abort()
            + self.webm.as_mut().map_or(0, webm::Input::abort)
    }

    fn ranges(&self) -> Vec<TimeRange> {
        let mut ranges: Vec<TimeRange> = Vec::new();
        // Coalesce sub-frame gaps between groups (e.g. audio ends
        // slightly before video). Preserve holes of a full frame or more.
        let mut contiguous_until = 0.;
        for (f, _) in &self.segments {
            let start = f.start_seconds();
            let end = f.end_seconds();
            if let Some(last) = ranges.last_mut().filter(|_| start < contiguous_until) {
                last.end = end;
            } else {
                ranges.push(TimeRange { start, end });
            }
            contiguous_until =
                f.end.saturating_add(u64::from(f.last_decode.1)) as f64 / f64::from(f.scale);
        }
        ranges
    }

    fn range(&self) -> Option<[f64; 2]> {
        Some([
            self.segments.first()?.0.start_seconds(),
            self.segments.last()?.0.end_seconds(),
        ])
    }

    // Estimate space for the next append before any boxes are consumed.
    // A single append can add many DASH segments to a track.
    fn has_room_after(&self, removed: usize) -> bool {
        self.segments.len() - removed + self.last_growth.max(1) <= MAX_SEGMENTS
    }

    // Prefer a shared playback margin and three target durations per track.
    // Variable bitrate video can exhaust the budget even at the live edge.
    // Under pressure keep the previous complete fragment and the sync point
    // needed to decode it. Never evict the playhead or future media.
    fn removable(&self, position: f64, target: f64, pressure: bool) -> usize {
        let Some([_, end]) = self.range() else {
            return 0;
        };
        let mut count = if pressure {
            self.segments
                .partition_point(|(f, _)| f.end_seconds() <= position)
                .saturating_sub(1)
        } else {
            let before = (position - target).min(end - 3.0 * self.target as f64);
            self.segments
                .partition_point(|(f, _)| f.end_seconds() <= before)
        };
        count = count.min(self.segments.len().saturating_sub(1));
        while count > 0 && !self.segments[count].0.starts_with_sync {
            count -= 1;
        }
        count
    }
}

impl State {
    // Estimate a 30-second payload from the latest four fragments per track.
    // Sum coded durations so gaps and earlier bitrate switches don't skew it.
    fn retention_target(&self, available: Option<u64>) -> usize {
        let mut bytes_per_second = 0.;
        for track in self.tracks.values().filter(|t| !t.disabled) {
            let mut duration = 0.;
            let mut bytes = 0;
            for (fragment, data) in track.segments.iter().rev().take(4) {
                duration += fragment.end_seconds() - fragment.start_seconds();
                bytes += data.len();
            }
            if duration > 0. {
                bytes_per_second += bytes as f64 / duration;
            }
        }
        let memory = available.map_or(LIMIT as u64, |free| free / 12);
        let stream = (30. * bytes_per_second).ceil() as u64;
        stream.min(memory).clamp(MIN_TARGET as u64, LIMIT as u64) as usize
    }

    fn duration_bounds(&self) -> [f64; 2] {
        let mut latest_start = 0.0_f64;
        let mut latest_end = 0.0_f64;
        for track in self.tracks.values() {
            if let Some((tail, _)) = track.segments.last() {
                latest_start = latest_start.max(tail.last_seconds());
                latest_end = latest_end.max(tail.end_seconds());
            }
        }
        [latest_start, latest_end]
    }

    fn buffered(&self, include_disabled: bool) -> Vec<TimeRange> {
        let active = self
            .tracks
            .values()
            .filter(|track| include_disabled || !track.disabled);
        // Extend every final range before intersecting. Extending an already
        // intersected range could hide a gap on an earlier track.
        let end = self.ended.then(|| {
            active
                .clone()
                .filter_map(|t| t.segments.last())
                .map(|(f, _)| f.end_seconds())
                .fold(0., f64::max)
        });
        active
            .map(|track| {
                let mut ranges = track.ranges();
                if let (Some(last), Some(end)) = (ranges.last_mut(), end) {
                    last.end = end;
                }
                ranges
            })
            .reduce(|first, second| {
                let mut common = Vec::new();
                let (mut i, mut j) = (0, 0);
                while let (Some(a), Some(b)) = (first.get(i), second.get(j)) {
                    let start = a.start.max(b.start);
                    let end = a.end.min(b.end);
                    if start < end {
                        common.push(TimeRange { start, end });
                    }
                    if a.end <= b.end {
                        i += 1;
                    }
                    if b.end <= a.end {
                        j += 1;
                    }
                }
                common
            })
            .unwrap_or_default()
    }
}

impl Presentation {
    /// Check every initialization, including a new rendition on an existing buffer.
    pub fn with_mp4_limits(limits: Mp4Limits) -> Self {
        Self(Mutex::new(State {
            mp4_limits: Some(limits),
            ..State::default()
        }))
    }

    /// MP4 track ID and language from the initialization segment.
    pub fn track_info(&self, kind: &str) -> Option<(u32, String)> {
        let state = self.0.lock().ok()?;
        let init = state.tracks.get(kind)?.init.as_ref()?;
        Some((init.defaults.track_id, init.language.clone()))
    }

    /// Only selected protected sample entries with buffered media need a CDM.
    /// A PSSH box alone can also occur on a clear track.
    pub fn has_encrypted_media(&self) -> bool {
        self.0.lock().is_ok_and(|state| {
            state.tracks.values().any(|track| {
                !track.disabled
                    && track.segments.iter().any(|(fragment, _)| {
                        track
                            .config(fragment.init_id)
                            .is_some_and(|init| init.protection.is_some())
                    })
            })
        })
    }

    /// Keep disabled tracks buffered so they can be enabled again without a new append.
    pub fn select_track(&self, kind: &str, selected: bool) {
        if let Ok(mut state) = self.0.lock() {
            if let Some(track) = state.tracks.get_mut(kind) {
                track.disabled = !selected;
            }
        }
    }

    /// Dimensions of the video at the playhead. Keep the last frame in a
    /// gap or at EOF and use initialization metadata before the first frame.
    pub fn video_dimensions(&self, position: f64) -> Option<(u16, u16)> {
        let state = self.0.lock().ok()?;
        let track = state.tracks.get("video")?;
        if track.disabled {
            return None;
        }
        let init = track.init.as_ref()?;
        let next = track
            .segments
            .partition_point(|(f, _)| f.start_seconds() <= position);
        match track.segments.get(next.saturating_sub(1)) {
            Some((frame, _)) => track.config(frame.init_id)?.dimensions,
            None => init.dimensions,
        }
    }

    pub fn ranges(&self, kind: &str) -> Vec<f64> {
        let Ok(state) = self.0.lock() else {
            return Vec::new();
        };
        let ranges = if kind.is_empty() || kind == "mux" {
            state.buffered(kind == "mux")
        } else {
            state
                .tracks
                .get(kind)
                .map(Track::ranges)
                .unwrap_or_default()
        };
        ranges.into_iter().flat_map(|r| [r.start, r.end]).collect()
    }

    pub fn remove(&self, kind: &str, start: f64, end: f64) -> bool {
        let Ok(mut state) = self.0.lock() else {
            return false;
        };
        if !start.is_finite() || start < 0.0 || end.is_nan() || end <= start {
            return false;
        }
        let State { tracks, used, .. } = &mut *state;
        if kind == "mux" {
            // Commit all track edits together. Compressed payloads are shared Bytes.
            let mut edited = tracks.clone();
            let mut total = *used;
            if edited
                .values_mut()
                .any(|t| t.remove(start, end, &mut total).is_none())
            {
                return false;
            }
            *tracks = edited;
            *used = total;
        } else if let Some(track) = tracks.get_mut(kind) {
            if track.remove(start, end, used).is_none() {
                return false;
            }
        }
        state.ended = false;
        true
    }

    /// Payload bytes retained by this presentation, including partial boxes.
    pub fn retained_bytes(&self) -> usize {
        self.0.lock().map_or(LIMIT, |state| state.used)
    }

    /// Check all queued appends before copying data from the JS heap. All
    /// tracks advance together and a failed reservation keeps the old window.
    pub fn make_room(&self, incoming: usize, position: f64) -> Option<bool> {
        self.make_room_with_memory(incoming, position, None)
    }

    /// Use available device RAM (bytes) to trim past media sooner. This is
    /// a soft target: only the hard quota can reject an otherwise valid append.
    pub fn make_room_with_memory(
        &self,
        incoming: usize,
        position: f64,
        available: Option<u64>,
    ) -> Option<bool> {
        let mut state = self.0.lock().ok()?;
        if incoming > LIMIT || !position.is_finite() {
            return None;
        }
        if (state.used + incoming <= MIN_TARGET
            || state.used + incoming <= state.retention_target(available))
            && state.tracks.values().all(|t| t.has_room_after(0))
        {
            state.ended = false;
            return Some(false);
        }
        // AAC frame rounding can make its target one second longer than
        // video's. Use the same playback margin for both renditions.
        let target = state.tracks.values().map(|t| t.target).max().unwrap_or(0) as f64;
        let (pressure, reclaimed) = [false, true].into_iter().find_map(|pressure| {
            let mut reclaimed = 0;
            for track in state.tracks.values() {
                let count = track.removable(position, target, pressure);
                if !track.has_room_after(count) {
                    return None;
                }
                reclaimed += track.segments[..count]
                    .iter()
                    .map(|(_, b)| b.len())
                    .sum::<usize>();
            }
            (incoming <= LIMIT - state.used + reclaimed).then_some((pressure, reclaimed))
        })?;
        if reclaimed == 0 {
            state.ended = false;
            return Some(false);
        }
        // A refresh must not assign the continuing representation to
        // period zero when its predecessor leaves the playback window.
        let periods = dash::periods(&state);
        let State { tracks, used, .. } = &mut *state;
        for track in tracks.values_mut() {
            let count = track.removable(position, target, pressure);
            track.segments.drain(..count);
            track.release_unused(used);
            track.sequence += count as u64;
        }
        let first = dash::window_start(&state);
        state.period_start = periods
            .into_iter()
            .rev()
            .find(|&t| t <= first)
            .unwrap_or(0.);
        state.used -= reclaimed;
        state.ended = false;
        Some(true)
    }

    pub fn append(&self, kind: &str, data: &[u8]) -> Option<()> {
        self.append_window(
            kind,
            data,
            TimeRange {
                start: 0.,
                end: f64::INFINITY,
            },
        )
    }

    /// Keep only complete coded frames in the window, in presentation seconds.
    pub fn append_window(&self, kind: &str, data: &[u8], window: TimeRange) -> Option<()> {
        self.append_mp4(kind, data, window).map(drop)
    }

    /// Return CENC initialization data in encounter order for this append.
    /// Each value contains a complete group of consecutive PSSH boxes.
    pub fn append_mp4<'a>(
        &self,
        kind: &str,
        data: impl Into<Cow<'a, [u8]>>,
        window: TimeRange,
    ) -> Option<Vec<Vec<u8>>> {
        Some(
            self.append_input(kind, data.into(), window, InputFormat::Mp4)?
                .groups,
        )
    }

    /// Append WebM with an explicit track set.
    pub fn append_webm(&self, codec: WebmCodecs, data: &[u8], window: TimeRange) -> Option<()> {
        self.append_webm_to(codec.kind(), codec, data, window)
            .map(drop)
    }

    /// A buffer created for an unspecified MP4 track set may have only
    /// video. Keep its shared timeline when changing containers. Return
    /// the WebM ContentEncKeyIDs encountered in this append.
    pub fn append_webm_to<'a>(
        &self,
        kind: &str,
        codec: WebmCodecs,
        data: impl Into<Cow<'a, [u8]>>,
        window: TimeRange,
    ) -> Option<Vec<Vec<u8>>> {
        if kind != codec.kind() && !(kind == "mux" && codec.kind() == "video") {
            return None;
        }
        self.append_input(kind, data.into(), window, InputFormat::Webm(codec))
            .map(|events| events.groups)
    }

    /// Append ADTS-framed AAC-LC and generate timestamps in sequence mode.
    pub fn append_adts<'a>(&self, data: impl Into<Cow<'a, [u8]>>, window: TimeRange) -> Option<()> {
        self.append_input(
            "audio",
            data.into(),
            window,
            InputFormat::MpegAudio(mpeg_audio::Format::Adts),
        )
        .map(drop)
    }

    /// Append MPEG Layer III frames with generated presentation timestamps.
    pub fn append_mp3<'a>(&self, data: impl Into<Cow<'a, [u8]>>, window: TimeRange) -> Option<()> {
        self.append_input(
            "audio",
            data.into(),
            window,
            InputFormat::MpegAudio(mpeg_audio::Format::Mp3),
        )
        .map(drop)
    }

    fn append_input(
        &self,
        kind: &str,
        data: Cow<'_, [u8]>,
        window: TimeRange,
        format: InputFormat,
    ) -> Option<cenc::InitData> {
        let mut state = self.0.lock().ok()?;
        Self::append_locked(&mut state, kind, data, window, format)
    }

    fn append_locked(
        state: &mut State,
        kind: &str,
        data: Cow<'_, [u8]>,
        window: TimeRange,
        format: InputFormat,
    ) -> Option<cenc::InitData> {
        if !window.start.is_finite()
            || window.start < 0.
            || window.end.is_nan()
            || window.end <= window.start
        {
            return None;
        }
        if state.ended || data.len() > LIMIT - state.used {
            return None;
        }
        if kind == "mux" {
            // A repeated initialization must preserve the slot keys, so
            // BTreeMap iteration keeps the same order across the append.
            let mut before = [0; AUDIO_SLOTS.len() + 1];
            for (len, track) in before.iter_mut().zip(state.tracks.values()) {
                *len = track.segments.len();
            }
            let events = match format {
                InputFormat::Webm(codec) => state.append_webm_mux(codec, data, window)?,
                InputFormat::Mp4 if state.webm_mux.is_none() => state.append_mux(data, window)?,
                _ => return None,
            };
            for (track, len) in state.tracks.values_mut().zip(before) {
                track.last_growth = track.segments.len().saturating_sub(len);
            }
            return Some(events);
        }
        if state.mux.is_some() || !matches!(kind, "audio" | "video") {
            return None;
        }
        state.used += data.len();
        let State {
            tracks,
            used,
            timelines,
            mp4_limits,
            ..
        } = state;
        let timeline = timelines.entry(kind.into()).or_default();
        let track = tracks.entry(kind.into()).or_default();
        let before = track.segments.len();
        let result = match format {
            InputFormat::Mp4 => {
                track.append(kind, data, window, timeline, used, mp4_limits.as_ref())
            }
            InputFormat::Webm(codec) => track.append_webm(codec, data, window, timeline, used),
            InputFormat::MpegAudio(format) => track
                .append_mpeg_audio(format, data, window, timeline, used)
                .map(|_| Default::default()),
        };
        track.last_growth = track.segments.len().saturating_sub(before);
        if result.is_none() {
            *used -= track.abort();
            timeline.reset();
            return None;
        }
        result
    }

    /// Duration in movie seconds, or infinity if initialization omitted it.
    /// No value is available until the initialization segment is complete.
    pub fn initial_duration(&self, kind: &str) -> Option<f64> {
        let state = self.0.lock().ok()?;
        let track = if kind == "mux" {
            state
                .tracks
                .get("video")
                .or_else(|| state.tracks.get("audio"))
        } else {
            state.tracks.get(kind)
        }?;
        Some(track.init.as_ref()?.duration)
    }

    /// Discard one buffer, including initialization and any incomplete box.
    pub fn remove_track(&self, kind: &str) {
        if let Ok(mut state) = self.0.lock() {
            state.timelines.remove(kind);
            if kind == "mux" && state.mux.is_some() {
                *state = State {
                    mp4_limits: state.mp4_limits.take(),
                    ..State::default()
                };
            } else if let Some(track) = state.tracks.remove(kind) {
                state.used -= track.mpeg_audio.len()
                    + track.webm.as_ref().map_or(0, webm::Input::len)
                    + track.pending.len()
                    + track.init.map_or(0, |i| i.bytes.len())
                    + track
                        .previous
                        .values()
                        .map(|i| i.bytes.len())
                        .sum::<usize>()
                    + track.segments.iter().map(|(_, b)| b.len()).sum::<usize>();
            }
        }
    }

    pub fn abort(&self, kind: &str) {
        self.reset_parser(kind, false);
    }

    /// Keep existing media, but require a new initialization segment
    /// before accepting media following SourceBuffer.changeType().
    pub fn change_type(&self, kind: &str) {
        self.reset_parser(kind, true);
    }

    fn reset_parser(&self, kind: &str, change_type: bool) {
        if !matches!(kind, "audio" | "video" | "mux") {
            return;
        }
        if let Ok(mut state) = self.0.lock() {
            if change_type {
                state.ended = false;
                state.timelines.entry(kind.into()).or_default().pending_init = true;
            }
            if let Some(t) = state.timelines.get_mut(kind) {
                t.reset();
            }
            if kind == "mux" {
                for track in state.tracks.values_mut() {
                    track.last_decode = None;
                    track.decode_bias = 0;
                    track.need_sync = true;
                }
                if let Some(mut input) = state.webm_mux.take() {
                    state.used -= input.abort();
                    if change_type {
                        state.used -= input.len();
                    } else {
                        state.webm_mux = Some(input);
                    }
                }
                if let Some(bytes) = state.mux.as_mut() {
                    state.used -= std::mem::take(bytes).bytes.len();
                }
            } else if let Some(track) = state.tracks.get_mut(kind) {
                let mut released = track.abort();
                if change_type {
                    track.mpeg_audio = mpeg_audio::Input::default();
                    released += track.webm.take().map_or(0, |input| input.len());
                }
                state.used -= released;
            }
        }
    }

    /// The old route has been retired. Keep the track configuration so the
    /// app can resume appending media without repeating initialization data.
    pub fn reset(&self) -> bool {
        let Ok(mut state) = self.0.lock() else {
            return false;
        };
        let mut used = 0;
        for track in state.tracks.values_mut() {
            let init = track.init.take();
            let mut webm = track.webm.take();
            if let Some(input) = &mut webm {
                input.abort();
                used += input.len();
            }
            used += init.as_ref().map_or(0, |i| i.bytes.len());
            *track = Track {
                init,
                webm,
                disabled: track.disabled,
                ..Default::default()
            };
        }
        if let Some(input) = state.webm_mux.as_mut() {
            input.abort();
            used += input.len();
        }
        if let Some(pending) = state.mux.as_mut() {
            *pending = mux::Input::default();
        }
        state.used = used;
        state.ended = false;
        state.availability_start = None;
        state.period_start = 0.;
        true
    }

    /// Greatest coded frame start and end, including disabled tracks.
    /// MSE rejects durations before the former and rounds up to the latter.
    pub fn duration_bounds(&self) -> Option<[f64; 2]> {
        Some(self.0.lock().ok()?.duration_bounds())
    }

    /// Seal the presentation and return its longest track end, including
    /// the zero duration of an empty media source.
    pub fn end(&self) -> Option<f64> {
        let mut state = self.0.lock().ok()?;
        // Partial parser input is not an outstanding update. Leave it
        // unpublished so a later append can reopen and finish the box.
        state.ended = true;
        Some(state.duration_bounds()[1])
    }
}

impl Presentation {
    pub fn entry(&self) -> &'static str {
        "index.mpd"
    }

    pub fn buffered(&self) -> Option<Vec<TimeRange>> {
        Some(self.0.lock().ok()?.buffered(false))
    }

    pub fn read(&self, name: &str) -> Option<(Bytes, &'static str)> {
        let mut state = self.0.lock().ok()?;
        if name == self.entry() {
            return Some((dash::manifest(&mut state)?, "application/dash+xml"));
        }
        let (factor, name) = if let Some(rest) = name.strip_prefix("clock") {
            let (factor, name) = rest.split_once('-')?;
            let factor = factor.parse::<u32>().ok()?;
            if factor < 2 {
                return None;
            }
            (u64::from(factor), name)
        } else {
            (1, name)
        };
        let (stem, ext) = name.split_once('.')?;
        let (kind, idx) = stem.split_once('-').unwrap_or((stem, ""));
        let track = state.tracks.get(kind)?;
        let audio = media_kind(kind) == "audio";
        let webm = matches!(ext, "init.webm" | "webm");
        let mime = if webm {
            "audio/webm"
        } else if audio {
            "audio/mp4"
        } else {
            "video/mp4"
        };
        match ext {
            "mp4" | "init.webm" => {
                let (idx, raw) = idx
                    .strip_suffix("-raw")
                    .map_or((idx, false), |id| (id, true));
                let id = if stem == kind {
                    0
                } else {
                    idx.strip_prefix("init")?.parse().ok()?
                };
                let init = track.config(id)?;
                if webm != (init.codec == "vorbis") || init.divisor % factor != 0 {
                    return None;
                }
                Some((clock::init(init, raw, factor)?, mime))
            }
            "m4s" | "webm" => {
                // Resolve the clock before looking up a tick. The same tick may
                // refer to entirely different times after a configuration change.
                let (id, address) = match idx.strip_prefix("init") {
                    Some(raw) => {
                        let (id, address) = raw.split_once('-')?;
                        (id.parse::<u64>().ok()?, address)
                    }
                    None => (0, idx),
                };
                let init = track.config(id)?;
                if webm != (init.codec == "vorbis") {
                    return None;
                }
                let render = |bytes: Bytes| -> Option<_> {
                    Some((
                        if webm {
                            webm::vorbis::cluster(init, &bytes)?
                        } else if factor > 1 {
                            clock::fragment(&bytes, factor)?
                        } else {
                            bytes
                        },
                        mime,
                    ))
                };
                let scale = u128::from(init.scale);
                let (address, shift) = match address.strip_prefix("raw-") {
                    Some(raw) if audio && init.delay == 0 => (raw, init.media_time),
                    Some(_) => return None,
                    None => (address, 0),
                };
                let mut fields = address.split('-');
                let time = fields
                    .next()?
                    .parse::<u64>()
                    .ok()?
                    .checked_mul(factor)?
                    .checked_sub(shift)?;
                let index = track.segments.partition_point(|(f, _)| {
                    u128::from(f.end) * scale <= u128::from(time) * u128::from(f.scale)
                });
                let (f, bytes) = track.segments.get(index)?;
                if f.init_id != id || f.divisor % factor != 0 {
                    return None;
                }
                let Some(lower) = fields.next() else {
                    return (f.start == time).then(|| bytes.clone()).and_then(render);
                };
                let start = lower.parse::<u64>().ok()?;
                let end = fields.next()?.parse::<u64>().ok()?;
                if !audio || fields.next().is_some() || time < start || time >= end {
                    return None;
                }
                if f.start == time && f.end <= end {
                    return render(bytes.clone());
                }
                let slice = track.audio_slice(index, time, end)?;
                if slice.first.timestamp != time {
                    return None;
                }
                render(slice.encode()?)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mp4_atom::{Encode, Tfdt, Tfhd, Traf, Trun, TrunSamples};

    fn track() -> Track {
        Track {
            init: Some(Init {
                protection: None,
                language: "eng".into(),
                id: 0,
                duration: f64::INFINITY,
                description: Stsd::default(),
                defaults: Trex {
                    track_id: 1,
                    default_sample_size: 2,
                    default_sample_duration: 1024,
                    ..Default::default()
                },
                scale: 48000,
                divisor: 1,
                media_time: 1024,
                delay: 0,
                bytes: Bytes::from_static(b"init"),
                codec: "mp4a.40.2".into(),
                dimensions: None,
            }),
            ..Default::default()
        }
    }

    fn fragment(start: u64) -> Vec<u8> {
        fragment_with_flags(start, None)
    }

    fn fragment_with_flags(start: u64, first_flags: Option<u32>) -> Vec<u8> {
        let moof = Moof {
            traf: vec![Traf {
                tfhd: Tfhd {
                    track_id: 1,
                    ..Default::default()
                },
                tfdt: Some(Tfdt {
                    base_media_decode_time: start,
                }),
                trun: vec![Trun {
                    data_offset: None,
                    samples: TrunSamples::Inherited {
                        count: 3,
                        first_flags,
                    },
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        trim::encode_fragment(moof, b"abcdef").unwrap().to_vec()
    }

    #[test]
    fn track_runs_address_payloads_across_boxes_in_decode_order() {
        let source = Presentation::default();
        source
            .0
            .lock()
            .unwrap()
            .tracks
            .insert("audio".into(), track());
        let build = |offsets: [Option<i32>; 3], payload: &[u8]| {
            let mut moof = Moof::decode(&mut fragment(0).as_slice()).unwrap();
            moof.traf[0].trun = offsets
                .into_iter()
                .map(|data_offset| Trun {
                    data_offset,
                    samples: TrunSamples::Inherited {
                        count: 1,
                        first_flags: None,
                    },
                })
                .collect();
            let mut bytes = vec![];
            moof.encode(&mut bytes).unwrap();
            for run in &mut moof.traf[0].trun {
                if let Some(offset) = &mut run.data_offset {
                    *offset += bytes.len() as i32 + 8;
                }
            }
            bytes.clear();
            moof.encode(&mut bytes).unwrap();
            bytes.extend_from_slice(payload);
            bytes
        };
        let single = b"\0\0\0\x0emdatabcdef";
        for offsets in [
            [Some(0), Some(1), Some(4)],
            [Some(-1), Some(2), Some(4)],
            [Some(0), Some(2), Some(5)],
            [None, Some(2), Some(4)],
        ] {
            assert!(source.append("audio", &build(offsets, single)).is_none());
            assert!(source.ranges("audio").is_empty());
        }
        let bytes = build(
            [Some(11), None, Some(0)],
            b"\0\0\0\x0amdatef\0\0\0\x0dmdat_abcd",
        );
        let (head, end) = bytes.split_at(bytes.len() - 13);
        source.append("audio", head).unwrap();
        assert!(source.ranges("audio").is_empty());
        source.append("audio", end).unwrap();
        let data = source.read("audio-0.m4s").unwrap().0;
        assert!(data.ends_with(single));
        assert!(source.remove("audio", 0.0, 1024.0 / 48000.0));
        assert!(source
            .read("audio-1024.m4s")
            .unwrap()
            .0
            .ends_with(b"mdatef"));
    }

    #[test]
    fn multiplexed_interleaved_runs_are_atomic_and_keep_track_timing() {
        let source = Presentation::default();
        {
            let mut state = source.0.lock().unwrap();
            state.mux = Some(mux::Input::default());
            for (id, kind) in [(1, "video"), (2, "audio")] {
                let mut t = track();
                let init = t.init.as_mut().unwrap();
                init.defaults.track_id = id;
                init.media_time = 0;
                init.delay = if id == 1 { 480 } else { 0 };
                state.tracks.insert(kind.to_string(), t);
                state.used += 4;
            }
        }
        let interleaved = |audio_offset: i32| {
            let mut moof = Moof::default();
            for (id, offsets) in [(1, [0, 4]), (2, [audio_offset, 6])] {
                moof.traf.push(Traf {
                    tfhd: Tfhd {
                        track_id: id,
                        default_base_is_moof: true,
                        ..Default::default()
                    },
                    tfdt: Some(Tfdt::default()),
                    trun: offsets
                        .into_iter()
                        .map(|offset| Trun {
                            data_offset: Some(offset),
                            samples: TrunSamples::Inherited {
                                count: 1,
                                first_flags: None,
                            },
                        })
                        .collect(),
                    ..Default::default()
                });
            }
            let mut bytes = vec![];
            moof.encode(&mut bytes).unwrap();
            for t in &mut moof.traf {
                for run in &mut t.trun {
                    *run.data_offset.as_mut().unwrap() += bytes.len() as i32 + 8;
                }
            }
            bytes.clear();
            moof.encode(&mut bytes).unwrap();
            bytes.extend_from_slice(b"\0\0\0\x10mdatVVaaWWbb");
            bytes
        };
        for offset in [-1, 0, 8] {
            assert!(source.append("mux", &interleaved(offset)).is_none());
            assert!(source.ranges("video").is_empty());
            assert_eq!(source.retained_bytes(), 8);
        }
        let valid = interleaved(2);
        let mut input = valid.as_slice();
        let mut malformed = Moof::decode(&mut input).unwrap();
        malformed.traf[1].tfhd.default_base_is_moof = false;
        let mut bad = vec![];
        malformed.encode(&mut bad).unwrap();
        bad.extend_from_slice(input);
        assert!(source.append("mux", &bad).is_none());
        assert_eq!(source.retained_bytes(), 8);

        // A complete header and partial mdat must not survive abort or seek.
        let partial = &valid[..valid.len() - 1];
        source.append("mux", partial).unwrap();
        assert_eq!(source.retained_bytes(), 8 + partial.len());
        source.abort("mux");
        assert_eq!(source.retained_bytes(), 8);
        source.append("mux", partial).unwrap();
        assert!(source.reset());
        assert_eq!(source.retained_bytes(), 8);
        for chunk in valid.chunks(7) {
            source.append("mux", chunk).unwrap();
        }
        let audio = source.read("audio-0.m4s").unwrap().0;
        let video = source.read("video-480.m4s").unwrap().0;
        assert!(audio.ends_with(b"aabb"));
        assert!(video.ends_with(b"VVWW"));
        // Overlapping byte extents invalidate the entire replacement, even
        // when the first track's sample sizes and timestamps are valid.
        let mut bad = interleaved(0);
        let len = bad.len();
        bad[len - 8..].fill(42);
        assert!(source.append("mux", &bad).is_none());
        assert_eq!(source.read("video-480.m4s").unwrap().0, video);
        assert_eq!(source.read("audio-0.m4s").unwrap().0, audio);
        assert_eq!(source.ranges("mux"), [0.01, 2048. / 48000.]);
        assert_eq!(source.retained_bytes(), 8 + audio.len() + video.len());
        assert_eq!(source.end(), Some(2528. / 48000.));
        assert_eq!(source.ranges("mux"), [0.01, 2528. / 48000.]);
        assert_eq!(source.ranges("audio"), [0., 2048. / 48000.]);
        assert!(source.remove("mux", 0., f64::INFINITY));
        assert!(source.ranges("mux").is_empty());
        assert_eq!(source.end(), Some(0.));
        source.remove_track("mux");
        assert_eq!(source.retained_bytes(), 0);
    }

    #[test]
    fn split_boxes_and_encoder_delay_preserve_a_contiguous_timeline() {
        let bytes = fragment(0);
        let source = Presentation::default();
        source
            .0
            .lock()
            .unwrap()
            .tracks
            .insert("audio".into(), track());
        for b in &bytes[..bytes.len() - 1] {
            source.append("audio", &[*b]).unwrap();
            assert!(source.ranges("audio").is_empty());
            assert!(source.read("audio-0.m4s").is_none());
        }
        assert_eq!(source.end(), Some(0.));
        assert!(source.read("audio-0.m4s").is_none());
        source.make_room(1, 0.).unwrap();
        let next = fragment(3072);
        let tail = [&bytes[bytes.len() - 1..], &next].concat();
        source.append("audio", &tail).unwrap();
        assert_eq!(source.ranges("audio"), [0.0, 5120.0 / 48000.0]);
        assert_eq!(source.read("audio-0.m4s").unwrap().0, bytes);
        assert_eq!(source.read("audio-2048.m4s").unwrap().0, next);
        assert!(source.read("../audio-2048.m4s").is_none());
        assert!(source.read("video-0.m4s").is_none());
        source.end().unwrap();
        assert!(source.append("audio", &next).is_none());
        assert!(source.read("audio.m3u8").is_none());
        assert!(source.read("index.m3u8").is_none());
    }

    #[test]
    fn sequence_offsets_protect_every_audio_clock_regardless_of_track_order() {
        let source = Presentation::default();
        let mut audio = track();
        audio.init.as_mut().unwrap().scale = 44100;
        source
            .0
            .lock()
            .unwrap()
            .tracks
            .insert("audio".into(), audio);
        source.append("audio", &fragment(0)).unwrap();
        let end = 2048. / 44100.;
        assert!(source.set_sequence("mux", true));
        assert!(source.set_timestamp_offset("mux", end));
        let state = source.0.lock().unwrap();
        let track = &state.tracks["audio"];
        let mut a = track.segments[0].0.clone();
        let mut b = a.clone();
        // 2048 ticks at 44.1 kHz round down at 48 kHz but up at 24 kHz.
        // The first 48 kHz packet must not overlap the previous 44.1 kHz packet.
        a.scale = 48000;
        b.scale = 24000;
        for pair in [[&a, &b], [&b, &a]] {
            let mut timeline = state.timelines["mux"];
            timeline
                .begin(pair.into_iter().map(|f| (track, f)))
                .unwrap();
            assert_eq!(timeline.offset, 2230. / 48000.);
        }
    }

    #[test]
    fn multiplexed_ranges_intersect_every_track_before_and_after_end() {
        let source = Presentation::default();
        for kind in ["audio", "video"] {
            let mut t = track();
            let init = t.init.as_mut().unwrap();
            init.media_time = 0;
            init.scale = 1024;
            source.0.lock().unwrap().tracks.insert(kind.into(), t);
        }
        for start in [0, 3072, 6144] {
            source.append("audio", &fragment(start)).unwrap();
        }
        for start in [1024, 6144] {
            source.append("video", &fragment(start)).unwrap();
        }
        // The alternate ends before the second video range. Disabling it
        // changes playback ranges but keeps it in SourceBuffer.buffered.
        {
            let mut state = source.0.lock().unwrap();
            let mut alt = state.tracks["audio"].clone();
            alt.segments.truncate(1);
            alt.disabled = true;
            state.tracks.insert("audio2".into(), alt);
        }
        assert_eq!(source.ranges("mux"), [1., 3.]);
        assert_eq!(source.ranges(""), [1., 4., 6., 9.]);
        source.select_track("audio2", true);
        assert_eq!(source.ranges(""), [1., 3.]);
        assert_eq!(source.end(), Some(9.));
        assert_eq!(source.ranges("mux"), [1., 4., 6., 9.]);
        assert_eq!(source.ranges(""), [1., 4., 6., 9.]);
    }

    #[test]
    fn selection_filters_playback_without_discarding_buffered_samples() {
        let source = Presentation::default();
        for kind in ["audio", "video"] {
            let mut t = track();
            let init = t.init.as_mut().unwrap();
            init.media_time = 0;
            init.scale = 1024;
            source.0.lock().unwrap().tracks.insert(kind.into(), t);
            source.append(kind, &fragment(0)).unwrap();
        }
        source.append("video", &fragment(3072)).unwrap();
        let manifest =
            || String::from_utf8(source.read(source.entry()).unwrap().0.to_vec()).unwrap();
        assert_eq!(source.ranges(""), [0., 3.]);
        let bytes = source.retained_bytes();
        source.select_track("audio", false);
        assert_eq!(source.ranges("audio"), [0., 3.]);
        assert_eq!(source.ranges(""), [0., 6.]);
        assert!(!manifest().contains("audio/mp4"));
        assert!(manifest().contains("video/mp4"));
        source.select_track("video", false);
        assert_eq!(source.duration_bounds(), Some([5., 6.]));
        assert!(source.buffered().unwrap().is_empty());
        assert!(source.read(source.entry()).is_none());
        source.select_track("audio", true);
        assert_eq!(source.ranges(""), [0., 3.]);
        assert!(manifest().contains("audio/mp4"));
        assert!(!manifest().contains("video/mp4"));
        assert_eq!(source.retained_bytes(), bytes);
        assert!(source.reset());
        for kind in ["audio", "video"] {
            source.append(kind, &fragment(0)).unwrap();
        }
        assert!(!manifest().contains("video/mp4"));
    }

    #[test]
    fn dash_refresh_keeps_the_same_period_origin_through_end_of_stream() {
        use quick_xml::{events::Event, Reader};

        let source = Presentation::default();
        assert_eq!(source.entry(), "index.mpd");
        assert!(source.read(source.entry()).is_none());
        source
            .0
            .lock()
            .unwrap()
            .tracks
            .insert("audio".into(), track());
        let snapshot = || {
            let (body, mime) = source.read(source.entry()).unwrap();
            assert_eq!(mime, "application/dash+xml");
            let mut reader = Reader::from_reader(body.as_ref());
            let Event::Start(mpd) = reader.read_event().unwrap() else {
                panic!("missing MPD")
            };
            assert_eq!(mpd.name().as_ref(), "MPD");
            let attr = |name: &str| {
                let value = mpd.try_get_attribute(name).unwrap().unwrap().value;
                value.into_owned()
            };
            (attr("type"), attr("availabilityStartTime"))
        };
        source.append("audio", &fragment(0)).unwrap();
        let (kind, origin) = snapshot();
        assert_eq!(kind, "dynamic");
        assert!(!origin.contains('.'));
        source.append("audio", &fragment(3072)).unwrap();
        assert_eq!(snapshot(), (kind, origin.clone()));
        source.end().unwrap();
        assert_eq!(snapshot(), ("static".into(), origin));
    }

    #[test]
    fn removal_reopens_and_refills_disjoint_tracks_without_changing_later_urls() {
        let source = Presentation::default();
        for kind in ["audio", "video"] {
            let mut t = track();
            let init = t.init.as_mut().unwrap();
            init.media_time = 0;
            init.scale = 1536;
            source.0.lock().unwrap().tracks.insert(kind.into(), t);
            for n in 0..5 {
                source.append(kind, &fragment(n * 3072)).unwrap();
            }
        }
        source.end().unwrap();
        assert!(source.remove("video", 2., 4.));
        assert!(source.remove("audio", 6., 8.));
        assert_eq!(source.ranges(""), [0., 2., 4., 6., 8., 10.]);
        assert_eq!(source.0.lock().unwrap().used, 8 * fragment(0).len());
        assert!(source.read("video-3072.m4s").is_none());
        assert_eq!(source.read("video-6144.m4s").unwrap().0, fragment(6144));
        assert!(source.append("video", &fragment(3071)).is_none());
        source.append("video", &fragment(3072)).unwrap();
        assert_eq!(source.ranges(""), [0., 6., 8., 10.]);
        assert!(source.remove("audio", 0., f64::INFINITY));
        assert!(source.ranges("").is_empty());
        assert_eq!(source.0.lock().unwrap().used, 5 * fragment(0).len());
        // Starting in the hole and extending one tick into the next
        // fragment replaces its first sample, whose PTS is inside the edit.
        assert!(source.remove("video", 2., 4.));
        source.append("video", &fragment(3073)).unwrap();
        assert_eq!(source.read("video-3073.m4s").unwrap().0, fragment(3073));
        assert!(source.read("video-6144.m4s").is_none());
        assert!(source.read("video-7168.m4s").unwrap().0.ends_with(b"cdef"));
    }

    #[test]
    fn audio_frame_crossing_a_period_is_only_served_in_the_first_period() {
        let source = Presentation::default();
        let mut audio = track();
        audio.init.as_mut().unwrap().media_time = 0;
        source
            .0
            .lock()
            .unwrap()
            .tracks
            .insert("audio".into(), audio);
        source.append("audio", &fragment(0)).unwrap();
        let (before, _) = source.read("audio-0-0-1500.m4s").unwrap();
        assert!(before.ends_with(b"mdatabcd"));
        assert!(source.read("audio-1024-1500-3072.m4s").is_none());
        let (after, _) = source.read("audio-2048-1500-3072.m4s").unwrap();
        assert!(after.ends_with(b"mdatef"));
    }

    #[test]
    fn equal_ticks_on_different_video_clocks_address_distinct_fragments() {
        let source = Presentation::default();
        let mut video = track();
        let init = video.init.as_mut().unwrap();
        init.media_time = 0;
        init.scale = 2048;
        init.dimensions = Some((320, 180));
        let mut next = init.clone();
        next.scale = 1024;
        assert!(init.accepts(&next));
        {
            let mut state = source.0.lock().unwrap();
            state.used = init.bytes.len();
            state.tracks.insert("video".into(), video);
        }
        assert!(source.set_sequence("video", true));
        assert!(source.set_timestamp_offset("video", 1.5));
        let first = fragment(3072);
        source.append("video", &first).unwrap();
        {
            let mut state = source.0.lock().unwrap();
            let State { tracks, used, .. } = &mut *state;
            *used += next.bytes.len();
            tracks.get_mut("video").unwrap().initialize(next, used);
        }
        let mut second = fragment(0);
        *second.last_mut().unwrap() = b'Z';
        source.append("video", &second).unwrap();
        assert_eq!(source.ranges("video"), [1.5, 6.]);
        assert_eq!(source.read("video-3072.m4s").unwrap().0, first);
        assert_eq!(source.timestamp_offset("video"), 3.);
        assert!(source
            .read("video-init1-3072.m4s")
            .unwrap()
            .0
            .ends_with(b"abcdeZ"));
        assert!(source.remove("video", 2., 4.));
        assert_eq!(source.ranges("video"), [1.5, 2., 4., 6.]);
        assert!(source.read("video-init1-3072.m4s").is_none());
        assert!(source
            .read("video-init1-4096.m4s")
            .unwrap()
            .0
            .ends_with(b"cdeZ"));
        assert!(source.read("video-4096.m4s").is_none());
    }

    #[test]
    fn configuration_follows_retained_frames_through_trim_and_removal() {
        let source = Presentation::default();
        let mut video = track();
        let init = video.init.as_mut().unwrap();
        init.media_time = 0;
        init.scale = 1024;
        init.dimensions = Some((320, 180));
        let mut high = init.clone();
        high.description
            .codecs
            .push(Codec::Avc1(Default::default()));
        high.dimensions = Some((640, 360));
        high.bytes = Bytes::from_static(b"second");
        {
            let mut state = source.0.lock().unwrap();
            state.used = init.bytes.len();
            state.tracks.insert("video".into(), video);
        }
        source.append("video", &fragment(0)).unwrap();
        {
            let mut state = source.0.lock().unwrap();
            let State { tracks, used, .. } = &mut *state;
            *used += high.bytes.len();
            tracks.get_mut("video").unwrap().initialize(high, used);
        }
        assert_eq!(source.video_dimensions(0.), Some((320, 180)));
        assert!(source.remove("video", 0., 1.));
        source.append("video", &fragment(3072)).unwrap();
        assert_eq!(source.video_dimensions(2.999), Some((320, 180)));
        assert_eq!(source.video_dimensions(3.), Some((640, 360)));
        assert_eq!(source.video_dimensions(6.), Some((640, 360)));
        assert_eq!(source.read("video.mp4").unwrap().0.as_ref(), b"init");
        assert_eq!(
            source.read("video-init1.mp4").unwrap().0.as_ref(),
            b"second"
        );
        assert!(source.remove("video", 0., 3.));
        assert!(source.read("video.mp4").is_none());
        assert_eq!(source.retained_bytes(), 6 + fragment(3072).len());
        source.remove_track("video");
        assert_eq!(source.video_dimensions(0.), None);
        assert_eq!(source.retained_bytes(), 0);
    }

    #[test]
    fn change_type_discards_partial_input_and_requires_fresh_initialization() {
        let source = Presentation::default();
        source
            .0
            .lock()
            .unwrap()
            .tracks
            .insert("audio".into(), track());
        let first = fragment(0);
        source.append("audio", &first).unwrap();
        let second = fragment(3072);
        source.append("audio", &second[..second.len() - 1]).unwrap();
        assert_eq!(source.end(), Some(2048. / 48000.));
        source.change_type("audio");
        assert_eq!(source.retained_bytes(), first.len());
        source.abort("audio");
        assert!(source.append("audio", &second).is_none());
        assert_eq!(source.read("audio-0.m4s").unwrap().0, first);
        assert!(source.read("audio-2048.m4s").is_none());
        assert_eq!(source.retained_bytes(), first.len());
    }

    #[test]
    fn replacement_preserves_unaffected_samples_and_releases_old_bytes() {
        let source = Presentation::default();
        let mut audio = track();
        let init = audio.init.as_mut().unwrap();
        init.media_time = 0;
        init.scale = 1024;
        source
            .0
            .lock()
            .unwrap()
            .tracks
            .insert("audio".into(), audio);
        source.append("audio", &fragment(0)).unwrap();
        source.append("audio", &fragment(3072)).unwrap();
        let mut replacement = fragment(2048);
        let len = replacement.len();
        replacement[len - 6..].copy_from_slice(b"UVWXYZ");
        for _ in 0..2 {
            source.append("audio", &replacement).unwrap();
            assert_eq!(source.ranges("audio"), [0., 6.]);
            let left = source.read("audio-0.m4s").unwrap().0;
            let right = source.read("audio-5120.m4s").unwrap().0;
            assert!(left.ends_with(b"abcd"));
            assert!(right.ends_with(b"ef"));
            assert_eq!(source.read("audio-2048.m4s").unwrap().0, replacement);
            assert!(source.read("audio-3072.m4s").is_none());
            assert_eq!(source.retained_bytes(), left.len() + len + right.len());
        }
    }

    #[test]
    fn only_a_uniform_video_run_can_supply_a_missing_final_duration() {
        for (kind, durations, valid) in [
            ("video", [100, 100, 0], true),
            ("video", [100, 101, 0], false),
            ("video", [100, 0, 100], false),
            ("audio", [100, 100, 0], false),
        ] {
            let source = Presentation::default();
            let mut input = track();
            let init = input.init.as_mut().unwrap();
            init.media_time = 0;
            init.dimensions = (kind == "video").then_some((320, 180));
            source.0.lock().unwrap().tracks.insert(kind.into(), input);
            let samples = durations
                .into_iter()
                .map(|duration| mp4_atom::TrunEntry {
                    size: Some(2),
                    duration: Some(duration),
                    cts: None,
                    flags: None,
                })
                .collect();
            let bytes = remux::fragment(1, 1, 0, samples, b"abcdef").unwrap();
            let split = bytes.len() - 6;
            assert_eq!(source.append(kind, &bytes[..split]).is_some(), valid);
            if valid {
                source.append(kind, &bytes[split..]).unwrap();
                let data = source.read("video-0.m4s").unwrap().0;
                let output = Moof::decode(&mut data.as_ref()).unwrap();
                assert!(output.traf[0].trun[0]
                    .samples
                    .iter()
                    .all(|s| s.duration == Some(100)));
                assert!(data.ends_with(b"abcdef"));
            } else {
                assert!(source.ranges(kind).is_empty());
            }
        }
    }

    #[test]
    fn compatible_owned_fragment_keeps_its_allocation_through_dash_reads() {
        let source = Presentation::default();
        let mut video = track();
        video.init.as_mut().unwrap().media_time = 0;
        source
            .0
            .lock()
            .unwrap()
            .tracks
            .insert("video".into(), video);
        let input = fragment(0);
        let allocation = input.as_ptr();
        source
            .append_mp4(
                "video",
                input,
                TimeRange {
                    start: 0.,
                    end: f64::INFINITY,
                },
            )
            .unwrap();
        let served = source.read("video-0.m4s").unwrap().0;
        assert_eq!(served, fragment(0));
        assert_eq!(served.as_ptr(), allocation);
        assert_eq!(source.read("video-0.m4s").unwrap().0.as_ptr(), allocation);
        assert!(source.remove("video", 0., 1.));
        assert!(served.is_unique(), "empty parser still owns evicted data");
    }

    #[test]
    fn standalone_boxes_release_partial_append_storage_on_completion() {
        for kind in ["video", "mux"] {
            let source = Presentation::default();
            let padding = b"\0\0\0\x0cfreeabcd";
            source.append(kind, &padding[..9]).unwrap();
            assert_eq!(source.retained_bytes(), 9);
            source.append(kind, &padding[9..]).unwrap();
            assert_eq!(source.retained_bytes(), 0);
            assert!(source.set_timestamp_offset(kind, 1.0));
        }
    }

    #[test]
    fn video_splice_materializes_inherited_durations_only_at_the_cut() {
        let source = Presentation::default();
        let mut video = track();
        let init = video.init.as_mut().unwrap();
        init.media_time = 0;
        init.scale = 1024;
        init.dimensions = Some((320, 180));
        source
            .0
            .lock()
            .unwrap()
            .tracks
            .insert("video".into(), video);
        source.append("video", &fragment(0)).unwrap();
        source.append("video", &fragment(1536)).unwrap();
        assert_eq!(source.ranges("video"), [0., 4.5]);
        let left = source.read("video-0.m4s").unwrap().0;
        assert!(left.ends_with(b"abcd"));
        let moof = Moof::decode(&mut left.as_ref()).unwrap();
        let durations: Vec<_> = moof.traf[0].trun[0]
            .samples
            .iter()
            .map(|s| s.duration)
            .collect();
        assert_eq!(durations, [Some(1024), Some(512)]);
        assert_eq!(source.read("video-1536.m4s").unwrap().0, fragment(1536));
    }

    #[test]
    fn shortening_a_reference_picture_preserves_the_following_b_frame_pts() {
        let source = Presentation::default();
        let mut video = track();
        let init = video.init.as_mut().unwrap();
        init.media_time = 0;
        init.scale = 1024;
        init.dimensions = Some((320, 180));
        source
            .0
            .lock()
            .unwrap()
            .tracks
            .insert("video".into(), video);
        let samples = [0, 1024, -1024]
            .into_iter()
            .map(|cts| mp4_atom::TrunEntry {
                size: Some(2),
                duration: Some(1024),
                cts: Some(cts),
                flags: None,
            })
            .collect();
        let original = remux::fragment(1, 1, 0, samples, b"abcdef").unwrap();
        source.append("video", &original).unwrap();
        source.append("video", &fragment(2560)).unwrap();
        let prefix = source.read("video-0.m4s").unwrap().0;
        let moof = Moof::decode(&mut prefix.as_ref()).unwrap();
        let mut times = Vec::new();
        let state = source.0.lock().unwrap();
        let init = state.tracks["video"].init.as_ref().unwrap();
        init.fragment(&moof, |s| times.push((s.timestamp, s.duration)))
            .unwrap();
        assert_eq!(times, [(0, 1024), (2048, 512), (1024, 1024)]);
    }

    #[test]
    fn video_replacement_holds_the_last_decodable_picture_only_over_lost_dependencies() {
        // Decode order I P B P B. Replacing the second P also discards
        // the trailing B that was displayed before it.
        for (lost_pts, replace, expected_end) in [
            (3072, true, 3584),  // A continuous prefix followed by the lost B picture.
            (3328, true, 3072),  // A pre-existing hole before the lost B picture.
            (3072, false, 3072), // Explicit removal leaves the gap intact.
        ] {
            let source = Presentation::default();
            let mut video = track();
            let init = video.init.as_mut().unwrap();
            init.media_time = 0;
            init.scale = 1024;
            init.dimensions = Some((320, 180));
            source
                .0
                .lock()
                .unwrap()
                .tracks
                .insert("video".into(), video);
            let samples = [0, 2048, 1024, 4096, lost_pts]
                .into_iter()
                .enumerate()
                .map(|(i, pts)| mp4_atom::TrunEntry {
                    size: Some(2),
                    duration: Some(1024),
                    cts: Some(pts - i as i64 * 1024),
                    flags: Some(if i == 0 { 0x02000000 } else { 0x01010000 }),
                })
                .collect();
            let original = remux::fragment(1, 1, 0, samples, b"abcdefghij").unwrap();
            source.append("video", &original).unwrap();
            if replace {
                source.append("video", &fragment(3584)).unwrap();
            } else {
                assert!(source.remove("video", 3.5, f64::INFINITY));
            }
            let prefix = source.read("video-0.m4s").unwrap().0;
            assert!(prefix.ends_with(b"abcdef"));
            let moof = Moof::decode(&mut prefix.as_ref()).unwrap();
            let mut times = Vec::new();
            let state = source.0.lock().unwrap();
            let init = state.tracks["video"].init.as_ref().unwrap();
            let retained = init
                .fragment(&moof, |s| times.push((s.timestamp, s.duration)))
                .unwrap();
            assert_eq!(retained.end, expected_end);
            assert_eq!(
                times,
                [(0, 1024), (2048, expected_end as u32 - 2048), (1024, 1024)]
            );
        }
    }

    #[test]
    fn replacement_discards_dependent_video_until_the_next_sync_sample() {
        let source = Presentation::default();
        let mut video = track();
        let init = video.init.as_mut().unwrap();
        init.media_time = 0;
        init.scale = 1024;
        init.defaults.default_sample_flags = 0x01010000;
        source
            .0
            .lock()
            .unwrap()
            .tracks
            .insert("video".into(), video);
        let keyframe = |time| fragment_with_flags(time, Some(0x02000000));
        source.append("video", &keyframe(0)).unwrap();
        source.append("video", &fragment(3072)).unwrap();
        source.append("video", &keyframe(6144)).unwrap();
        source.append("video", &keyframe(1024)).unwrap();
        assert_eq!(source.ranges("video"), [0., 4., 6., 9.]);
        assert!(source.read("video-0.m4s").unwrap().0.ends_with(b"ab"));
        assert!(source.read("video-3072.m4s").is_none());
        assert_eq!(source.read("video-6144.m4s").unwrap().0, keyframe(6144));
    }

    #[test]
    fn sequence_retimes_repeated_fragments_and_respects_explicit_group_starts() {
        let source = Presentation::default();
        let mut video = track();
        let init = video.init.as_mut().unwrap();
        init.media_time = 0;
        init.scale = 1024;
        source
            .0
            .lock()
            .unwrap()
            .tracks
            .insert("video".into(), video);
        assert!(source.set_sequence("video", true));
        let input = fragment(6144);
        source.append("video", &input[..input.len() - 1]).unwrap();
        assert!(!source.set_timestamp_offset("video", 10.));
        assert!(!source.set_sequence("video", false));
        source.append("video", &input[input.len() - 1..]).unwrap();
        assert_eq!(source.timestamp_offset("video"), -6.);
        source.append("video", &input).unwrap();
        assert_eq!(source.timestamp_offset("video"), -3.);
        assert_eq!(source.ranges("video"), [0., 6.]);
        assert!(source.set_timestamp_offset("video", 12.));
        source.append("video", &input).unwrap();
        assert_eq!(source.timestamp_offset("video"), 6.);
        source.abort("video");
        source.append("video", &input).unwrap();
        assert_eq!(source.ranges("video"), [0., 6., 12., 18.]);
        for tick in [0, 3072, 12288, 15360] {
            let bytes = source.read(&format!("video-{tick}.m4s")).unwrap().0;
            assert!(bytes.ends_with(b"abcdef"));
            let moof = Moof::decode(&mut &bytes[..]).unwrap();
            assert_eq!(
                moof.traf[0].tfdt.as_ref().unwrap().base_media_decode_time,
                tick
            );
        }
    }

    #[test]
    fn append_window_keeps_complete_frames_without_changing_existing_data() {
        let source = Presentation::default();
        let mut audio = track();
        let init = audio.init.as_mut().unwrap();
        init.media_time = 0;
        init.scale = 1024;
        source
            .0
            .lock()
            .unwrap()
            .tracks
            .insert("audio".into(), audio);
        let first = fragment(0);
        source.append("audio", &first).unwrap();
        let window = TimeRange {
            start: 3.1,
            end: 5.9,
        };
        for chunk in fragment(3072).chunks(7) {
            source.append_window("audio", chunk, window).unwrap();
        }
        let retained = source.read("audio-4096.m4s").unwrap().0;
        assert!(retained.ends_with(b"cd"));
        assert_eq!(source.ranges("audio"), [0., 3., 4., 5.]);
        assert_eq!(source.read("audio-0.m4s").unwrap().0, first);
        source
            .append_window("audio", &fragment(6144), window)
            .unwrap();
        assert_eq!(source.retained_bytes(), first.len() + retained.len());
        assert_eq!(source.end(), Some(5.));
    }

    #[test]
    fn dropped_frame_requires_a_sync_sample_even_after_window_changes() {
        let source = Presentation::default();
        let mut video = track();
        let init = video.init.as_mut().unwrap();
        init.media_time = 0;
        init.scale = 1024;
        init.defaults.default_sample_flags = 0x01010000;
        source
            .0
            .lock()
            .unwrap()
            .tracks
            .insert("video".into(), video);
        let keyframe = |time| fragment_with_flags(time, Some(0x02000000));
        source
            .append_window("video", &keyframe(0), TimeRange { start: 0., end: 2. })
            .unwrap();
        source.append("video", &fragment(3072)).unwrap();
        assert_eq!(source.ranges("video"), [0., 2.]);
        source.append("video", &keyframe(6144)).unwrap();
        assert_eq!(source.ranges("video"), [0., 2., 6., 9.]);
    }

    #[test]
    fn removing_one_track_releases_initialization_fragments_and_pending_bytes() {
        let source = Presentation::default();
        {
            let mut state = source.0.lock().unwrap();
            state.tracks.insert("audio".into(), track());
            state.used = 4;
        }
        source.append("audio", &fragment(0)).unwrap();
        source.append("audio", &[1, 2, 3]).unwrap();
        source.append("video", &[4, 5]).unwrap();
        assert_eq!(source.initial_duration("audio"), Some(f64::INFINITY));
        source.remove_track("audio");
        assert!(source.initial_duration("audio").is_none());
        assert!(source.read("audio.mp4").is_none());
        assert_eq!(source.retained_bytes(), 2);
        source.remove_track("video");
        assert_eq!(source.retained_bytes(), 0);
    }

    #[test]
    fn trim_preserves_partial_samples_and_drops_dependencies_until_sync() {
        let source = Presentation::default();
        let mut t = track();
        let init = t.init.as_mut().unwrap();
        init.media_time = 0;
        init.scale = 1024;
        source.0.lock().unwrap().tracks.insert("audio".into(), t);
        let data = fragment(0);
        source.append("audio", &data).unwrap();
        assert!(source.remove("audio", 0.1, 0.9));
        assert_eq!(source.read("audio-0.m4s").unwrap().0, data);
        assert!(source.remove("audio", 0.5, 2.0));
        assert_eq!(source.ranges("audio"), [0., 1., 2., 3.]);
        let prefix = source.read("audio-0.m4s").unwrap().0;
        let suffix = source.read("audio-2048.m4s").unwrap().0;
        assert!(prefix.ends_with(b"ab"));
        assert!(suffix.ends_with(b"ef"));
        assert_eq!(source.0.lock().unwrap().used, prefix.len() + suffix.len());

        let mut video = track();
        let init = video.init.as_mut().unwrap();
        init.media_time = 0;
        init.scale = 1024;
        init.defaults.default_sample_flags = 0x01010000;
        let sync = fragment_with_flags(0, Some(0x02000000));
        source
            .0
            .lock()
            .unwrap()
            .tracks
            .insert("video".into(), video);
        source.append("video", &sync).unwrap();
        source.append("video", &fragment(3072)).unwrap();
        assert!(source.remove("video", 1., 1.5));
        assert_eq!(source.ranges("video"), [0., 1.]);
    }

    #[test]
    fn dynamic_dash_does_not_publish_audio_into_a_future_video_period() {
        let source = Presentation::default();
        for (kind, count) in [("audio", 4), ("video", 2)] {
            let mut t = track();
            let init = t.init.as_mut().unwrap();
            init.media_time = 0;
            init.scale = 1536;
            if kind == "video" {
                init.dimensions = Some((320, 180));
            }
            source.0.lock().unwrap().tracks.insert(kind.into(), t);
            for n in 0..count {
                source.append(kind, &fragment(n * 3072)).unwrap();
            }
        }
        let manifest =
            || String::from_utf8(source.read(source.entry()).unwrap().0.to_vec()).unwrap();
        assert_eq!(source.ranges("audio"), [0., 8.]);
        assert!(!manifest().contains(r#"<S t="6144""#));
        {
            let mut state = source.0.lock().unwrap();
            let State { tracks, used, .. } = &mut *state;
            let video = tracks.get_mut("video").unwrap();
            let mut next = video.init.clone().unwrap();
            next.dimensions = Some((640, 360));
            next.description
                .codecs
                .push(Codec::Avc1(Default::default()));
            *used += next.bytes.len();
            video.initialize(next, used);
        }
        source.append("video", &fragment(6144)).unwrap();
        let mpd = manifest();
        let (old, new) = mpd.split_once(r#"<Period id="4""#).unwrap();
        assert!(!old.contains(r#"<S t="6144""#));
        assert_eq!(new.matches(r#"<S t="6144""#).count(), 2);
        assert!(!new.contains(r#"<S t="9216""#));
        source.end().unwrap();
        assert!(manifest().contains(r#"<S t="9216""#));
    }

    #[test]
    fn eviction_preserves_the_active_dash_period_across_refreshes() {
        let source = Presentation::default();
        let mut video = track();
        let init = video.init.as_mut().unwrap();
        init.media_time = 0;
        init.scale = 1536;
        init.dimensions = Some((320, 180));
        let mut next = init.clone();
        next.dimensions = Some((640, 360));
        next.description
            .codecs
            .push(Codec::Avc1(Default::default()));
        {
            let mut state = source.0.lock().unwrap();
            state.used = init.bytes.len();
            state.tracks.insert("video".into(), video);
        }
        source.append("video", &fragment(0)).unwrap();
        {
            let mut state = source.0.lock().unwrap();
            let State { tracks, used, .. } = &mut *state;
            *used += next.bytes.len();
            tracks.get_mut("video").unwrap().initialize(next, used);
        }
        for i in 1..6 {
            source.append("video", &fragment(i * 3072)).unwrap();
        }
        let manifest =
            || String::from_utf8(source.read(source.entry()).unwrap().0.to_vec()).unwrap();
        let active = r#"<Period id="2" start="PT2S""#;
        assert!(manifest().contains(active));
        let incoming = LIMIT - source.retained_bytes() + fragment(0).len();
        assert_eq!(source.make_room(incoming, 8.), Some(true));
        assert_eq!(source.ranges("video"), [6., 12.]);
        assert!(manifest().contains(active));
        assert!(!manifest().contains(r#"<Period id="0""#));
        source.append("video", &fragment(0)).unwrap();
        assert!(manifest().contains(r#"<Period id="0""#));
    }

    #[test]
    fn adaptive_retention_accounts_for_bitrate_memory_and_playhead() {
        const MIB: usize = 1024 * 1024;
        let source = Presentation::default();
        let mut video = track();
        let init = video.init.as_mut().unwrap();
        init.media_time = 0;
        init.scale = 1536;
        source
            .0
            .lock()
            .unwrap()
            .tracks
            .insert("video".into(), video);
        for n in 0..10 {
            source.append("video", &fragment(n * 3072)).unwrap();
        }
        {
            let mut state = source.0.lock().unwrap();
            assert_eq!(state.retention_target(None), MIN_TARGET);
            // Model a switch to 2 MiB per two seconds. Older fragments
            // should not dilute the current estimate.
            let payload = Bytes::from(vec![0; 2 * MIB]);
            for (_, bytes) in &mut state.tracks.get_mut("video").unwrap().segments[6..] {
                *bytes = payload.clone();
            }
            state.used = state.tracks["video"]
                .segments
                .iter()
                .map(|(_, b)| b.len())
                .sum();
            assert_eq!(state.retention_target(None), 30 * MIB);
            assert_eq!(state.retention_target(Some(240 * MIB as u64)), 20 * MIB);
        }
        // Other pending appends count against the same budget. Low RAM
        // alone cannot evict future media or reject an append.
        let pending = 14 * MIB;
        let low = Some(240 * MIB as u64);
        assert_eq!(source.make_room_with_memory(pending, 0., low), Some(false));
        assert_eq!(source.make_room(pending, 16.), Some(false));
        assert_eq!(source.make_room_with_memory(pending, 16., low), Some(true));
        assert_eq!(source.ranges("video"), [14., 20.]);
        assert_eq!(source.make_room_with_memory(LIMIT, 16., low), None);
        assert_eq!(source.ranges("video"), [14., 20.]);
    }

    #[test]
    fn quota_can_release_old_media_while_retaining_the_previous_fragment() {
        let source = Presentation::default();
        let mut t = track();
        let init = t.init.as_mut().unwrap();
        init.media_time = 0;
        init.scale = 1536;
        source.0.lock().unwrap().tracks.insert("video".into(), t);
        for n in 0..4 {
            source.append("video", &fragment(n * 3072)).unwrap();
        }
        let incoming = LIMIT - 2 * fragment(0).len();
        assert_eq!(source.make_room(incoming, 5.9), None);
        assert_eq!(source.ranges("video"), [0., 8.]);
        assert_eq!(source.make_room(incoming, 6.1), Some(true));
        assert_eq!(source.ranges("video"), [4., 8.]);
        assert!(source.read("video-6144.m4s").is_some());
    }

    #[test]
    fn longer_audio_segments_do_not_pin_three_audio_targets_of_video() {
        let source = Presentation::default();
        for (kind, scale, count) in [("audio", 512, 4), ("video", 1536, 12)] {
            let mut t = track();
            let init = t.init.as_mut().unwrap();
            init.media_time = 0;
            init.scale = scale;
            source.0.lock().unwrap().tracks.insert(kind.into(), t);
            for n in 0..count {
                source.append(kind, &fragment(n * 3072)).unwrap();
            }
        }
        // At 18s, a shared 6s playback margin allows removing 12s of video.
        // Retaining 18s of both tracks would leave the next append blocked
        // even at the end of the buffered range.
        let incoming = LIMIT - 9 * fragment(0).len();
        assert_eq!(source.make_room(incoming, 13.), None);
        assert_eq!(source.make_room(incoming, 18.), Some(true));
        assert_eq!(source.ranges("audio"), [6., 24.]);
        assert_eq!(source.ranges("video"), [12., 24.]);
        assert_eq!(source.buffered().unwrap()[0].start, 12.);
    }

    #[test]
    fn eviction_keeps_nearly_aligned_renditions_together() {
        let source = Presentation::default();
        for (kind, scale) in [("audio", 1535), ("video", 1536)] {
            let mut t = track();
            let init = t.init.as_mut().unwrap();
            init.media_time = 0;
            init.scale = scale;
            source.0.lock().unwrap().tracks.insert(kind.into(), t);
            for n in 0..10 {
                source.append(kind, &fragment(n * 3072)).unwrap();
            }
        }
        assert!(source
            .make_room(LIMIT - 14 * fragment(0).len(), 10.5)
            .unwrap());
        let starts = [source.ranges("audio")[0], source.ranges("video")[0]];
        assert_eq!(starts[1], 6.0);
        assert!((starts[0] - starts[1]).abs() < 0.01);
        let range = source.buffered().unwrap()[0];
        assert_eq!((range.start, range.end), (starts[0], 20.0));
    }

    #[test]
    fn repeated_fragment_batches_reach_quota_before_a_partial_append() {
        let source = Presentation::default();
        let mut audio = track();
        audio.init.as_mut().unwrap().media_time = 0;
        source
            .0
            .lock()
            .unwrap()
            .tracks
            .insert("audio".into(), audio);
        assert!(source.set_sequence("audio", true));
        let batch: Vec<_> = (0..63).flat_map(|i| fragment(i * 3072)).collect();
        for _ in 0..MAX_SEGMENTS / 63 {
            assert_eq!(source.make_room(batch.len(), 0.), Some(false));
            source.append("audio", &batch).unwrap();
        }
        let bytes = source.retained_bytes();
        let ranges = source.ranges("audio");
        assert_eq!(source.make_room(batch.len(), 0.), None);
        assert_eq!(source.retained_bytes(), bytes);
        assert_eq!(source.ranges("audio"), ranges);
        assert_eq!(source.make_room(batch.len(), 20.), Some(true));
        source.append("audio", &batch).unwrap();
    }

    #[test]
    fn pressure_preserves_playback_and_segment_identity_across_refreshes() {
        let source = Presentation::default();
        let mut audio = track();
        let init = audio.init.as_mut().unwrap();
        init.media_time = 0;
        init.scale = 1536; // Two seconds per fragment.
        source
            .0
            .lock()
            .unwrap()
            .tracks
            .insert("audio".into(), audio);
        let len = fragment(0).len();
        for n in 0..8 {
            source.append("audio", &fragment(n * 3072)).unwrap();
        }
        let initial = source.buffered().unwrap()[0];
        assert_eq!((initial.start, initial.end), (0., 16.));
        let retained = source.read("audio-12288.m4s").unwrap().0;
        // A paused or insufficiently advanced playhead cannot free enough.
        let incoming = LIMIT - 5 * len;
        assert!(source.make_room(incoming, 0.0).is_none());
        assert!(source.make_room(incoming, 6.0).is_none());
        assert_eq!(source.buffered().unwrap(), [initial]);
        assert!(source.make_room(incoming, 8.0).unwrap());
        assert_eq!(source.ranges("audio"), [6., 16.]);
        assert_eq!(source.0.lock().unwrap().used, 5 * len);
        assert_eq!(source.read("audio-9216.m4s").unwrap().0, fragment(3 * 3072));
        assert!(source.read("audio-6144.m4s").is_none());
        assert_eq!(source.read("audio-12288.m4s").unwrap().0, retained);
        source.append("audio", &fragment(8 * 3072)).unwrap();
        // Keep three target durations available even at the live edge.
        assert!(source.make_room(LIMIT - 3 * len, 18.0).unwrap());
        assert!(source.read("audio-15360.m4s").is_none());
        assert_eq!(
            source.read("audio-18432.m4s").unwrap().0,
            fragment(6 * 3072)
        );
        source.end().unwrap();
        let range = source.buffered().unwrap()[0];
        assert_eq!((range.start, range.end), (12., 18.));
        assert_eq!(
            source.read("audio-24576.m4s").unwrap().0,
            fragment(8 * 3072)
        );
    }

    #[test]
    fn refill_reuses_initialization_and_releases_old_fragments_and_partial_boxes() {
        let source = Presentation::default();
        let mut audio = track();
        audio.init.as_mut().unwrap().media_time = 0;
        source
            .0
            .lock()
            .unwrap()
            .tracks
            .insert("audio".into(), audio);
        source.append("audio", &fragment(30720)).unwrap();
        source.end().unwrap();
        assert!(source.reset());
        assert!(source.buffered().unwrap().is_empty());
        assert!(source.read("audio-30720.m4s").is_none());
        assert!(source.read(source.entry()).is_none());
        let next = fragment(3072);
        source.append("audio", &next[..7]).unwrap();
        assert!(source.reset());
        assert_eq!(source.read("audio.mp4").unwrap().0.as_ref(), b"init");
        source.append("audio", &next).unwrap();
        assert_eq!(source.0.lock().unwrap().used, 4 + next.len());
        assert_eq!(source.read("audio-3072.m4s").unwrap().0, next);
        source.end().unwrap();
    }

    #[test]
    fn malformed_or_aborted_appends_do_not_publish_incomplete_media() {
        let source = Presentation::default();
        source
            .0
            .lock()
            .unwrap()
            .tracks
            .insert("audio".into(), track());
        assert!(source.append("audio", b"\0\0\0\x04moof").is_none());
        let mut bad = fragment(0);
        bad.truncate(bad.len() - 6);
        source.append("audio", &bad).unwrap();
        source.abort("audio");
        assert!(source.read("audio-0.m4s").is_none());
        source.append("audio", &fragment(0)).unwrap();
        source.append("audio", &fragment(0)).unwrap();
        assert_eq!(source.retained_bytes(), fragment(0).len());
        assert!(source.read("audio-2048.m4s").is_none());
        source.end().unwrap();
    }
}
