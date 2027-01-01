//! Append windows and coded frame removal for clear fragmented MP4. Only re-encode the boxes at
//! the cut boundaries. Compressed samples remain byte-for-byte unchanged.
use super::{Bytes, Fragment, Init, TimeRange, Track, LIMIT, MAX_SEGMENTS};
use mp4_atom::{Decode, Encode, Header, Mdat, Moof, TrunSamples};

#[derive(Clone, Copy)]
pub(super) struct Sample {
    pub index: usize,
    pub dts: u64,
    pub offset: usize,
    pub timestamp: u64,
    pub duration: u32,
    pub sync: bool,
}

// Both tracks of a multiplexed append are checked before either is committed.
pub(super) struct Prepared {
    pub segment: Option<(usize, Fragment, Bytes)>,
    pub need_sync: bool,
    pub bias: i64,
}

impl Prepared {
    pub fn size(&self) -> usize {
        self.segment.as_ref().map_or(0, |(_, _, bytes)| bytes.len())
    }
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
            segment: None,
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
            let (mut moof, payload) = parse(&bytes)?;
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
            if first.index == 0 && stop.is_none() {
                if shift == 0 && bias == 0 {
                    (f, bytes)
                } else {
                    let tfdt = moof.traf[0].tfdt.as_mut()?;
                    tfdt.base_media_decode_time = dts;
                    (
                        init.fragment(&moof, |_| {})?,
                        encode_fragment(moof, payload)?,
                    )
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
                )?
            }
        };
        let index = self.insertion(&f)?;
        Some(Prepared {
            segment: Some((index, f, bytes)),
            need_sync,
            bias,
        })
    }

    pub(super) fn remove(&mut self, start: f64, end: f64, used: &mut usize) -> Option<()> {
        let Some(init) = &self.init else {
            return Some(());
        };
        let scale = f64::from(init.scale);
        let first = self
            .segments
            .partition_point(|(f, _)| f.end as f64 / scale <= start);
        let mut last = first;
        let mut kept = Vec::new();
        // Keep the prefix before start and resume decoding only at a random
        // access point at or after end, even if it is in a later fragment.
        for (f, bytes) in &self.segments[first..] {
            if last == first && f.start as f64 / scale >= end {
                return Some(());
            }
            if f.start as f64 / scale >= start && f.end as f64 / scale <= end {
                last += 1;
                continue;
            }
            let (moof, payload) = parse(bytes)?;
            let mut cut = None;
            let mut resume = None;
            let original = init.fragment(&moof, |sample| {
                let t = sample.timestamp as f64 / scale;
                if t >= start && cut.is_none() {
                    cut = Some(sample);
                }
                if sample.sync && t >= end && resume.is_none() {
                    resume = Some(sample);
                }
            })?;
            // No sample starts in this interval and the next sample is sync.
            if resume.is_some_and(|s| cut.is_some_and(|c| c.index == s.index)) && last == first {
                return Some(());
            }
            if resume.is_some_and(|s| s.index == 0) {
                break;
            }
            if let Some(cut) = cut {
                if cut.index != 0 {
                    kept.push(piece(init, &moof, &payload[..cut.offset], None, cut.index)?);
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
                )?);
                break;
            }
        }
        let size = |items: &[(Fragment, Bytes)]| items.iter().map(|(_, b)| b.len()).sum::<usize>();
        let total = *used - size(&self.segments[first..last]) + size(&kept);
        if total > LIMIT || self.segments.len() - (last - first) + kept.len() > MAX_SEGMENTS {
            return None;
        }
        if first == 0 {
            self.sequence += last.saturating_sub(kept.len()) as u64;
        }
        self.segments.splice(first..last, kept);
        *used = total;
        Some(())
    }
}

fn parse(mut bytes: &[u8]) -> Option<(Moof, &[u8])> {
    let mut moof = None;
    let mut moof_start = 0;
    while !bytes.is_empty() {
        let mut atom = bytes;
        let h = Header::decode(&mut bytes).ok()?;
        let (body, rest) = bytes.split_at_checked(h.size?)?;
        match &<[u8; 4]>::from(h.kind) {
            b"moof" => {
                moof_start = atom.len();
                moof = Some(Moof::decode(&mut atom).ok()?);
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
) -> Option<(Fragment, Bytes)> {
    let mut moof = original.clone();
    let traf = moof.traf.first_mut()?;
    // Sample-indexed auxiliary boxes would also need to be sliced.
    if !traf.sbgp.is_empty()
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
    let fragment = init.fragment(&moof, |_| {})?;
    if fragment.size != data.len() {
        return None;
    }
    Some((fragment, encode_fragment(moof, data)?))
}

pub(super) fn encode_fragment(mut moof: Moof, data: &[u8]) -> Option<Bytes> {
    // The first trun addresses mdat relative to moof. Subsequent runs follow
    // the previous run's data. Measure with the fixed-width offset present.
    moof.traf[0].trun[0].data_offset = Some(0);
    let mut bytes = Vec::new();
    moof.encode(&mut bytes).ok()?;
    moof.traf[0].trun[0].data_offset = Some(i32::try_from(bytes.len() + 8).ok()?);
    bytes.clear();
    moof.encode(&mut bytes).ok()?;
    Mdat {
        data: data.to_vec(),
    }
    .encode(&mut bytes)
    .ok()?;
    Some(bytes.into())
}
