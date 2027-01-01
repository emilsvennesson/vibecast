use super::{MediaSession, PlayerState};
use serde_json::{json, Value};

pub(super) struct ActiveAd {
    pub status: Value,
    pub skip_to: Option<f64>,
}

impl MediaSession {
    // Expanded ads are part of the player's normal timeline. The same
    // calculation drives status, the advertised command and SKIP_AD itself.
    pub(super) fn active_ad(&self) -> Option<ActiveAd> {
        if self.loading || self.player_state == PlayerState::Idle {
            return None;
        }
        let ads = &self.current_media.as_ref()?.ads;
        ads.breaks.iter().find_map(|br| {
            let start = br["position"].as_f64()?;
            if br["isEmbedded"] != true
                || br["expanded"] != true
                || start < 0.
                || self.current_time < start
            {
                return None;
            }
            let mut cursor = start;
            for id in br["breakClipIds"].as_array()? {
                let id = id.as_str()?;
                let clip = ads.break_clips.iter().find(|c| c["id"] == id)?;
                let duration = clip["duration"].as_f64().filter(|d| *d > 0.)?;
                let end = cursor + duration;
                if !end.is_finite() {
                    return None;
                }
                if self.current_time < end {
                    // A paused decoder can land just before the requested boundary.
                    // Do not re-enable a skipped clip while the seek settles.
                    if self.skipped_until == Some(end) {
                        return None;
                    }
                    let elapsed = self.current_time - cursor;
                    let mut status = json!({
                        "breakId":br["id"].as_str()?, "breakClipId":id,
                        "currentBreakTime":self.current_time-start,
                        "currentBreakClipTime":elapsed
                    });
                    let threshold = clip["whenSkippable"].as_f64().filter(|s| *s >= 0.);
                    if let Some(seconds) = threshold {
                        status["whenSkippable"] = json!(seconds);
                    }
                    return Some(ActiveAd {
                        status,
                        skip_to: threshold.filter(|s| elapsed >= *s).map(|_| end),
                    });
                }
                cursor = end;
            }
            None
        })
    }
}
