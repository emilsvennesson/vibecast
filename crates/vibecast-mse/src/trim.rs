//! Append windows and coded frame removal for fragmented MP4. Only re-encode the boxes at
//! the cut boundaries. Compressed samples remain byte-for-byte unchanged.
use super::{cenc, Bytes, Fragment, Init, TimeRange, Track, LIMIT, MAX_SEGMENTS};
use mp4_atom::{Codec, Decode, Encode, FourCC, Header, Moof, Tfdt, Tfhd, Traf, Trun, TrunSamples};

#[derive(Clone, Copy)]
pub(super) struct Sample {
    pub index: usize,
    pub dts: u64,
    pub offset: usize,
    pub timestamp: u64,
    pub duration: u32,
    pub sync: bool,
}

// Stage only the affected fragments. All tracks of a multiplexed
// append must validate before any track's published bytes change.
#[derive(Default)]
pub(super) struct Edit {
    pub range: std::ops::Range<usize>,
    pub kept: Vec<(Fragment, Bytes)>,
}

impl Edit {
    pub fn total(&self, track: &Track, used: usize) -> Option<usize> {
        let count = track.segments.len() - self.range.len() + self.kept.len();
        let size = |items: &[(Fragment, Bytes)]| items.iter().map(|(_, b)| b.len()).sum::<usize>();
        let total = used - size(&track.segments[self.range.clone()]) + size(&self.kept);
        (count <= MAX_SEGMENTS && total <= LIMIT).then_some(total)
    }
}

pub(super) struct Prepared {
    pub edit: Edit,
    pub inserted: Option<usize>,
    pub need_sync: bool,
    pub bias: i64,
}

impl Track {
    pub(super) fn prepare(
        &self,
        f: Fragment,
        bytes: Bytes,
        window: TimeRange,
        offset: f64,
        restart: bool,
    ) -> Option<Prepared> {
        let init = self.init.as_ref()?;
        let scale = f64::from(init.scale);
        let shift = (offset * scale).round() as i64;
        let mut need_sync = restart || self.need_sync || self.segments.is_empty();
        let mut bias = if restart { 0 } else { self.decode_bias };
        let dropped = Prepared {
            bias,
            edit: Edit::default(),
            inserted: None,
            need_sync: true,
        };
        if f.end as f64 / scale + offset <= window.start
            || f.start as f64 / scale + offset >= window.end
        {
            return Some(dropped);
        }
        let (f, bytes) = if shift == 0
            && bias == 0
            && f.start as f64 / scale + offset >= window.start
            && f.end as f64 / scale + offset < window.end
            && (!need_sync || f.starts_with_sync)
        {
            need_sync = false;
            (f, bytes)
        } else {
            let (mut moof, payload) = parse_with_protection(&bytes, init.protection.as_ref())?;
            let mut first = None;
            let mut stop = None;
            // MSE compares the sum of the two times in seconds. Rounding
            // the window to a track tick first changes boundary decisions.
            init.fragment(&moof, |sample| {
                let pts = sample.timestamp as f64 / scale + offset;
                if pts < window.start || pts + f64::from(sample.duration) / scale > window.end {
                    need_sync = true;
                    if first.is_some() && stop.is_none() {
                        stop = Some(sample);
                    }
                } else if stop.is_none() && (!need_sync || sample.sync) {
                    first.get_or_insert(sample);
                    need_sync = false;
                }
            })?;
            let Some(first) = first else {
                return Some(dropped);
            };
            // tfdt is unsigned. When reordered video starts decoding before
            // zero, move the decode clock forward for the entire group and
            // subtract the same ticks from each signed composition offset.
            let decode = i128::from(first.dts) + i128::from(shift);
            if decode < 0 {
                bias = bias.max(i64::try_from(-decode).ok()?);
            }
            if bias != 0 {
                for run in &mut moof.traf[0].trun {
                    let mut entries = Vec::with_capacity(run.samples.len());
                    for mut entry in run.samples.iter() {
                        entry.cts = Some(entry.cts.unwrap_or(0).checked_sub(bias)?);
                        entries.push(entry);
                    }
                    run.samples = TrunSamples::Explicit(entries);
                }
            }
            let dts = u64::try_from(decode + i128::from(bias)).ok()?;
            let origin = if first.dts == 0 && init.decoder_pre_skip() {
                dts
            } else {
                0
            };
            if first.index == 0 && stop.is_none() {
                if shift == 0 && bias == 0 {
                    (f, bytes)
                } else {
                    let tfdt = moof.traf[0].tfdt.as_mut()?;
                    tfdt.base_media_decode_time = dts;
                    let shifted = init.fragment_from(&moof, origin, |_| {})?;
                    (shifted, encode_fragment(moof, payload)?)
                }
            } else {
                let end = stop.map_or(payload.len(), |s| s.offset);
                let count = stop.map_or(usize::MAX, |s| s.index - first.index);
                let shifted = Sample { dts, ..first };
                piece(
                    init,
                    &moof,
                    &payload[first.offset..end],
                    Some(shifted),
                    count,
                    origin,
                )?
            }
        };
        let mut edit = self.cut(f.start_seconds(), f.end_seconds(), Some(&f))?;
        let index = edit
            .kept
            .partition_point(|(s, _)| s.start_seconds() < f.start_seconds());
        // A splice inside an existing sample can require a decoder. Never
        // publish overlapping DASH timeline entries for an unsupported cut.
        let before = self.segments[..edit.range.start]
            .iter()
            .chain(&edit.kept[..index])
            .next_back();
        let after = edit.kept[index..]
            .iter()
            .chain(&self.segments[edit.range.end..])
            .next();
        if before.is_some_and(|(s, _)| s.end_seconds() > f.start_seconds())
            || after.is_some_and(|(s, _)| s.start_seconds() < f.end_seconds())
        {
            return None;
        }
        edit.kept.insert(index, (f, bytes));
        Some(Prepared {
            edit,
            inserted: Some(index),
            need_sync,
            bias,
        })
    }

