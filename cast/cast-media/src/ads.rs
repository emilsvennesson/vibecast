use super::{AdSchedule, MediaSession, PlayerState};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};

pub(super) struct ActiveAd {
    pub status: Value,
    pub skip_to: Option<f64>,
    pub index: usize,
}

// Break positions use the content clock. Only unexpanded embedded breaks
// offset subsequent positions on the physical stream.
struct Break<'a> {
    index: usize,
    position: f64,
    duration: f64,
    expanded: bool,
    clips: Vec<(&'a Value, f64)>,
}

fn timeline(ads: &AdSchedule) -> Vec<Break<'_>> {
    if ads.breaks.is_empty() {
        return Vec::new();
    }
    let clips: HashMap<_, _> = ads
        .break_clips
        .iter()
        .filter_map(|clip| {
            let duration = clip["duration"].as_f64().filter(|d| *d > 0.)?;
            Some((clip["id"].as_str()?, (clip, duration)))
        })
        .collect();
    let mut breaks: Vec<_> = ads
        .breaks
        .iter()
        .enumerate()
        .filter_map(|(index, br)| {
            if br["isEmbedded"] != true {
                return None;
            }
            br["id"].as_str()?;
            let position = br["position"].as_f64().filter(|p| *p >= 0.)?;
            let clips: Vec<_> = br["breakClipIds"]
                .as_array()?
                .iter()
                .map(|id| clips.get(id.as_str()?).copied())
                .collect::<Option<_>>()?;
            let duration: f64 = clips.iter().map(|(_, d)| d).sum();
            (duration > 0. && duration.is_finite()).then_some(Break {
                index,
                position,
                duration,
                expanded: br["expanded"] == true,
                clips,
            })
        })
        .collect();
    breaks.sort_by(|a, b| a.position.total_cmp(&b.position));
    breaks
}

/// Convert a content position to the decoder clock. At the exact insertion
/// point begin with the break, including pre-roll at zero.
pub fn stream_time(ads: &AdSchedule, position: f64) -> f64 {
    let mut raw = position;
    for br in timeline(ads) {
        if !br.expanded && position > br.position {
            raw += br.duration;
        }
    }
    if raw.is_finite() {
        raw
    } else {
        position
    }
}

impl MediaSession {
    /// Convert a decoder timestamp to the sender's content timeline.
    pub fn content_time(&self, raw: f64) -> f64 {
        let Some(media) = &self.current_media else {
            return raw;
        };
        let mut time = raw;
        for br in timeline(&media.ads) {
            if time <= br.position {
                break;
            }
            if !br.expanded {
                time = (time - br.duration).max(br.position);
            }
        }
        time
    }

    /// Convert a content seek or initial playback position to a decoder timestamp.
    pub fn stream_time(&self, position: f64) -> f64 {
        self.current_media
            .as_ref()
            .map_or(position, |m| stream_time(&m.ads, position))
    }

    pub(super) fn active_ad(&self) -> Option<ActiveAd> {
        if self.loading || self.player_state == PlayerState::Idle {
            return None;
        }
        let ads = &self.current_media.as_ref()?.ads;
        let mut offset = 0.;
        for br in timeline(ads) {
            let start = br.position + offset;
            if self.current_time < start {
                break;
            }
            if !br.expanded {
                offset += br.duration;
            }
            if self.current_time >= start + br.duration {
                continue;
            }
            let mut cursor = start;
            for (clip, duration) in br.clips {
                let end = cursor + duration;
                if !end.is_finite() {
                    return None;
                }
                if self.current_time < end {
                    // A paused decoder can land just before the requested boundary.
                    if self.skipped_until == Some(end) {
                        return None;
                    }
                    let elapsed = self.current_time - cursor;
                    let mut status = json!({
                        "breakId":ads.breaks[br.index]["id"], "breakClipId":clip["id"],
                        "currentBreakTime":self.current_time-start,
                        "currentBreakClipTime":elapsed
                    });
                    let threshold = clip["whenSkippable"].as_f64().filter(|s| *s >= 0.);
                    if let Some(seconds) = threshold {
                        status["whenSkippable"] = json!(seconds);
                    }
                    return Some(ActiveAd {
                        index: br.index,
                        status,
                        skip_to: threshold.filter(|s| elapsed >= *s).map(|_| end),
                    });
                }
                cursor = end;
            }
        }
        None
    }
}

