//! Split a multiplexed MP4 SourceBuffer into the same elementary track
//! storage used for separate buffers. All byte offsets refer to the input moof.
use super::{trim::encode_fragment, Bytes, BytesMut, Fragment, Init, State, TimeRange, LIMIT};
use mp4_atom::{Codec, Decode, Encode, Header, Moof, Moov};

impl State {
    pub(super) fn append_mux(&mut self, data: &[u8], window: TimeRange) -> Option<()> {
        if self.mux.is_none() && !self.tracks.is_empty() {
            return None;
        }
        let mut pending = self.mux.take().unwrap_or_default();
        self.used -= pending.len();
        pending.extend_from_slice(data);
        let result = self.split_boxes(&mut pending, window);
        if result.is_none() {
            pending = BytesMut::new();
        }
        self.used += pending.len();
        self.mux = Some(pending);
        result
    }

    fn split_boxes(&mut self, pending: &mut BytesMut, window: TimeRange) -> Option<()> {
        let mut pos = 0;
        let mut movie = None;
        loop {
            let input = &pending[pos..];
            if input.len() < 8 || (input[..4] == 1u32.to_be_bytes() && input.len() < 16) {
                return Some(());
            }
            let mut cursor = input;
            let h = Header::decode(&mut cursor).ok()?;
            let size = h.size?;
            if size > LIMIT {
                return None;
            }
            if cursor.len() < size {
                return Some(());
            }
            let header = input.len() - cursor.len();
            let end = pos + header + size;
            match &<[u8; 4]>::from(h.kind) {
                b"ftyp" if pos == 0 => (),
                b"moov" if pending.get(4..8) == Some(b"ftyp") => {
                    let moov = Moov::decode(&mut &pending[pos..end]).ok()?;
                    // Two slots allow video with audio or two audio tracks.
                    // Keep the first init's order even if a later moov reorders tracks.
                    if !(1..=2).contains(&moov.trak.len()) {
                        return None;
                    }
                    let mut tracks = std::collections::BTreeMap::new();
                    for trak in &moov.trak {
                        let kind = match trak.mdia.minf.stbl.stsd.codecs.as_slice() {
                            [Codec::Mp4a(_) | Codec::Opus(_) | Codec::Flac(_)] => "audio",
                            [Codec::Avc1(_) | Codec::Vp08(_) | Codec::Vp09(_)] => "video",
                            _ => return None,
                        };
                        let mut single = moov.clone();
                        single.trak = vec![trak.clone()];
                        single
                            .mvex
                            .as_mut()?
                            .trex
                            .retain(|t| t.track_id == trak.tkhd.track_id);
                        let mut bytes = pending[..pos].to_vec();
                        single.encode(&mut bytes).ok()?;
                        let mut init = Init::parse(kind, single)?;
                        init.bytes = bytes.into();
                        let id = init.defaults.track_id;
                        let existing = self.tracks.iter().find(|(_, track)| {
                            track
                                .init
                                .as_ref()
                                .is_some_and(|old| old.defaults.track_id == id)
                        });
                        let key = match existing {
                            Some((key, _)) => key.as_str(),
                            None if kind == "audio" && tracks.contains_key(kind) => "audio2",
                            None => kind,
                        };
                        if tracks
                            .values()
                            .any(|other: &Init| other.defaults.track_id == id)
                        {
                            return None;
                        }
                        tracks.insert(key.to_owned(), init);
                    }
                    if tracks.len() != moov.trak.len() {
                        return None;
                    }
                    self.install_mux(tracks, pending.len() - end)?;
                    let _ = pending.split_to(end);
                    pos = 0;
                    continue;
                }
                b"moof"
                    if movie.is_none()
                        && pending.get(4..8) != Some(b"ftyp")
                        && !self.timelines.get("mux").is_some_and(|t| t.pending_init) =>
                {
                    movie = Some(pos)
                }
                b"mdat" => {
                    let start = movie.take()?;
                    let moof = Moof::decode(&mut &pending[start..pos]).ok()?;
                    let payload = pos + header - start;
                    self.split_fragment(
                        moof,
                        payload,
                        &cursor[..size],
                        pending.len() - end,
                        window,
                    )?;
                    let _ = pending.split_to(end);
                    pos = 0;
                    continue;
                }
                kind if super::standalone_box(kind) && movie.is_none() => {
                    if pos == 0 {
                        let _ = pending.split_to(end);
                        continue;
                    }
                }
                b"styp" | b"sidx" | b"emsg" | b"prft" | b"free" => (),
                _ => return None,
            }
            pos = end;
        }
    }

