//! Validate media controls against the active player and media.
use super::{MediaSession, Track, TrackRequest, TrackType};
use std::collections::HashSet;

pub(super) fn valid_tracks(tracks: &[Track], ids: &[i64]) -> bool {
    let mut available = HashSet::new();
    if tracks.iter().any(|t| !available.insert(t.track_id)) {
        return false;
    }
    let mut kinds = HashSet::new();
    ids.iter().all(|id| {
        tracks
            .iter()
            .find(|t| t.track_id == *id)
            .is_some_and(|t| kinds.insert(t.kind))
    })
}

impl MediaSession {
    pub(super) fn supports_rate(&self, rate: f64) -> bool {
        self.playback_rate_range.is_some_and(|[min, max]| {
            rate > 0.0 && (f64::from(min)..=f64::from(max)).contains(&(rate * 100.0))
        })
    }

    pub(super) fn edit_tracks(&mut self, r: TrackRequest) -> Option<()> {
        let media = self.current_media.as_mut()?;
        if !self.track_control
            || r.text_track_style
                .as_ref()
                .is_some_and(|style| !style.is_object())
        {
            return None;
        }
        let mut ids = r
            .active_track_ids
            .unwrap_or_else(|| self.active_track_ids.clone());
        if r.enable_text_tracks.is_some() || r.language.is_some() {
            ids.retain(|id| {
                !media
                    .tracks
                    .iter()
                    .any(|t| t.track_id == *id && t.kind == TrackType::Text)
            });
            if r.enable_text_tracks != Some(false) {
                let text = media.tracks.iter().find(|t| {
                    t.kind == TrackType::Text
                        && r.language.as_ref().is_none_or(|lang| {
                            t.language
                                .as_ref()
                                .is_some_and(|code| code.eq_ignore_ascii_case(lang))
                        })
                })?;
                ids.push(text.track_id);
            }
        }
        if !valid_tracks(&media.tracks, &ids) {
            return None;
        }
        self.active_track_ids = ids;
        if r.text_track_style.is_some() {
            media.text_track_style = r.text_track_style;
        }
        Some(())
    }

    /// Update the selectable in-band track list after the player reads the manifest.
    pub fn report_tracks(&mut self, mut tracks: Vec<Track>, active: Vec<i64>) -> bool {
        if !self.track_control || !valid_tracks(&tracks, &active) {
            return false;
        }
        let Some(media) = self.current_media.as_mut() else {
            return false;
        };
        // Bridge relay URLs are private to the player. Preserve the sender's
        // original descriptions for tracks it supplied.
        for track in &mut tracks {
            if let Some(original) = media
                .tracks
                .iter()
                .find(|t| t.track_id == track.track_id && t.kind == track.kind)
            {
                track
                    .track_content_id
                    .clone_from(&original.track_content_id);
            }
        }
        if media.tracks == tracks && self.active_track_ids == active {
            return false;
        }
        media.tracks = tracks;
        self.active_track_ids = active;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{media_command, PlayerState, Volume};
    use serde_json::json;

    #[test]
    fn track_selection_rejects_conflicting_ids_and_keeps_original_urls() {
        let mut session = MediaSession::new(Volume::default());
        let tracks: Vec<Track> = serde_json::from_value(json!([
            {"type":"TEXT","trackId":9,"language":"sv","trackContentId":"https://example.test/sv.vtt"},
            {"type":"TEXT","trackId":10,"language":"en"},
            {"type":"AUDIO","trackId":11,"language":"sv"}
        ])).unwrap();
        session.current_media = Some(
            serde_json::from_value(json!({
                "contentId":"one","tracks":tracks
            }))
            .unwrap(),
        );
        session.player_state = PlayerState::Playing;
        let commands = |s: &MediaSession| s.status_response(1).status[0].supported_media_commands;
        assert_eq!(commands(&session) & media_command::EDIT_TRACKS, 0);
        session.track_control = true;
        assert_ne!(commands(&session) & media_command::EDIT_TRACKS, 0);
        let mut reported = tracks.clone();
        reported[0].track_content_id = Some("http://localhost/relay".into());
        assert!(session.report_tracks(reported, vec![11, 9]));
        for ids in [vec![9, 10], vec![11, 11], vec![55]] {
            let edit = serde_json::from_value(
                json!({"requestId":1,"mediaSessionId":1,"activeTrackIds":ids}),
            )
            .unwrap();
            assert!(session.edit_tracks(edit).is_none());
            assert_eq!(session.active_track_ids, [11, 9]);
        }
        let edit =
            serde_json::from_value(json!({"requestId":2,"mediaSessionId":1,"language":"EN"}))
                .unwrap();
        session.edit_tracks(edit).unwrap();
        assert_eq!(session.active_track_ids, [11, 10]);
        assert_eq!(session.current_media.unwrap().tracks, tracks);
    }
}
