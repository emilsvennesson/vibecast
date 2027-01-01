//! Separate fMP4 SourceBuffers, exposed to players as a growing HLS or DASH presentation.
mod dash;
use bytes::{Bytes, BytesMut};
use hls_m3u8::{
    tags::{ExtXMap, ExtXMedia, VariantStream},
    types::{MediaType, StreamData},
    MasterPlaylist, MediaPlaylist, MediaSegment,
};
use mp4_atom::{Codec, Decode, Header, Moof, Moov, Trex};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;
use vibecast_sdk::MediaResources;

const LIMIT: usize = 64 * 1024 * 1024;
const MAX_SEGMENTS: usize = 4096;
const HLS: &str = "application/vnd.apple.mpegurl";

#[derive(Default)]
pub(super) struct Presentation(Mutex<State>, bool);

#[derive(Default)]
struct State {
    availability_start: Option<time::OffsetDateTime>,
    tracks: BTreeMap<String, Track>,
    used: usize,
    ended: bool,
}

#[derive(Default)]
struct Track {
    pending: BytesMut,
    scanned: usize,
    init: Option<Init>,
    fragment: Option<Fragment>,
    segments: Vec<(Fragment, Bytes)>,
    sequence: u64,
    target: u64,
}

struct Init {
    bytes: Bytes,
    defaults: Trex,
    scale: u32,
    media_time: u64,
    codec: String,
    dimensions: Option<(u16, u16)>,
}

struct Fragment {
    start: u64,
    end: u64,
    size: usize,
}

impl Init {
    fn parse(kind: &str, moov: Moov) -> Option<Self> {
        let [track] = moov.trak.as_slice() else {
            return None;
        };
        let defaults = moov
            .mvex?
            .trex
            .into_iter()
            .find(|t| t.track_id == track.tkhd.track_id)?;
        let scale = track.mdia.mdhd.timescale;
        if scale == 0 {
            return None;
        }
        let mut dimensions = None;
        let codec = match (kind, track.mdia.minf.stbl.stsd.codecs.as_slice()) {
            ("audio", [Codec::Mp4a(a)]) => {
                let config = &a.esds.es_desc.dec_config;
                if config.object_type_indication != 0x40
                    || config.dec_specific.as_ref()?.profile != 2
                {
                    return None;
                }
                "mp4a.40.2".into()
            }
            ("video", [Codec::Avc1(v)]) => {
                dimensions = Some((v.visual.width, v.visual.height));
                let c = &v.avcc;
                format!(
                    "avc1.{:02x}{:02x}{:02x}",
                    c.avc_profile_indication, c.profile_compatibility, c.avc_level_indication
                )
            }
            _ => return None,
        };
        // An edit can trim encoder delay from the start (e.g. 1024 AAC samples).
        // Keep the original boxes for decoding, but publish presentation times.
        let media_time = match track
            .edts
            .as_ref()
            .and_then(|e| e.elst.as_ref())
            .map(|e| e.entries.as_slice())
        {
            None | Some([]) => 0,
            Some([edit]) => edit.media_time?,
            _ => return None,
        };
        Some(Self {
            media_time,
            bytes: Bytes::new(),
            defaults,
            scale,
            codec,
            dimensions,
        })
    }

    fn fragment(&self, moof: Moof) -> Option<Fragment> {
        let [traf] = moof.traf.as_slice() else {
            return None;
        };
        let h = &traf.tfhd;
        if h.track_id != self.defaults.track_id
            || h.base_data_offset.is_some()
            || traf.senc.is_some()
        {
            return None;
        }
        let mut dts = traf.tfdt.as_ref()?.base_media_decode_time;
        let mut start = u64::MAX;
        let mut end = 0u64;
        let mut size = 0usize;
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
                let pts = dts.checked_add_signed(sample.cts.unwrap_or(0))?;
                start = start.min(pts.saturating_sub(self.media_time));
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
        (end > start).then_some(Fragment { start, end, size })
    }
}