    // Find samples starting within a period without copying the
    // payload during MPD refresh. Only encode the cut when it is requested.
    pub(super) fn audio_slice(&self, index: usize, start: u64, end: u64) -> Option<AudioSlice<'_>> {
        let (f, bytes) = self.segments.get(index)?;
        if start >= end {
            return None;
        }
        let init = self.config(f.init_id)?;
        let (moof, payload) = parse_with_protection(bytes, init.protection.as_ref())?;
        let mut first = None;
        let mut stop = None;
        init.fragment_from(&moof, f.start, |sample| {
            if sample.timestamp >= end {
                stop.get_or_insert(sample);
            } else if sample.timestamp >= start {
                first.get_or_insert(sample);
            }
        })?;
        let first = first?;
        let limit = stop.map_or(payload.len(), |s| s.offset);
        let count = stop.map_or(Some(usize::MAX), |s| s.index.checked_sub(first.index))?;
        let end = stop.map_or(f.end, |s| s.timestamp);
        if end <= first.timestamp {
            return None;
        }
        Some(AudioSlice {
            init,
            moof,
            payload: payload.get(first.offset..limit)?,
            first,
            count,
            end,
        })
    }

    pub(super) fn remove(&mut self, start: f64, end: f64, used: &mut usize) -> Option<()> {
        let edit = self.cut(start, end, None)?;
        *used = edit.total(self, *used)?;
        if edit.range.start == 0 {
            self.sequence += edit.range.len().saturating_sub(edit.kept.len()) as u64;
        }
        self.segments.splice(edit.range, edit.kept);
        self.release_unused(used);
        Some(())
    }

    fn cut(&self, start: f64, end: f64, replacement: Option<&Fragment>) -> Option<Edit> {
        let replacing = replacement.is_some();
        let first = self
            .segments
            .partition_point(|(f, _)| f.end_seconds() <= start);
        let mut last = first;
        let mut kept = Vec::new();
        // Keep the prefix before start and resume decoding only at a random
        // access point at or after end, even if it is in a later fragment.
        for (f, bytes) in &self.segments[first..] {
            if last == first && f.start_seconds() >= end {
                break;
            }
            if f.start_seconds() >= start && f.end_seconds() <= end {
                last += 1;
                continue;
            }
            if f.start_seconds() >= end && f.starts_with_sync {
                break;
            }
            let init = self.config(f.init_id)?;
            let scale = f64::from(f.scale);
            let (moof, payload) = parse_with_protection(bytes, init.protection.as_ref())?;
            let mut cut = None;
            let mut splice = None;
            let mut resume = None;
            let mut last_picture: Option<Sample> = None;
            let mut lost = Vec::new();
            // A replacement may use a coarser clock. End the old picture
            // on the last representable tick at or before the new start.
            let boundary = if let Some(next) = replacement.filter(|_| init.dimensions.is_some()) {
                u64::try_from(u128::from(next.start) * u128::from(f.scale) / u128::from(next.scale))
                    .ok()?
            } else {
                (start * scale).round() as u64
            };
            // Retain a packet prefix when the container can signal the
            // shortened duration. AAC-LC uses a silence frame instead.
            let keep_prefix = init.dimensions.is_some()
                || matches!(
                    init.codec.as_str(),
                    "vorbis"
                        | "ac-3"
                        | "ec-3"
                        | "mp4a.69"
                        | "mp4a.6B"
                        | "fLaC"
                        | "mp4a.40.5"
                        | "mp4a.67"
                );
            let original = init.fragment_from(&moof, f.start, |sample| {
                let t = sample.timestamp as f64 / scale;
                if replacing
                    && sample.timestamp < boundary
                    && sample.timestamp.saturating_add(u64::from(sample.duration)) > boundary
                {
                    splice = Some(sample);
                    if !keep_prefix {
                        cut = Some(sample);
                    }
                }
                // MSE allows a video frame starting less than a microsecond
                // after the old timestamp to replace that frame.
                let same_frame = replacing && init.dimensions.is_some() && start < t + 1e-6;
                if (t >= start || same_frame) && cut.is_none() {
                    cut = Some(sample);
                }
                if replacing
                    && init.dimensions.is_some()
                    && !same_frame
                    && sample.timestamp < boundary
                {
                    if cut.is_some() {
                        lost.push((sample.timestamp, sample.duration));
                    } else if last_picture.is_none_or(|p| sample.timestamp > p.timestamp) {
                        last_picture = Some(sample);
                    }
                }
                if sample.sync && t >= end && resume.is_none() {
                    resume = Some(sample);
                }
            })?;
            // No sample starts in this interval and the next sample is sync.
            if resume.is_some_and(|s| cut.is_some_and(|c| c.index == s.index)) && last == first {
                break;
            }
            if resume.is_some_and(|s| s.index == 0) {
                break;
            }
            let retained = splice.filter(|s| keep_prefix && cut.is_none_or(|c| s.index < c.index));
            if let Some(sample) =
                retained.or_else(|| hold_picture(last_picture?, &mut lost, boundary))
            {
                let count = cut.map_or_else(
                    || moof.traf[0].trun.iter().map(|run| run.samples.len()).sum(),
                    |sample| sample.index,
                );
                let mut prefix = moof.clone();
                resize_frame(&mut prefix, sample, boundary)?;
                let offset = cut.map_or(payload.len(), |s| s.offset);
                kept.push(piece(
                    init,
                    &prefix,
                    &payload[..offset],
                    None,
                    count,
                    f.start,
                )?);
            } else if let Some(cut) = cut {
                if cut.index != 0 {
                    kept.push(piece(
                        init,
                        &moof,
                        &payload[..cut.offset],
                        None,
                        cut.index,
                        f.start,
                    )?);
                }
                if let Some(sample) = splice.filter(|_| init.dimensions.is_none()) {
                    kept.push(silence(init, &moof, sample, boundary)?);
                }
            } else {
                // start falls inside the final sample. Its timestamp precedes start.
                kept.push((original, bytes.clone()));
            }
            last += 1;
            if let Some(s) = resume {
                kept.push(piece(
                    init,
                    &moof,
                    &payload[s.offset..],
                    Some(s),
                    usize::MAX,
                    f.start,
                )?);
                break;
            }
        }
        Some(Edit {
            range: first..last,
            kept,
        })
    }
}

