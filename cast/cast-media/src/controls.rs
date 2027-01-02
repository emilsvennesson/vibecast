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

// Allow a missing region on either side. Never replace an explicit region
// or script with another. Keep the same ordering as CAF tracks.js.
fn without_region(tag: &str) -> Option<&str> {
    let (base, region) = tag.rsplit_once('-')?;
    let is_region = (region.len() == 2 && region.bytes().all(|b| b.is_ascii_alphabetic()))
        || (region.len() == 3 && region.bytes().all(|b| b.is_ascii_digit()));
    (is_region && !base.is_empty()).then_some(base)
}

fn by_language<'a>(tracks: impl Iterator<Item = &'a Track>, language: &str) -> Option<&'a Track> {
    let base = without_region(language);
    let mut fallback = None;
    for track in tracks {
        let Some(tag) = track.language.as_deref() else {
            continue;
        };
        if tag.eq_ignore_ascii_case(language) {
            return Some(track);
        }
        if fallback.is_none()
            && (base.is_some_and(|b| b.eq_ignore_ascii_case(tag))
                || without_region(tag).is_some_and(|b| b.eq_ignore_ascii_case(language)))
        {
            fallback = Some(track);
        }
    }
    fallback
}

impl MediaSession {
    pub(super) fn supports_rate(&self, rate: f64) -> bool {
        self.playback_rate_range.is_some_and(|[min, max]| {
            rate > 0.0 && (f64::from(min)..=f64::from(max)).contains(&(rate * 100.0))
        })
    }

    pub(super) fn edit_audio_tracks(&mut self, r: TrackRequest) -> Option<()> {
        if !self.track_control {
            return None;
        }
        let tracks = &self.current_media.as_ref()?.tracks;
        let mut audio = tracks.iter().filter(|t| t.kind == TrackType::Audio);
        let selected = if let Some(language) = r.language {
            by_language(audio, &language)?
        } else if let Some(ids) = r.active_track_ids {
            let [id] = ids.as_slice() else { return None };
            audio.find(|t| t.track_id == *id)?
        } else {
            audio
                .clone()
                .find(|t| t.roles.iter().any(|r| r == "main"))
                .or_else(|| audio.next())?
        };
        self.active_track_ids.retain(|id| {
            !tracks
                .iter()
                .any(|t| t.track_id == *id && t.kind == TrackType::Audio)
        });
        self.active_track_ids.push(selected.track_id);
        Some(())
    }

    // Caption IDs are scoped to a queue item. Remember the selection even
    // when it is cleared by the player or a receiver-side track edit.
    pub(super) fn set_track_ids(&mut self, ids: Vec<i64>) {
        if let Some(media) = &self.current_media {
            self.previous_caption = ids
                .iter()
                .chain(&self.active_track_ids)
                .chain(&self.previous_caption)
                .find(|id| {
                    media
                        .tracks
                        .iter()
                        .any(|t| t.kind == TrackType::Text && t.track_id == **id)
                })
                .copied();
        }
        self.active_track_ids = ids;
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
        // A language takes precedence over explicit IDs. Either takes
        // precedence over the enable flag, including an explicit empty list.
        let ids = if r.language.is_some()
            || (r.active_track_ids.is_none() && r.enable_text_tracks.is_some())
        {
            let mut ids = self.active_track_ids.clone();
            let mut text = media.tracks.iter().filter(|t| t.kind == TrackType::Text);
            ids.retain(|id| !text.clone().any(|t| t.track_id == *id));
            if let Some(language) = r.language {
                let track = by_language(text, &language)?;
                ids.push(track.track_id);
            } else if r.enable_text_tracks == Some(true) {
                let track = text
                    .clone()
                    .find(|t| self.active_track_ids.contains(&t.track_id))
                    .or_else(|| {
                        text.clone()
                            .find(|t| Some(t.track_id) == self.previous_caption)
                    })
                    .or_else(|| text.next())?;
                ids.push(track.track_id);
            }
            ids
        } else {
            r.active_track_ids
                .unwrap_or_else(|| self.active_track_ids.clone())
        };
        if !valid_tracks(&media.tracks, &ids) {
            return None;
        }
        if r.text_track_style.is_some() {
            media.text_track_style = r.text_track_style;
        }
        self.set_track_ids(ids);
        Some(())
    }

