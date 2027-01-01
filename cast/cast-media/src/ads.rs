use super::{AdSchedule, MediaSession, PlayerState};
use serde_json::{json, Value};
use std::collections::HashMap;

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