// Cutting a reference picture also drops later-decoded B pictures whose
// presentation precedes the cut. Hold the last decodable picture only
// through the interval those discarded pictures continuously covered.
fn hold_picture(picture: Sample, lost: &mut [(u64, u32)], boundary: u64) -> Option<Sample> {
    let mut end = picture.timestamp.checked_add(picture.duration.into())?;
    if end >= boundary || lost.is_empty() || boundary - picture.timestamp > u64::from(u32::MAX) {
        return None;
    }
    lost.sort_unstable();
    for &(pts, duration) in lost.iter() {
        if pts > end {
            return None;
        }
        end = end.max(pts.checked_add(duration.into())?);
        if end >= boundary {
            return Some(picture);
        }
    }
    None
}

fn resize_frame(moof: &mut Moof, sample: Sample, end: u64) -> Option<()> {
    let duration = u32::try_from(end.checked_sub(sample.timestamp)?).ok()?;
    let shift = i64::from(sample.duration) - i64::from(duration);
    let mut base = 0;
    for run in &mut moof.traf.first_mut()?.trun {
        let next = base + run.samples.len();
        if next > sample.index {
            let mut entries: Vec<_> = run.samples.iter().collect();
            for (i, entry) in entries.iter_mut().enumerate() {
                if base <= sample.index {
                    // Materialize the shared duration before changing one entry.
                    entry.duration.get_or_insert(sample.duration);
                }
                if base + i == sample.index {
                    entry.duration = Some(duration);
                }
                // A reordered picture can be followed in decode order by
                // earlier pictures. Preserve their PTS as their DTS moves.
                if sample.index + 1 < next {
                    let delta = if base + i > sample.index { shift } else { 0 };
                    entry.cts = Some(entry.cts.unwrap_or(0).checked_add(delta)?);
                }
            }
            run.samples = TrunSamples::Explicit(entries);
        }
        base = next;
    }
    (sample.index < base).then_some(())
}