impl Track {
    // An append can stop inside any box or carry several complete fragments.
    // Publish only after the mdat for a parsed moof has arrived.
    fn append(&mut self, kind: &str, data: &[u8]) -> Option<()> {
        self.pending.extend_from_slice(data);
        loop {
            let input = &self.pending[self.scanned..];
            if input.len() < 8 || (input[..4] == 1u32.to_be_bytes() && input.len() < 16) {
                return Some(());
            }
            let mut cursor = input;
            let header = Header::decode(&mut cursor).ok()?;
            let size = header.size?;
            if size > LIMIT {
                return None;
            }
            if size > cursor.len() {
                return Some(());
            }
            let len = input.len() - cursor.len() + size;
            self.scanned += len;
            let mut atom = &input[..len];
            match &<[u8; 4]>::from(header.kind) {
                b"ftyp" if self.init.is_none() && self.scanned == len => (),
                b"moov" if self.init.is_none() && self.pending.get(4..8) == Some(b"ftyp") => {
                    let moov = Moov::decode(&mut atom).ok()?;
                    let mut init = Init::parse(kind, moov)?;
                    init.bytes = self.pending.split_to(self.scanned).freeze();
                    self.init = Some(init);
                    self.scanned = 0;
                }
                b"styp" | b"sidx" | b"emsg" | b"prft" | b"free" => (),
                b"moof" if self.fragment.is_none() => {
                    let f = self
                        .init
                        .as_ref()?
                        .fragment(Moof::decode(&mut atom).ok()?)?;
                    if self
                        .segments
                        .last()
                        .is_some_and(|(prev, _)| prev.end != f.start)
                    {
                        return None;
                    }
                    self.fragment = Some(f);
                }
                b"mdat" => {
                    let f = self.fragment.take()?;
                    if size != f.size || self.segments.len() >= MAX_SEGMENTS {
                        return None;
                    }
                    if self.target == 0 {
                        self.target =
                            (f.end - f.start).div_ceil(u64::from(self.init.as_ref()?.scale));
                    }
                    self.segments
                        .push((f, self.pending.split_to(self.scanned).freeze()));
                    self.scanned = 0;
                }
                _ => return None,
            }
        }
    }

    fn abort(&mut self) -> usize {
        self.scanned = 0;
        self.fragment = None;
        std::mem::take(&mut self.pending).len()
    }

    fn range(&self) -> Option<[f64; 2]> {
        let scale = f64::from(self.init.as_ref()?.scale);
        Some([
            self.segments.first()?.0.start as f64 / scale,
            self.segments.last()?.0.end as f64 / scale,
        ])
    }

    // Retain a full target duration behind playback and at least three
    // target durations in the playlist, including during a paused seek.
    fn removable(&self, position: f64, target: f64) -> usize {
        let Some([_, end]) = self.range() else {
            return 0;
        };
        let before = (position - target).min(end - 3.0 * target);
        let scale = f64::from(self.init.as_ref().unwrap().scale);
        self.segments
            .partition_point(|(f, _)| f.end as f64 / scale <= before)
    }

    fn playlist(&self, kind: &str, ended: bool) -> Option<Bytes> {
        let scale = f64::from(self.init.as_ref()?.scale);
        let duration = |f: &Fragment| (f.end - f.start) as f64 / scale;
        self.segments.first()?;
        let mut segments = Vec::with_capacity(self.segments.len());
        for (i, (f, _)) in self.segments.iter().enumerate() {
            let mut segment = MediaSegment::builder();
            if i == 0 {
                segment.map(ExtXMap::new(format!("{kind}.mp4")));
            }
            segments.push(
                segment
                    .uri(format!("{kind}-{}.m4s", self.sequence + i as u64))
                    .duration(Duration::try_from_secs_f64(duration(f)).ok()?)
                    .build()
                    .ok()?,
            );
        }
        let playlist = MediaPlaylist::builder()
            .target_duration(Duration::from_secs(self.target))
            .media_sequence(usize::try_from(self.sequence).ok()?)
            .has_end_list(ended)
            .segments(segments)
            .build()
            .ok()?;
        Some(playlist.to_string().into())
    }
}

impl Presentation {
    pub fn new(dash: bool) -> Self {
        Self(Default::default(), dash)
    }

    /// Check all queued appends before copying data from the JS heap. Both
    /// tracks advance together and a failed reservation keeps the old window.
    pub fn make_room(&self, incoming: usize, position: f64) -> Option<Vec<f64>> {
        let mut state = self.0.lock().ok()?;
        if state.ended || incoming > LIMIT || !position.is_finite() {
            return None;
        }
        if incoming <= LIMIT - state.used
            && state
                .tracks
                .values()
                .all(|t| t.segments.len() < MAX_SEGMENTS)
        {
            return Some(Vec::new());
        }
        // AAC frame rounding can make its target one second longer than
        // video's. Use the same playback margin for both renditions.
        let target = state.tracks.values().map(|t| t.target).max()? as f64;
        let mut reclaimed = 0;
        for track in state.tracks.values() {
            let count = track.removable(position, target);
            if track.segments.len() - count >= MAX_SEGMENTS {
                return None;
            }
            reclaimed += track.segments[..count]
                .iter()
                .map(|(_, b)| b.len())
                .sum::<usize>();
        }
        if incoming > LIMIT - state.used + reclaimed {
            return None;
        }
        for track in state.tracks.values_mut() {
            let count = track.removable(position, target);
            track.segments.drain(..count);
            track.sequence += count as u64;
        }
        state.used -= reclaimed;
        Some(
            ["audio", "video"]
                .iter()
                .map(|kind| {
                    state
                        .tracks
                        .get(*kind)
                        .and_then(Track::range)
                        .map_or(0.0, |r| r[0])
                })
                .collect(),
        )
    }