    /// Atomically apply a receiver edit to the current queue item.
    pub fn update_tracks(
        &mut self,
        item_id: i64,
        added: &[Track],
        ids: Option<Vec<i64>>,
        style: Option<serde_json::Value>,
    ) -> bool {
        if self.loading
            || self.client_break.is_some()
            || !self.track_control
            || self.queue.current.max(1) != item_id
            || style.as_ref().is_some_and(|s| !s.is_object())
            || added.iter().any(|t| {
                t.kind != TrackType::Text
                    || t.track_content_id.is_none()
                    || self
                        .forced_subtitles
                        .iter()
                        .any(|f| f.track_id == t.track_id)
            })
        {
            return false;
        }
        let Some(media) = self.current_media.as_mut() else {
            return false;
        };
        let count = media.tracks.len();
        media.tracks.extend_from_slice(added);
        if !valid_tracks(
            &media.tracks,
            ids.as_deref().unwrap_or(&self.active_track_ids),
        ) {
            media.tracks.truncate(count);
            return false;
        }
        let mut changed = !added.is_empty();
        if style.is_some() {
            changed |= media.text_track_style != style;
            media.text_track_style = style;
        }
        if let Some(ids) = ids {
            changed |= self.active_track_ids != ids;
            self.set_track_ids(ids);
        }
        changed
    }

    /// Include the manifest's forced subtitle for the active audio language
    /// only while the user has no regular captions selected.
    pub fn player_track_ids(&self) -> Vec<i64> {
        let mut ids = self.active_track_ids.clone();
        let Some(media) = &self.current_media else {
            return ids;
        };
        if self.forced_subtitles.is_empty() {
            return ids;
        }
        let mut language = None;
        for track in media.tracks.iter().filter(|t| ids.contains(&t.track_id)) {
            match track.kind {
                TrackType::Text => return ids,
                TrackType::Audio => language = track.language.as_deref(),
                TrackType::Video => {}
            }
        }
        if let Some(lang) = language.filter(|l| !l.is_empty() && !l.eq_ignore_ascii_case("und")) {
            if let Some(forced) = by_language(self.forced_subtitles.iter(), lang) {
                ids.push(forced.track_id);
            }
        }
        ids
    }