// MSE audio splice without crossfading: replace the old overlapping frame
// with silence up to the new sample. The access units are FFmpeg's second
// raw AAC-LC packet for anullsrc at 48 kHz, without the ADTS header.
// Layouts in index order: mono, stereo, 3.0, 4.0, 5.0, 5.1 and 7.1.
fn silence(init: &Init, original: &Moof, sample: Sample, end: u64) -> Option<(Fragment, Bytes)> {
    if init.protection.is_some() {
        return None;
    }
    let [Codec::Mp4a(audio)] = init.description.codecs.as_slice() else {
        return None;
    };
    let config = audio.esds.es_desc.dec_config.dec_specific.as_ref()?;
    let data: &[u8] = match config.chan_conf {
        1 => &[0x01, 0x18, 0x20, 0x07],
        2 => &[0x21, 0x10, 0x04, 0x60, 0x8c, 0x1c],
        3 => &[0x01, 0x18, 0x20, 0x01, 0x08, 0x80, 0x23, 0x04, 0x60, 0xe0],
        4 => &[
            0x01, 0x18, 0x20, 0x01, 0x08, 0x80, 0x23, 0x04, 0x60, 0x03, 0x18, 0x20, 0x07,
        ],
        5 => &[
            0x01, 0x18, 0x20, 0x01, 0x08, 0x80, 0x23, 0x04, 0x60, 0x23, 0x10, 0x04, 0x60, 0x8c,
            0x1c,
        ],
        6 => &[
            0x01, 0x18, 0x20, 0x01, 0x08, 0x80, 0x23, 0x04, 0x60, 0x23, 0x10, 0x04, 0x60, 0x8c,
            0x0c, 0x23, 0x00, 0x00, 0xe0,
        ],
        7 => &[
            0x01, 0x18, 0x20, 0x01, 0x08, 0x80, 0x23, 0x04, 0x60, 0x23, 0x10, 0x04, 0x60, 0x8c,
            0x04, 0xa2, 0x00, 0x8c, 0x11, 0x81, 0x84, 0x60, 0x00, 0x1c,
        ],
        _ => return None,
    };
    let moof = Moof {
        mfhd: original.mfhd.clone(),
        traf: vec![Traf {
            tfhd: Tfhd {
                track_id: init.defaults.track_id,
                default_base_is_moof: true,
                default_sample_duration: Some(u32::try_from(end - sample.timestamp).ok()?),
                default_sample_size: Some(data.len() as u32),
                ..Default::default()
            },
            tfdt: Some(Tfdt {
                base_media_decode_time: sample.dts,
            }),
            trun: vec![Trun {
                data_offset: None,
                samples: TrunSamples::Inherited {
                    count: 1,
                    first_flags: Some(0x02000000),
                },
            }],
            ..Default::default()
        }],
    };
    let fragment = init.fragment(&moof, |_| {})?;
    if fragment.start != sample.timestamp || fragment.end != end {
        return None;
    }
    Some((fragment, encode_fragment(moof, data)?))
}

pub(super) struct AudioSlice<'a> {
    init: &'a Init,
    moof: Moof,
    payload: &'a [u8],
    pub first: Sample,
    count: usize,
    pub end: u64,
}

impl AudioSlice<'_> {
    pub fn encode(self) -> Option<Bytes> {
        Some(
            piece(
                self.init,
                &self.moof,
                self.payload,
                Some(self.first),
                self.count,
                self.first.timestamp,
            )?
            .1,
        )
    }
}

pub(super) fn parse(bytes: &[u8]) -> Option<(Moof, &[u8])> {
    parse_with_protection(bytes, None)
}