    pub fn append(&self, kind: &str, data: &[u8]) -> Option<Vec<f64>> {
        let mut state = self.0.lock().ok()?;
        if state.ended || !matches!(kind, "audio" | "video") || data.len() > LIMIT - state.used {
            return None;
        }
        state.used += data.len();
        let track = state.tracks.entry(kind.into()).or_default();
        if track.append(kind, data).is_none() {
            state.used -= track.abort();
            return None;
        }
        Some(track.range().map(Vec::from).unwrap_or_default())
    }

    pub fn abort(&self, kind: &str) {
        if let Ok(mut state) = self.0.lock() {
            if let Some(track) = state.tracks.get_mut(kind) {
                state.used -= track.abort();
            }
        }
    }

    pub fn end(&self) -> bool {
        let Ok(mut state) = self.0.lock() else {
            return false;
        };
        if state.tracks.is_empty()
            || state
                .tracks
                .values()
                .any(|t| !t.pending.is_empty() || t.segments.is_empty())
        {
            return false;
        }
        state.ended = true;
        true
    }
}

impl MediaResources for Presentation {
    fn entry(&self) -> &'static str {
        if self.1 {
            "index.mpd"
        } else {
            "index.m3u8"
        }
    }
    fn seekable_range(&self) -> Option<vibecast_sdk::LiveSeekableRange> {
        let state = self.0.lock().ok()?;
        let mut start = 0.0_f64;
        let mut end = f64::INFINITY;
        for track in state.tracks.values() {
            let [first, last] = track.range()?;
            start = start.max(first);
            end = end.min(last);
        }
        (end.is_finite() && start < end).then_some(vibecast_sdk::LiveSeekableRange {
            start,
            end,
            is_moving_window: true,
            is_live_done: state.ended,
        })
    }

    fn read(&self, name: &str) -> Option<(Bytes, &'static str)> {
        if name == "index.mpd" && self.1 {
            let mut state = self.0.lock().ok()?;
            return Some((dash::manifest(&mut state)?, "application/dash+xml"));
        }
        let state = self.0.lock().ok()?;
        if name == self.entry() {
            let mut playlist = MasterPlaylist::builder();
            let av = state.tracks.len() == 2;
            if av {
                playlist.media(vec![ExtXMedia::builder()
                    .media_type(MediaType::Audio)
                    .uri("audio.m3u8")
                    .group_id("audio")
                    .name("Main")
                    .is_default(true)
                    .is_autoselect(true)
                    .build()
                    .ok()?]);
            }
            let mut codecs = Vec::new();
            let mut rate = 0.0;
            for t in state.tracks.values() {
                let init = t.init.as_ref()?;
                codecs.push(init.codec.as_str());
                let (f, bytes) = t.segments.first()?;
                rate += 8.0 * bytes.len() as f64 * f64::from(init.scale) / (f.end - f.start) as f64;
            }
            let main = state.tracks.keys().next_back()?;
            playlist.variant_streams(vec![VariantStream::ExtXStreamInf {
                uri: format!("{main}.m3u8").into(),
                audio: av.then(|| "audio".into()),
                subtitles: None,
                frame_rate: None,
                closed_captions: None,
                stream_data: StreamData::builder()
                    .bandwidth(rate.ceil() as u64)
                    .codecs(codecs)
                    .build()
                    .ok()?,
            }]);
            return Some((playlist.build().ok()?.to_string().into(), HLS));
        }
        let (stem, ext) = name.split_once('.')?;
        let (kind, idx) = stem.split_once('-').unwrap_or((stem, ""));
        let track = state.tracks.get(kind)?;
        let mime = if kind == "audio" {
            "audio/mp4"
        } else {
            "video/mp4"
        };
        match ext {
            "m3u8" if stem == kind => Some((track.playlist(kind, state.ended)?, HLS)),
            "mp4" if stem == kind => Some((track.init.as_ref()?.bytes.clone(), mime)),
            "m4s" => Some((
                track
                    .segments
                    .get(
                        usize::try_from(idx.parse::<u64>().ok()?.checked_sub(track.sequence)?)
                            .ok()?,
                    )?
                    .1
                    .clone(),
                mime,
            )),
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
                defaults: Trex {
                    track_id: 1,
                    default_sample_size: 2,
                    default_sample_duration: 1024,
                    ..Default::default()
                },
                scale: 48000,
                media_time: 1024,
                bytes: Bytes::from_static(b"init"),
                codec: "mp4a.40.2".into(),
                dimensions: None,
            }),
            ..Default::default()
        }
    }

    fn fragment(start: u64) -> Vec<u8> {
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
                        first_flags: None,
                    },
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut data = Vec::new();
        moof.encode(&mut data).unwrap();
        data.extend_from_slice(b"\0\0\0\x0emdatabcdef");
        data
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
            assert!(source.append("audio", &[*b]).unwrap().is_empty());
            assert!(source.read("audio-0.m4s").is_none());
        }
        assert!(!source.end());
        let next = fragment(3072);
        let tail = [&bytes[bytes.len() - 1..], &next].concat();
        assert_eq!(
            source.append("audio", &tail).unwrap(),
            [0.0, 5120.0 / 48000.0]
        );
        assert_eq!(source.read("audio-0.m4s").unwrap().0, bytes);
        assert_eq!(source.read("audio-1.m4s").unwrap().0, next);
        assert!(source.read("../audio-1.m4s").is_none());
        assert!(source.read("video-0.m4s").is_none());
        assert!(source.end());
        assert!(source.append("audio", &next).is_none());
        assert!(source
            .read("audio.m3u8")
            .unwrap()
            .0
            .ends_with(b"#EXT-X-ENDLIST\n"));
    }

    #[test]
    fn dash_refresh_keeps_the_same_period_origin_through_end_of_stream() {
        use quick_xml::{events::Event, Reader};

        let source = Presentation::new(true);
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
        assert!(source.end());
        assert_eq!(snapshot(), ("static".into(), origin));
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
        let starts = source
            .make_room(LIMIT - 14 * fragment(0).len(), 10.5)
            .unwrap();
        assert_eq!(starts[1], 6.0);
        assert!((starts[0] - starts[1]).abs() < 0.01);
        let range = source.seekable_range().unwrap();
        assert_eq!((range.start, range.end), (starts[0], 20.0));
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
        let playlist = || {
            std::str::from_utf8(&source.read("audio.m3u8").unwrap().0)
                .unwrap()
                .parse::<MediaPlaylist>()
                .unwrap()
        };
        let initial = playlist();
        assert_eq!(initial.media_sequence, 0);
        assert!(initial.playlist_type.is_none());
        let retained = source.read("audio-4.m4s").unwrap().0;
        // A paused or insufficiently advanced playhead cannot free enough.
        let incoming = LIMIT - 5 * len;
        assert!(source.make_room(incoming, 0.0).is_none());
        assert!(source.make_room(incoming, 6.0).is_none());
        assert_eq!(playlist(), initial);
        assert_eq!(source.make_room(incoming, 8.0).unwrap(), [6.0, 0.0]);
        assert_eq!(source.0.lock().unwrap().used, 5 * len);
        let advanced = playlist();
        assert_eq!(advanced.media_sequence, 3);
        assert_eq!(advanced.target_duration, initial.target_duration);
        assert_eq!(advanced.segments[0].map, initial.segments[0].map);
        assert_eq!(advanced.segments[0].uri(), "audio-3.m4s");
        assert!(source.read("audio-2.m4s").is_none());
        assert_eq!(source.read("audio-4.m4s").unwrap().0, retained);
        source.append("audio", &fragment(8 * 3072)).unwrap();
        // Keep three target durations available even at the live edge.
        assert_eq!(
            source.make_room(LIMIT - 3 * len, 18.0).unwrap(),
            [12.0, 0.0]
        );
        let final_list = playlist();
        assert_eq!(final_list.media_sequence, 6);
        assert_eq!(final_list.segments.num_elements(), 3);
        assert!(source.end());
        let range = source.seekable_range().unwrap();
        assert_eq!((range.start, range.end), (12., 18.));
        assert!(range.is_live_done && range.is_moving_window);
        assert_eq!(final_list.segments[2].uri(), "audio-8.m4s");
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
        assert!(source.append("audio", &fragment(0)).is_none());
        assert!(source.read("audio-1.m4s").is_none());
        assert!(source.end());
    }
}
