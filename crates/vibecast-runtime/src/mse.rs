//! Separate fMP4 SourceBuffers, exposed to players as a growing HLS presentation.
use bytes::{Bytes, BytesMut};
use m3u8_rs::{
    AlternativeMedia, AlternativeMediaType, Map, MasterPlaylist, MediaPlaylist, MediaPlaylistType,
    MediaSegment, VariantStream,
};
use mp4_atom::{Codec, Decode, Header, Moof, Moov, Trex};
use std::collections::BTreeMap;
use std::sync::Mutex;
use vibecast_sdk::MediaResources;

const LIMIT: usize = 64 * 1024 * 1024;
const HLS: &str = "application/vnd.apple.mpegurl";

#[derive(Default)]
pub(super) struct Presentation(Mutex<State>);

#[derive(Default)]
struct State {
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
}

struct Init {
    bytes: Bytes,
    defaults: Trex,
    scale: u32,
    media_time: u64,
    codec: String,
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
                    if size != f.size || self.segments.len() >= 4096 {
                        return None;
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

    fn playlist(&self, kind: &str, ended: bool) -> Option<Bytes> {
        let scale = f64::from(self.init.as_ref()?.scale);
        let duration = |f: &Fragment| (f.end - f.start) as f64 / scale;
        let target = duration(&self.segments.first()?.0).ceil();
        let playlist = MediaPlaylist {
            version: Some(7),
            target_duration: target as u64,
            playlist_type: Some(MediaPlaylistType::Event),
            end_list: ended,
            segments: self
                .segments
                .iter()
                .enumerate()
                .map(|(i, (f, _))| MediaSegment {
                    uri: format!("{kind}-{i}.m4s"),
                    duration: duration(f) as f32,
                    map: (i == 0).then(|| Map {
                        uri: format!("{kind}.mp4"),
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let mut out = Vec::new();
        playlist.write_to(&mut out).ok()?;
        Some(out.into())
    }
}

impl Presentation {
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
        "index.m3u8"
    }
    fn read(&self, name: &str) -> Option<(Bytes, &'static str)> {
        let state = self.0.lock().ok()?;
        if name == self.entry() {
            let mut playlist = MasterPlaylist {
                version: Some(7),
                ..Default::default()
            };
            let av = state.tracks.len() == 2;
            if av {
                playlist.alternatives.push(AlternativeMedia {
                    media_type: AlternativeMediaType::Audio,
                    uri: Some("audio.m3u8".into()),
                    group_id: "audio".into(),
                    name: "Main".into(),
                    default: true,
                    autoselect: true,
                    ..Default::default()
                });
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
            playlist.variants.push(VariantStream {
                bandwidth: rate.ceil() as u64,
                uri: format!("{main}.m3u8"),
                codecs: Some(codecs.join(",")),
                audio: av.then(|| "audio".into()),
                ..Default::default()
            });
            let mut out = Vec::new();
            playlist.write_to(&mut out).ok()?;
            return Some((out.into(), HLS));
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
                track.segments.get(idx.parse::<usize>().ok()?)?.1.clone(),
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
