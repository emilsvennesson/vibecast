//! Split a multiplexed MP4 SourceBuffer into the same elementary track
//! storage used for separate buffers. All byte offsets refer to the input moof.
use super::{
    cenc, payload::Payload, trim::encode_fragment, Bytes, BytesMut, Fragment, Init, State,
    TimeRange, AUDIO_SLOTS, LIMIT,
};
use mp4_atom::{Codec, Decode, Encode, FourCC, Header, Moof, Moov};

#[derive(Default)]
pub(super) struct Input {
    pub bytes: BytesMut,
    scanned: usize,
    fragment: Option<(Moof, Payload)>,
}

impl State {
    pub(super) fn append_mux(
        &mut self,
        data: super::Cow<'_, [u8]>,
        window: TimeRange,
    ) -> Option<cenc::InitData> {
        if self.mux.is_none() && !self.tracks.is_empty() {
            return None;
        }
        let mut pending = self.mux.take().unwrap_or_default();
        self.used -= pending.bytes.len();
        super::enqueue(&mut pending.bytes, data);
        let result = self.split_boxes(&mut pending, window);
        if result.is_none() {
            pending = Input::default();
        }
        self.used += pending.bytes.len();
        self.mux = Some(pending);
        result
    }

    fn split_boxes(&mut self, parser: &mut Input, window: TimeRange) -> Option<cenc::InitData> {
        let mut events = cenc::InitData::default();
        let pending = &mut parser.bytes;
        loop {
            let pos = parser.scanned;
            let input = &pending[pos..];
            if input.len() < 8 || (input[..4] == 1u32.to_be_bytes() && input.len() < 16) {
                return Some(events);
            }
            let mut cursor = input;
            let h = Header::decode(&mut cursor).ok()?;
            let size = h.size?;
            if size > LIMIT {
                return None;
            }
            if cursor.len() < size {
                return Some(events);
            }
            let header = input.len() - cursor.len();
            let end = pos + header + size;
            match &<[u8; 4]>::from(h.kind) {
                b"ftyp" if pos == 0 => (),
                b"moov" if pending.get(4..8) == Some(b"ftyp") => {
                    events.encounter(&cursor[..size])?;
                    let mut moov = Moov::decode(&mut &pending[pos..end]).ok()?;
                    // Keep the first init's order even if a later moov reorders tracks.
                    if !(1..=AUDIO_SLOTS.len() + 1).contains(&moov.trak.len()) {
                        return None;
                    }
                    let mut tracks = std::collections::BTreeMap::new();
                    let count = moov.trak.len();
                    let mut remaining = LIMIT.checked_sub(self.used + pending.len() - end)?;
                    for (index, trak) in std::mem::take(&mut moov.trak).into_iter().enumerate() {
                        let codecs = trak.mdia.minf.stbl.stsd.codecs.as_slice();
                        let kind = match codecs {
                            [Codec::Unknown(tag, _)]
                                if *tag == FourCC::new(b"enca") || *tag == FourCC::new(b"iamf") =>
                            {
                                "audio"
                            }
                            [Codec::Unknown(tag, _)] if *tag == FourCC::new(b"encv") => "video",
                            [entry] if entry.audio().is_some() => "audio",
                            [entry] if entry.visual().is_some() => "video",
                            _ => return None,
                        };
                        let opaque = matches!(codecs, [Codec::Unknown(..)]);
                        let mut single = moov.clone();
                        let track_id = trak.tkhd.track_id;
                        single.trak.push(trak);
                        single
                            .mvex
                            .as_mut()?
                            .trex
                            .retain(|t| t.track_id == track_id);
                        if pos > remaining {
                            return None;
                        }
                        let mut bytes = pending[..pos].to_vec();
                        if opaque {
                            cenc::write_movie(
                                &mut bytes,
                                &pending[pos..end],
                                index,
                                single.mvex.as_ref()?,
                            )?;
                        } else {
                            single.encode(&mut bytes).ok()?;
                        }
                        remaining = remaining.checked_sub(bytes.len())?;
                        let mut init = Init::parse_mp4(kind, single, &bytes)?;
                        init.check_limits(self.mp4_limits.as_ref())?;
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
                            None if kind == "audio" => AUDIO_SLOTS
                                .into_iter()
                                .find(|key| !tracks.contains_key(*key))?,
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
                    if tracks.len() != count {
                        return None;
                    }
                    self.install_mux(tracks, pending.len() - end)?;
                    let _ = super::take_prefix(pending, end);
                    parser.scanned = 0;
                    continue;
                }
                b"moof"
                    if parser.fragment.is_none()
                        && pending.get(4..8) != Some(b"ftyp")
                        && !self.timelines.get("mux").is_some_and(|t| t.pending_init) =>
                {
                    events.encounter(&cursor[..size])?;
                    let mut moof = Moof::decode(&mut &pending[pos..end]).ok()?;
                    if !(1..=self.tracks.len()).contains(&moof.traf.len()) {
                        return None;
                    }
                    let lookup = |id| {
                        self.tracks
                            .values()
                            .filter_map(|t| t.init.as_ref())
                            .find(|i| i.defaults.track_id == id)
                    };
                    let payload = Payload::new(pos, &moof, |id| {
                        Some(lookup(id)?.defaults.default_sample_size)
                    })?;
                    if moof
                        .traf
                        .iter()
                        .any(|t| lookup(t.tfhd.track_id).is_some_and(|i| i.protection.is_some()))
                    {
                        cenc::editable(&pending[pos + header..end])?;
                        for (index, traf) in moof.traf.iter_mut().enumerate() {
                            let init = lookup(traf.tfhd.track_id)?;
                            if let Some(protection) = &init.protection {
                                protection.validate(
                                    traf,
                                    &pending[pos..end],
                                    index,
                                    init.defaults.default_sample_size,
                                )?;
                                protection.prepare_edit(traf, &pending[pos..end], index)?;
                            }
                        }
                    }
                    parser.fragment = Some((moof, payload));
                }
                b"mdat" => {
                    let (_, payload) = parser.fragment.as_mut()?;
                    if !payload.accept(pos + header..end)? {
                        parser.scanned = end;
                        continue;
                    }
                    let (moof, payload) = parser.fragment.take()?;
                    self.split_fragment(
                        moof,
                        payload,
                        &pending[..end],
                        pending.len() - end,
                        window,
                    )?;
                    let _ = super::take_prefix(pending, end);
                    parser.scanned = 0;
                    continue;
                }
                kind if super::standalone_box(kind) && parser.fragment.is_none() => {
                    if pos == 0 {
                        let _ = super::take_prefix(pending, end);
                        continue;
                    }
                }
                b"styp" | b"sidx" | b"emsg" | b"prft" | b"free" => (),
                _ => return None,
            }
            parser.scanned = end;
        }
    }

    fn split_fragment(
        &mut self,
        moof: Moof,
        payload: Payload,
        body: &[u8],
        pending: usize,
        window: TimeRange,
    ) -> Option<()> {
        let mut inputs = Vec::new();
        for (index, traf) in moof.traf.into_iter().enumerate() {
            let h = &traf.tfhd;
            let (kind, init) = self.tracks.iter().find_map(|(kind, t)| {
                let init = t.init.as_ref()?;
                (init.defaults.track_id == h.track_id).then_some((kind.clone(), init))
            })?;
            if inputs.iter().any(|(k, _, _)| k == &kind)
                || (!traf.saio.is_empty() && init.protection.is_none())
            {
                return None;
            }
            let data = payload.collect(index, body);
            let mut single = Moof {
                mfhd: moof.mfhd.clone(),
                traf: vec![traf],
            };
            init.repair_tail(&mut single);
            let f = init.fragment(&single, |_| {})?;
            let bytes = encode_fragment(single, &data)?;
            inputs.push((kind, f, bytes));
        }
        self.commit_mux(inputs, pending, window)
    }

    pub(super) fn install_mux(
        &mut self,
        tracks: std::collections::BTreeMap<String, Init>,
        pending: usize,
    ) -> Option<()> {
        if (!tracks.contains_key("video") && tracks.len() < 2)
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
            let alternate = kind != "video" && kind != "audio";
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