    fn split_fragment(
        &mut self,
        moof: Moof,
        payload: usize,
        body: &[u8],
        pending: usize,
        window: TimeRange,
    ) -> Option<()> {
        if !(1..=2).contains(&moof.traf.len()) {
            return None;
        }
        let mut inputs = Vec::new();
        let mut extents = Vec::new();

        for mut traf in moof.traf {
            let h = &traf.tfhd;
            let (kind, init) = self.tracks.iter().find_map(|(kind, t)| {
                let init = t.init.as_ref()?;
                (init.defaults.track_id == h.track_id).then_some((kind.clone(), init))
            })?;
            if inputs.iter().any(|(k, _, _)| k == &kind) || !traf.saio.is_empty() {
                return None;
            }
            let mut data = Vec::new();
            let mut offset = None;
            for run in &mut traf.trun {
                if run.samples.len() > 65536 {
                    return None;
                }
                let begin = match run.data_offset.take() {
                    Some(value) => usize::try_from(value).ok()?.checked_sub(payload)?,
                    None => offset?,
                };
                let len = run.samples.iter().try_fold(0usize, |n, s| {
                    n.checked_add(
                        s.size
                            .or(h.default_sample_size)
                            .unwrap_or(init.defaults.default_sample_size)
                            as usize,
                    )
                })?;
                let end = begin.checked_add(len)?;
                if len == 0 || data.len() + len > body.len() {
                    return None;
                }
                data.extend_from_slice(body.get(begin..end)?);
                extents.push((begin, end));
                offset = Some(end);
            }
            let mut single = Moof {
                mfhd: moof.mfhd.clone(),
                traf: vec![traf],
            };
            init.repair_tail(&mut single);
            let f = init.fragment(&single, |_| {})?;
            let bytes = encode_fragment(single, &data)?;
            inputs.push((kind, f, bytes));
        }
        extents.sort_unstable();
        if extents.windows(2).any(|p| p[0].1 > p[1].0) {
            return None;
        }
        self.commit_mux(inputs, pending, window)
    }

    pub(super) fn install_mux(
        &mut self,
        tracks: std::collections::BTreeMap<String, Init>,
        pending: usize,
    ) -> Option<()> {
        if !(tracks.contains_key("video") || tracks.contains_key("audio2"))
            || (!self.tracks.is_empty() && !self.tracks.keys().eq(tracks.keys()))
        {
            return None;
        }
        let mut total = self.used;
        for (kind, init) in &tracks {
            total += init.bytes.len();
            if self
                .tracks
                .get(kind)
                .and_then(|t| t.init.as_ref())
                .is_some_and(|old| !old.accepts(init))
            {
                return None;
            }
        }
        if total + pending > LIMIT {
            return None;
        }
        for (kind, init) in tracks {
            let alternate = kind == "audio2";
            let track = self.tracks.entry(kind).or_default();
            if track.init.is_none() {
                track.disabled = alternate;
            }
            track.initialize(init, &mut total);
        }
        self.used = total;
        if let Some(t) = self.timelines.get_mut("mux") {
            t.pending_init = false;
        }
        Some(())
    }

    pub(super) fn commit_mux(
        &mut self,
        inputs: Vec<(String, Fragment, Bytes)>,
        pending: usize,
        window: TimeRange,
    ) -> Option<()> {
        let mut total = self.used;
        let mut timeline = self.timelines.get("mux").copied().unwrap_or_default();
        let restart = timeline.begin(inputs.iter().map(|(k, f, _)| (&self.tracks[k], f)))?;
        let mut ready = Vec::new();
        for (kind, f, bytes) in inputs {
            let prepared =
                self.tracks[&kind].prepare(f, bytes, window, timeline.offset, restart)?;
            total = prepared.edit.total(&self.tracks[&kind], total)?;
            if total + pending > LIMIT {
                return None;
            }
            ready.push((kind, prepared));
        }
        if restart {
            for track in self.tracks.values_mut() {
                track.last_decode = None;
                track.decode_bias = 0;
                track.need_sync = true;
            }
        }
        for (kind, prepared) in ready {
            self.tracks
                .get_mut(&kind)?
                .commit(prepared, &mut timeline, restart, &mut total);
        }
        self.timelines.insert("mux".into(), timeline);
        self.used = total;
        Some(())
    }
}