fn parse_with_protection<'a>(
    mut bytes: &'a [u8],
    protection: Option<&cenc::Protection>,
) -> Option<(Moof, &'a [u8])> {
    let mut moof = None;
    let mut moof_start = 0;
    while !bytes.is_empty() {
        let mut atom = bytes;
        let h = Header::decode(&mut bytes).ok()?;
        let (body, rest) = bytes.split_at_checked(h.size?)?;
        match &<[u8; 4]>::from(h.kind) {
            b"moof" => {
                moof_start = atom.len();
                let raw = atom;
                let mut parsed = Moof::decode(&mut atom).ok()?;
                if let Some(protection) = protection {
                    protection.prepare_edit(parsed.traf.first_mut()?, raw, 0)?;
                }
                if protection.is_some() || parsed.traf.iter().any(|t| t.senc.is_some()) {
                    cenc::editable(body)?;
                }
                moof = Some(parsed);
            }
            b"mdat" => {
                let moof = moof?;
                // This parser requires one contiguous payload in decode order.
                let first = moof.traf.first()?.trun.first()?;
                if first.data_offset.is_some_and(|offset| {
                    usize::try_from(offset).ok() != Some(moof_start - bytes.len())
                }) {
                    return None;
                }
                return Some((moof, body));
            }
            _ => (),
        }
        bytes = rest;
    }
    None
}

fn piece(
    init: &Init,
    original: &Moof,
    data: &[u8],
    from: Option<Sample>,
    count: usize,
    origin: u64,
) -> Option<(Fragment, Bytes)> {
    let mut moof = original.clone();
    let traf = moof.traf.first_mut()?;
    // Sample-indexed auxiliary boxes would also need to be sliced.
    if let Some(protection) = &init.protection {
        protection.retain_samples(traf, from.map_or(0, |s| s.index), count)?;
    } else if !traf.sbgp.is_empty()
        || !traf.sgpd.is_empty()
        || !traf.subs.is_empty()
        || !traf.saiz.is_empty()
        || !traf.saio.is_empty()
    {
        return None;
    }
    let mut skip = 0;
    if let Some(sample) = from {
        traf.tfdt.as_mut()?.base_media_decode_time = sample.dts;
        skip = sample.index;
    }
    let mut left = count;
    traf.trun.retain_mut(|run| {
        let n = run.samples.len();
        let take = n.saturating_sub(skip).min(left);
        if take != 0 {
            let entries = run.samples.iter().skip(skip).take(take).collect();
            run.samples = TrunSamples::Explicit(entries);
            run.data_offset = None;
            left -= take;
        }
        skip = skip.saturating_sub(n);
        take != 0
    });
    let fragment = init.fragment_from(&moof, origin, |_| {})?;
    if fragment.size != data.len() {
        return None;
    }
    Some((fragment, encode_fragment(moof, data)?))
}

pub(super) fn encode_fragment(moof: Moof, data: &[u8]) -> Option<Bytes> {
    encode_parts(moof, &[data])
}

pub(super) fn encode_parts(mut moof: Moof, parts: &[&[u8]]) -> Option<Bytes> {
    // The first trun addresses mdat relative to moof. Subsequent runs follow
    // the previous run's data. Measure with the fixed-width offset present.
    let traf = moof.traf.first_mut()?;
    if !traf.saio.is_empty() && traf.senc.is_none() {
        return None;
    }
    for run in &mut traf.trun {
        run.data_offset = None;
    }
    moof.traf[0].trun.first_mut()?.data_offset = Some(0);
    let mut bytes = Vec::new();
    moof.encode(&mut bytes).ok()?;
    moof.traf[0].trun[0].data_offset = Some(i32::try_from(bytes.len() + 8).ok()?);
    if !moof.traf[0].saio.is_empty() {
        let [saio] = moof.traf[0].saio.as_mut_slice() else {
            return None;
        };
        saio.offsets = vec![cenc::first_offset(&bytes)?];
    }
    let size = bytes.len();
    bytes.clear();
    moof.encode(&mut bytes).ok()?;
    if bytes.len() != size {
        return None;
    }
    // Encode the header directly so a borrowed payload doesn't need its
    // own temporary Mdat allocation before being copied to the output.
    let len = parts.iter().map(|part| part.len()).sum::<usize>();
    bytes.reserve_exact(8 + len);
    Header {
        kind: FourCC::new(b"mdat"),
        size: Some(len),
    }
    .encode(&mut bytes)
    .ok()?;
    for part in parts {
        bytes.extend_from_slice(part);
    }
    Some(bytes.into())
}
