//! Resolve movie-fragment relative addresses before publishing any track.
//! Runs are read in decode order, but their bytes may be in different mdats.
use super::{Moof, LIMIT};
use std::ops::Range;

#[derive(Clone)]
pub(super) struct Payload {
    runs: Vec<Vec<Range<usize>>>,
    // Physical order lets us validate each mdat once, including overlap
    // between different tracks. Addresses include any segment prefixes.
    pending: Vec<Range<usize>>,
}

impl Payload {
    pub fn new(start: usize, moof: &Moof, defaults: impl Fn(u32) -> Option<u32>) -> Option<Self> {
        let mut runs = Vec::new();
        let mut pending = Vec::new();
        for traf in &moof.traf {
            let h = &traf.tfhd;
            if h.base_data_offset.is_some() || (moof.traf.len() > 1 && !h.default_base_is_moof) {
                return None;
            }
            let default = h.default_sample_size.unwrap_or(defaults(h.track_id)?);
            let mut track = Vec::new();
            let mut next = None;
            for run in &traf.trun {
                if run.samples.len() > 65536 {
                    return None;
                }
                let begin = match run.data_offset {
                    Some(offset) => start.checked_add(usize::try_from(offset).ok()?)?,
                    None => next?,
                };
                let end = match &run.samples {
                    mp4_atom::TrunSamples::Inherited { count, .. } => {
                        begin.checked_add(count.checked_mul(default)? as usize)?
                    }
                    mp4_atom::TrunSamples::Explicit(samples) => {
                        samples.iter().try_fold(begin, |pos, sample| {
                            pos.checked_add(sample.size.unwrap_or(default) as usize)
                        })?
                    }
                };
                if end == begin || end > LIMIT {
                    return None;
                }
                pending.push(begin..end);
                track.push(begin..end);
                next = Some(end);
            }
            next?;
            runs.push(track);
        }
        pending.sort_unstable_by_key(|r| std::cmp::Reverse(r.start));
        if pending.is_empty() || pending.windows(2).any(|p| p[1].end > p[0].start) {
            return None;
        }
        Some(Self { runs, pending })
    }

    // A run cannot straddle a box header. If its address is beyond this
    // box, the next mdat may still be arriving in another append.
    pub fn accept(&mut self, body: Range<usize>) -> Option<bool> {
        while let Some(run) = self.pending.last() {
            if run.start >= body.end {
                return (run.start >= body.end + 8).then_some(false);
            }
            if run.start < body.start || run.end > body.end {
                return None;
            }
            self.pending.pop();
        }
        Some(true)
    }

    pub fn contiguous(&self, body: Range<usize>) -> bool {
        let mut pos = body.start;
        for run in &self.runs[0] {
            if run.start != pos {
                return false;
            }
            pos = run.end;
        }
        pos == body.end
    }

    pub fn collect(&self, track: usize, input: &[u8]) -> Vec<u8> {
        let runs = &self.runs[track];
        let mut data = Vec::with_capacity(runs.iter().map(Range::len).sum());
        for run in runs {
            data.extend_from_slice(&input[run.clone()]);
        }
        data
    }
}