struct SeekBreak {
    start: f64,
    end: f64,
    target: f64,
    entered: bool,
}

#[derive(Default)]
pub(super) struct BreakPlayback {
    seek: VecDeque<SeekBreak>,
    playing: Option<usize>,
}

impl BreakPlayback {
    fn advance(&mut self) -> Option<f64> {
        self.playing = None;
        let finished = self.seek.pop_front()?;
        Some(self.seek.front().map_or(finished.target, |br| br.start))
    }
}

impl MediaSession {
    /// Resolve a content seek using the default closest-unwatched policy.
    pub fn seek_target(&mut self, time: f64) -> f64 {
        self.seek_with_breaks(time, None)
    }

    /// Explicit receiver selections override watched state and playback order.
    /// An empty selection bypasses all breaks for this one seek.
    pub fn seek_with_breaks(&mut self, time: f64, selection: Option<&[String]>) -> f64 {
        self.skipped_until = None;
        self.breaks.seek.clear();
        let raw = self.stream_time(time);
        let target = self
            .live_seekable_range
            .map_or(raw, |range| raw.clamp(range.start, range.end));
        let Some(media) = &self.current_media else {
            return target;
        };
        let mut offset = 0.;
        let mut candidates = HashMap::new();
        let mut distance = f64::INFINITY;
        for br in timeline(&media.ads) {
            let start = br.position + offset;
            let end = start + br.duration;
            if !br.expanded {
                offset += br.duration;
            }
            let info = &media.ads.breaks[br.index];
            let entry = SeekBreak {
                start,
                end,
                target,
                entered: false,
            };
            if selection.is_some() {
                if let Some(id) = info["id"].as_str() {
                    candidates.insert(id, entry);
                }
                continue;
            }
            if info["isWatched"] == true {
                continue;
            }
            let crossed = (self.current_time < start && target >= end)
                || (self.current_time >= end && target < start);
            if crossed && (target - start).abs() < distance {
                distance = (target - start).abs();
                self.breaks.seek.clear();
                self.breaks.seek.push_back(entry);
            }
        }
        if let Some(ids) = selection {
            self.breaks
                .seek
                .extend(ids.iter().filter_map(|id| candidates.remove(id.as_str())));
        }
        self.breaks.seek.front().map_or(target, |s| s.start)
    }

    pub(super) fn skip_target(&mut self) -> Option<f64> {
        let end = self.active_ad()?.skip_to?;
        self.skipped_until = Some(end);
        if self
            .breaks
            .seek
            .front()
            .is_some_and(|s| end >= s.end && self.current_time >= s.start)
        {
            return self.breaks.advance();
        }
        Some(end)
    }

    /// Check a playing decoder sample before publishing it. A returned
    /// timestamp is an automatic player seek, not another sender request.
    pub fn break_transition(&mut self, position: f64) -> Option<f64> {
        if let Some(seek) = self.breaks.seek.front_mut() {
            if position >= seek.start && position < seek.end {
                seek.entered = true;
            } else if seek.entered && position >= seek.end {
                return self.breaks.advance();
            }
            // Never apply default watched filtering to a receiver-selected
            // break, or to a stale sample from before its deferred seek.
            return None;
        }
        let ads = &self.current_media.as_ref()?.ads;
        let mut offset = 0.;
        for br in timeline(ads) {
            let start = br.position + offset;
            if !br.expanded {
                offset += br.duration;
            }
            if position < start {
                break;
            }
            let end = start + br.duration;
            if position < end {
                if self.breaks.playing != Some(br.index)
                    && ads.breaks[br.index]["isWatched"] == true
                {
                    if self.skipped_until == Some(end) {
                        return None;
                    }
                    self.skipped_until = Some(end);
                    return Some(end);
                }
                self.breaks.playing = Some(br.index);
                return None;
            }
        }
        self.breaks.playing = None;
        None
    }
}