    /// Update the selectable in-band track list after the player reads the manifest.
    pub fn report_tracks(&mut self, tracks: Vec<Track>, mut active: Vec<i64>) -> bool {
        if !self.track_control || !valid_tracks(&tracks, &active) {
            return false;
        }
        let Some(media) = self.current_media.as_mut() else {
            return false;
        };
        // A manifest's forced tracks are a decoder choice. Exposing them
        // in the selectable list would let senders enable them as captions.
        let (forced, mut tracks): (Vec<_>, Vec<_>) = tracks.into_iter().partition(|t| {
            t.kind == TrackType::Text && t.roles.iter().any(|r| r == "forced-subtitle")
        });
        active.retain(|id| !forced.iter().any(|t| t.track_id == *id));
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
        if media.tracks == tracks
            && self.active_track_ids == active
            && self.forced_subtitles == forced
        {
            return false;
        }
        self.forced_subtitles = forced;
        media.tracks = tracks;
        self.set_track_ids(active);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{media_command, PlayerState, Volume};
    use serde_json::json;

    #[test]
    fn exact_language_wins_and_explicit_regions_and_scripts_stay_distinct() {
        let tracks: Vec<Track> = serde_json::from_value(json!([
            {"trackId":1,"type":"TEXT","language":"es-419"},
            {"trackId":2,"type":"TEXT","language":"es"},
            {"trackId":3,"type":"TEXT","language":"zh-Hant-TW"}
        ]))
        .unwrap();
        let select = |tag| by_language(tracks.iter(), tag).map(|t| t.track_id);
        assert_eq!(select("ES"), Some(2));
        assert_eq!(select("es-419"), Some(1));
        assert_eq!(select("es-MX"), Some(2));
        assert_eq!(select("zh-Hant"), Some(3));
        assert_eq!(select("zh-Hans"), None);
        assert_eq!(select("zh-Hant-HK"), None);
    }

    #[test]
    fn forced_tracks_follow_manifest_changes_without_becoming_selectable() {
        let mut session = MediaSession::new(Volume::default());
        session.track_control = true;
        session.current_media = Some(serde_json::from_value(json!({"contentId":"one"})).unwrap());
        let mut tracks: Vec<Track> = serde_json::from_value(json!([
            {"trackId":1,"type":"AUDIO","language":"en-US"},
            {"trackId":2,"type":"TEXT","language":"en-us","roles":["forced-subtitle"]}
        ]))
        .unwrap();
        assert!(session.report_tracks(tracks.clone(), vec![1]));
        assert_eq!(session.player_track_ids(), [1, 2]);
        assert!(!session.report_tracks(tracks.clone(), vec![1, 2]));
        assert_eq!(session.active_track_ids, [1]);
        assert!(!session.update_tracks(1, &[], Some(vec![1, 2]), None));
        assert!(!session.report_tracks(tracks.clone(), vec![1, 3]));
        assert_eq!(session.player_track_ids(), [1, 2]);

        tracks.pop();
        assert!(session.report_tracks(tracks.clone(), vec![1]));
        assert_eq!(session.player_track_ids(), [1]);
        tracks[0].language = Some("und".into());
        tracks.push(
            serde_json::from_value(json!({
                "trackId":2,"type":"TEXT","language":"und","roles":["forced-subtitle"]
            }))
            .unwrap(),
        );
        assert!(session.report_tracks(tracks, vec![1]));
        assert_eq!(session.player_track_ids(), [1]);
    }

    #[test]
    fn receiver_track_edits_reject_stale_items_and_roll_back_invalid_selections() {
        let mut session = MediaSession::new(Volume::default());
        session.track_control = true;
        session.current_media = Some(serde_json::from_value(json!({"contentId":"one"})).unwrap());
        let added: Vec<Track> = serde_json::from_value(json!([{"trackId":3,"type":"TEXT",
            "trackContentId":"https://example.test/test.vtt"}]))
        .unwrap();
        assert!(!session.update_tracks(2, &added, Some(vec![3]), None));
        assert!(!session.update_tracks(1, &added, Some(vec![4]), Some(json!({"fontScale":2}))));
        let media = session.current_media.as_ref().unwrap();
        assert!(media.tracks.is_empty() && media.text_track_style.is_none());
        assert!(session.update_tracks(1, &added, Some(vec![3]), None));
        assert!(!session.update_tracks(1, &added, Some(vec![]), None));
        assert_eq!(session.active_track_ids, [3]);
        assert_eq!(session.current_media.unwrap().tracks, added);
    }

    #[test]
    fn audio_edit_preserves_captions_and_language_overrides_id() {
        let mut session = MediaSession::new(Volume::default());
        session.track_control = true;
        session.current_media = Some(
            serde_json::from_value(json!({"contentId":"one","tracks":[
                {"type":"TEXT","trackId":1,"language":"sv"},
                {"type":"AUDIO","trackId":2,"language":"sv"},
                {"type":"AUDIO","trackId":3,"language":"en","roles":["main"]}
            ]}))
            .unwrap(),
        );
        session.active_track_ids = vec![1, 3];
        let edit = |ids: Vec<i64>, lang: Option<&str>| {
            serde_json::from_value(json!({
            "requestId":1,"mediaSessionId":1,"activeTrackIds":ids,"language":lang}))
            .unwrap()
        };
        session
            .edit_audio_tracks(edit(vec![3], Some("SV")))
            .unwrap();
        assert_eq!(session.active_track_ids, [1, 2]);
        assert!(session.edit_audio_tracks(edit(vec![1], None)).is_none());
        assert!(session.edit_audio_tracks(edit(vec![2, 3], None)).is_none());
        assert_eq!(session.active_track_ids, [1, 2]);
        session
            .edit_audio_tracks(
                serde_json::from_value(json!({"requestId":2,"mediaSessionId":1})).unwrap(),
            )
            .unwrap();
        assert_eq!(session.active_track_ids, [1, 3]);
    }

    #[test]
    fn text_toggle_restores_selection_only_within_the_same_item() {
        let mut session = MediaSession::new(Volume::default());
        session.track_control = true;
        let load =
            serde_json::from_value(json!({"requestId":1,"media":{"contentId":"show","tracks":[
            {"type":"TEXT","trackId":1,"language":"sv"},
            {"type":"TEXT","trackId":2,"language":"en"},
            {"type":"AUDIO","trackId":3,"language":"en"}
        ]},"activeTrackIds":[3,2]}))
            .unwrap();
        let edit = |enabled, language: Option<&str>, ids: Option<Vec<i64>>| {
            serde_json::from_value(json!({"requestId":2,"mediaSessionId":1,
                "enableTextTracks":enabled,"language":language,"activeTrackIds":ids}))
            .unwrap()
        };
        session.begin_item(&load);
        session.edit_tracks(edit(false, None, None)).unwrap();
        assert_eq!(session.active_track_ids, [3]);
        assert!(session
            .edit_tracks(edit(true, Some("zz"), Some(vec![1])))
            .is_none());
        session.edit_tracks(edit(true, None, None)).unwrap();
        assert_eq!(session.active_track_ids, [3, 2]);
        session
            .edit_tracks(edit(false, Some("SV"), Some(vec![999])))
            .unwrap();
        assert_eq!(session.active_track_ids, [3, 1]);
        session.edit_tracks(edit(true, None, Some(vec![]))).unwrap();
        assert!(session.active_track_ids.is_empty());
        session.edit_tracks(edit(true, None, None)).unwrap();
        assert_eq!(session.active_track_ids, [1]);
        session
            .edit_tracks(edit(false, None, Some(vec![2])))
            .unwrap();
        let mut next = load;
        next.active_track_ids = None;
        session.begin_item(&next);
        session.edit_tracks(edit(true, None, None)).unwrap();
        assert_eq!(session.active_track_ids, [1]);
    }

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
