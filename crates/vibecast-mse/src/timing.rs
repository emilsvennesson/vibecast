//! MSE coded frame groups. A SourceBuffer has one offset, even when its
//! elementary streams have different timescales and initial timestamps.
use super::{Fragment, Presentation, Track};

#[derive(Default, Clone, Copy)]
pub(super) struct Timeline {
    sequence: bool,
    start: Option<f64>,
    end: f64,
    pub offset: f64,
    pub pending_init: bool,
}

impl Timeline {
    pub fn reset(&mut self) {
        self.start = self.sequence.then_some(self.end);
    }

    pub fn begin<'a>(
        &mut self,
        inputs: impl Iterator<Item = (&'a Track, &'a Fragment)> + Clone,
    ) -> Option<bool> {
        let mut first = f64::INFINITY;
        let mut discontinuity = false;
        for (track, f) in inputs.clone() {
            let scale = f64::from(f.scale);
            first = first.min(f.first_pts as f64 / scale);
            if let Some((last, duration, previous_scale)) = track.last_decode {
                // Compare on a shared clock without rounding a frame boundary.
                let dts = i128::from(f.decode)
                    + i128::from((self.offset * scale).round() as i64)
                    + i128::from(track.decode_bias);
                let delta =
                    dts * i128::from(previous_scale) - i128::from(last) * i128::from(f.scale);
                discontinuity |=
                    delta < 0 || delta > 2 * i128::from(duration) * i128::from(f.scale);
            }
        }
        if discontinuity && self.start.is_none() {
            if self.sequence {
                self.start = Some(self.end);
            } else {
                self.end = first + self.offset;
            }
        }
        if let Some(start) = self.start.take() {
            self.offset = start - first;
            self.end = start;
            discontinuity = true;
        }
        // A shared sequence boundary can fall between ticks on several
        // new audio clocks. Measure each from the same unrounded offset.
        if self.sequence {
            let offset = self.offset;
            for (track, f) in inputs {
                let Some((prev, _)) = track.segments.last() else {
                    continue;
                };
                if prev.scale == f.scale || track.init.as_ref()?.dimensions.is_some() {
                    continue;
                }
                let scale = f64::from(f.scale);
                let start = f.start_seconds();
                let end = prev.end_seconds();
                if start + offset >= end && start + (offset * scale).round() / scale < end {
                    self.offset = self.offset.max((offset * scale).ceil() / scale);
                }
            }
        }
        Some(discontinuity)
    }

    pub fn advance(&mut self, f: &Fragment) {
        self.end = self.end.max(f.end_seconds());
    }
}

impl Presentation {
    /// Set the append mode. Entering sequence mode schedules alignment on
    /// the first coded frame, even when initialization is appended separately.
    pub fn set_sequence(&self, kind: &str, sequence: bool) -> bool {
        self.configure(kind, |t| {
            t.sequence = sequence;
            t.reset();
        })
    }

    pub fn set_timestamp_offset(&self, kind: &str, seconds: f64) -> bool {
        seconds.is_finite()
            && self.configure(kind, |t| {
                t.offset = seconds;
                t.start = t.sequence.then_some(seconds);
            })
    }

    pub fn timestamp_offset(&self, kind: &str) -> f64 {
        self.0
            .lock()
            .ok()
            .and_then(|s| s.timelines.get(kind).map(|t| t.offset))
            .unwrap_or_default()
    }

    fn configure(&self, kind: &str, change: impl FnOnce(&mut Timeline)) -> bool {
        let Ok(mut state) = self.0.lock() else {
            return false;
        };
        state.ended = false;
        let parsing = match kind {
            "mux" => state.mux.as_ref().is_some_and(|p| {
                !state.tracks.is_empty()
                    && (!p.bytes.is_empty()
                        || state.webm_mux.as_ref().is_some_and(|input| input.parsing()))
            }),
            "audio" | "video" => state.tracks.get(kind).is_some_and(|t| {
                t.init.is_some()
                    && (!t.pending.is_empty()
                        || t.mpeg_audio.parsing()
                        || t.webm.as_ref().is_some_and(|input| input.parsing()))
            }),
            _ => return false,
        };
        if parsing {
            return false;
        }
        change(state.timelines.entry(kind.into()).or_default());
        true
    }
}