/// Client-stitched clips run on a separate clock while the content is paused.
pub struct ClientBreak {
    pub break_id: String,
    pub break_clip_id: String,
    pub current_break_time: f64,
    pub current_break_clip_time: f64,
    pub when_skippable: Option<f64>,
}

impl ClientBreak {
    pub(super) fn status(&self) -> Value {
        let mut status = json!({"breakId":self.break_id,"breakClipId":self.break_clip_id,
            "currentBreakTime":self.current_break_time,"currentBreakClipTime":self.current_break_clip_time});
        if let Some(t) = self.when_skippable {
            status["whenSkippable"] = json!(t);
        }
        status
    }

    pub(super) fn skippable(&self) -> bool {
        self.when_skippable
            .is_some_and(|t| t >= 0. && self.current_break_clip_time >= t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Volume;

    fn session() -> MediaSession {
        let request = serde_json::from_value(json!({"requestId":1,"media":{
            "contentId":"show","breaks":[
                {"id":"early","isEmbedded":true,"position":10,"breakClipIds":["a"]},
                {"id":"late","isEmbedded":true,"position":20,"breakClipIds":["a","b"]}],
            "breakClips":[{"id":"a","duration":4,"whenSkippable":1},{"id":"b","duration":6}]
        }}))
        .unwrap();
        let mut session = MediaSession::new(Volume::default());
        session.begin_item(&request);
        session.report(PlayerState::Playing, 2., Some(60.), None, 0);
        session
    }

    fn sample(session: &mut MediaSession, raw: f64) {
        assert_eq!(session.break_transition(raw), None);
        session.report(PlayerState::Playing, raw, None, None, 0);
    }

    #[test]
    fn seek_across_two_breaks_resumes_after_the_last_clip() {
        let mut s = session();
        assert_eq!(s.seek_target(35.), 24.);
        sample(&mut s, 25.);
        assert_eq!(s.skip_target(), Some(28.));
        sample(&mut s, 29.);
        assert_eq!(s.skip_target(), None);
        assert_eq!(s.break_transition(34.1), Some(49.));
        sample(&mut s, 49.);
        assert_eq!(s.seek_target(4.), 10.);
        sample(&mut s, 11.);
        assert_eq!(s.break_transition(14.), Some(4.));
        sample(&mut s, 4.);
        assert_eq!(s.seek_target(35.), 49.);
        assert_eq!(s.break_transition(10.2), Some(14.));
        assert_eq!(s.break_transition(10.3), None);
    }

    #[test]
    fn receiver_can_replay_and_reorder_breaks_then_restore_default_policy() {
        let mut s = session();
        sample(&mut s, 11.);
        sample(&mut s, 15.);
        let ids = ["late".into(), "early".into()];
        assert_eq!(s.seek_with_breaks(35., Some(&ids)), 24.);
        sample(&mut s, 25.);
        assert_eq!(s.break_transition(34.), Some(10.));
        sample(&mut s, 11.);
        assert_eq!(s.skip_target(), Some(49.));
        sample(&mut s, 49.);
        assert_eq!(s.seek_with_breaks(3., Some(&[])), 3.);
        sample(&mut s, 3.);
        assert_eq!(s.break_transition(11.), Some(14.));
    }

    #[test]
    fn new_seek_replaces_pending_destination() {
        let mut s = session();
        assert_eq!(s.seek_target(35.), 24.);
        sample(&mut s, 25.);
        assert_eq!(s.seek_target(17.), 21.);
        sample(&mut s, 21.);
        assert_eq!(s.break_transition(34.), None);
    }
}
