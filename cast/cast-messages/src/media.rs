//! Media namespace messages (`urn:x-cast:com.google.cast.media`).
//!
//! Inbound: GET_STATUS, LOAD, PLAY, PAUSE, SEEK, STOP, SET_VOLUME, QUEUE_*.
//! Outbound: MEDIA_STATUS, LOAD_FAILED, INVALID_REQUEST, QUEUE_ITEM_IDS.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::common::{IdleReason, MediaInfo, PlayerState, Volume, VolumeUpdate};

/// A selection in CAF's playback switch history.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackChoice {
    /// Unix time in seconds.
    pub timestamp: f64,
    /// Whether adaptive selection initiated the switch.
    pub from_adaptation: bool,
    #[serde(rename = "type")]
    pub kind: TrackChoiceType,
    /// Combined bitrate in bits per second, null for text.
    pub bandwidth: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrackChoiceType {
    Variant,
    Text,
}

/// Player measurements for CAF PlayerManager.getStats(), separate from MEDIA_STATUS.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PlaybackMetrics {
    /// Estimated available bandwidth in bits per second.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimated_bandwidth: Option<f64>,
    /// Current stream bitrate in bits per second.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_bandwidth: Option<f64>,
    /// Seconds from player load to loaded data.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load_latency: Option<f64>,
    /// Seconds spent obtaining the manifest.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest_time_seconds: Option<f64>,
    /// Seconds behind the live edge.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub live_latency: Option<f64>,
    /// Seconds spent on license requests.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub license_time: Option<f64>,
    /// Seconds to download and install the first DRM key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drm_time_seconds: Option<f64>,
    /// Longest segment duration in seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_segment_duration: Option<f64>,
    /// Playback gaps jumped during this load.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gaps_jumped: Option<u64>,
    /// Playback stalls during this load.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stalls_detected: Option<u64>,
    /// Latest choices in chronological order. Omit when unchanged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub switch_history: Option<Vec<TrackChoice>>,
}

/// `MediaStatus.supportedMediaCommands` bitmask values. LOAD/PLAY/STOP/
/// GET_STATUS are always implicitly supported and never appear in the mask.
pub mod media_command {
    /// Pause is supported.
    pub const PAUSE: i64 = 1;
    /// Seek is supported.
    pub const SEEK: i64 = 2;
    pub const SKIP_AD: i64 = 512;
    /// Stream volume change is supported.
    pub const STREAM_VOLUME: i64 = 4;
    /// Stream mute is supported.
    pub const STREAM_MUTE: i64 = 8;
    pub const QUEUE_NEXT: i64 = 1 << 6;
    pub const QUEUE_PREVIOUS: i64 = 1 << 7;
    pub const QUEUE_SHUFFLE: i64 = 1 << 8;
    pub const QUEUE_REPEAT_ALL: i64 = 1 << 10;
    pub const QUEUE_REPEAT_ONE: i64 = 1 << 11;
    pub const EDIT_TRACKS: i64 = 1 << 12;
    pub const PLAYBACK_RATE: i64 = 1 << 13;
    pub const STREAM_TRANSFER: i64 = 1 << 18;

    /// Commands offered while IDLE (no PAUSE — nothing to pause).
    pub const IDLE: i64 = SEEK | STREAM_VOLUME;
    /// Commands offered during active playback.
    pub const ACTIVE: i64 = PAUSE | SEEK | STREAM_VOLUME | STREAM_MUTE;
}

/// Queue repeat mode in MEDIA_STATUS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RepeatMode {
    /// No repeat.
    #[serde(rename = "REPEAT_OFF")]
    RepeatOff,
    /// Repeat the whole queue.
    #[serde(rename = "REPEAT_ALL")]
    RepeatAll,
    /// Repeat the current item.
    #[serde(rename = "REPEAT_SINGLE")]
    RepeatSingle,
    /// Repeat all and shuffle.
    #[serde(rename = "REPEAT_ALL_AND_SHUFFLE")]
    RepeatAllAndShuffle,
}

fn default_true() -> bool {
    true
}

// --- Inbound (sender -> receiver) -----------------------------------------

/// GET_STATUS request.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaGetStatusRequest {
    /// Bit 0 omits media descriptions, bit 1 omits queue items.
    #[serde(default)]
    pub options: u32,
    /// Request id.
    pub request_id: i64,
    /// Optional media session filter.
    #[serde(default)]
    pub media_session_id: Option<i64>,
}

/// LOAD request (app-facing — resolved by the active app's session).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadRequest {
    pub active_track_ids: Option<Vec<i64>>,
    pub playback_rate: Option<f64>,
    /// Request id.
    pub request_id: i64,
    /// Media descriptor to load.
    #[serde(deserialize_with = "load_media")]
    pub media: MediaInfo,
    /// Whether playback starts automatically.
    #[serde(default = "default_true")]
    pub autoplay: bool,
    /// An omitted position joins live, while explicit zero requests the beginning.
    pub current_time: Option<f64>,
    /// Top-level custom data (distinct from `media.custom_data`).
    #[serde(default)]
    pub custom_data: Option<Value>,
}

fn load_media<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<MediaInfo, D::Error> {
    let media = MediaInfo::deserialize(deserializer)?;
    let identifiers = [
        Some(media.content_id.as_str()),
        media.content_url.as_deref(),
        media.entity.as_deref(),
    ];
    if !identifiers
        .into_iter()
        .flatten()
        .any(|s| !s.trim().is_empty())
    {
        return Err(serde::de::Error::custom("missing media identifier"));
    }
    Ok(media)
}

/// PLAY request.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayRequest {
    /// Request id.
    pub request_id: i64,
    /// Media session id.
    pub media_session_id: i64,
}

/// PLAY_AGAIN can also arrive after a media session has finished.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayAgainRequest {
    pub request_id: i64,
    pub media_session_id: Option<i64>,
}

/// PAUSE request.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PauseRequest {
    /// Request id.
    pub request_id: i64,
    /// Media session id.
    pub media_session_id: i64,
}

/// SEEK request.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeekRequest {
    /// Request id.
    pub request_id: i64,
    /// Media session id.
    pub media_session_id: i64,
    /// Absolute position or offset from current playback in seconds.
    pub current_time: Option<f64>,
    pub relative_time: Option<f64>,
    /// Optional resume state.
    #[serde(default)]
    pub resume_state: Option<String>,
}

/// Media STOP request (distinct from the receiver STOP).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaStopRequest {
    /// Request id.
    pub request_id: i64,
    /// Media session id.
    pub media_session_id: i64,
}

/// Media SET_VOLUME request (partial volume update).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaSetVolumeRequest {
    /// Request id.
    pub request_id: i64,
    /// Media session id.
    pub media_session_id: i64,
    /// Volume fields to apply.
    pub volume: VolumeUpdate,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RateRequest {
    pub request_id: i64,
    pub media_session_id: i64,
    pub playback_rate: Option<f64>,
    pub relative_playback_rate: Option<f64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackRequest {
    pub request_id: i64,
    pub media_session_id: i64,
    pub active_track_ids: Option<Vec<i64>>,
    pub text_track_style: Option<Value>,
    pub enable_text_tracks: Option<bool>,
    pub language: Option<String>,
}

/// Sender-supplied media and per-item playback options. IDs are assigned by the receiver.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueItem {
    #[serde(default)]
    pub item_id: i64,
    #[serde(deserialize_with = "load_media")]
    pub media: MediaInfo,
    #[serde(default = "default_true")]
    pub autoplay: bool,
    /// Preserve the live edge through queue edits, preload and replay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_time: Option<f64>,
    /// Negative disables preload. Preserve the difference between omitted and explicit zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preload_time: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playback_duration: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_track_ids: Option<Vec<i64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_data: Option<Value>,
}

/// Public fields shared between a queue load and its status.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueDescription {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container_metadata: Option<Value>,
}

/// The same item list can arrive via QUEUE_LOAD or LOAD.queueData.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueLoadRequest {
    /// Public queue description, separate from private LOAD parameters.
    #[serde(flatten)]
    pub description: QueueDescription,
    pub shuffle: Option<bool>,
    pub playback_rate: Option<f64>,
    pub request_id: i64,
    pub items: Vec<QueueItem>,
    #[serde(default)]
    pub start_index: usize,
    #[serde(default, alias = "startTime")]
    pub current_time: Option<f64>,
    #[serde(default)]
    pub repeat_mode: Option<RepeatMode>,
    #[serde(default)]
    pub custom_data: Option<Value>,
}

/// Fields shared by queue mutations and lookups. QUEUE_UPDATE items can be partial.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueRequest {
    pub request_id: i64,
    pub media_session_id: i64,
    #[serde(default)]
    pub sequence_number: i64,
    #[serde(default)]
    pub item_ids: Vec<i64>,
    #[serde(default)]
    pub items: Vec<Value>,
    pub current_item_id: Option<i64>,
    pub current_item_index: Option<usize>,
    pub current_time: Option<f64>,
    pub insert_before: Option<i64>,
    pub jump: Option<i64>,
    pub repeat_mode: Option<RepeatMode>,
    pub shuffle: Option<bool>,
    pub item_id: Option<i64>,
    pub next_count: Option<usize>,
    pub prev_count: Option<usize>,
}

/// QUEUE_GET_ITEM_IDS request.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueGetItemIdsRequest {
    /// Request id.
    pub request_id: i64,
    /// Optional media session filter.
    #[serde(default)]
    pub media_session_id: Option<i64>,
}

/// Discriminated union of inbound media namespace requests.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MediaRequest {
    /// GET_STATUS.
    GetStatus(MediaGetStatusRequest),
    /// LOAD.
    Load(Box<LoadRequest>),
    /// PLAY.
    Play(PlayRequest),
    /// Restart the current or recently finished item.
    PlayAgain(PlayAgainRequest),
    /// PAUSE.
    Pause(PauseRequest),
    /// SEEK.
    Seek(SeekRequest),
    SkipAd(PlayRequest),
    /// STOP.
    Stop(MediaStopRequest),
    /// SET_VOLUME.
    SetVolume(MediaSetVolumeRequest),
    SetPlaybackRate(RateRequest),
    EditTracksInfo(TrackRequest),
    EditAudioTracks(TrackRequest),
    /// QUEUE_LOAD.
    QueueLoad(QueueLoadRequest),
    QueueInsert(Box<QueueRequest>),
    QueueUpdate(Box<QueueRequest>),
    QueueRemove(Box<QueueRequest>),
    QueueReorder(Box<QueueRequest>),
    QueueGetItems(Box<QueueRequest>),
    QueueGetItemRange(Box<QueueRequest>),
    QueueNext(Box<QueueRequest>),
    QueuePrev(Box<QueueRequest>),
    QueueShuffle(Box<QueueRequest>),

    /// QUEUE_GET_ITEM_IDS.
    QueueGetItemIds(QueueGetItemIdsRequest),
}

impl MediaRequest {
    /// The request id carried by any variant.
    #[must_use]
    pub fn request_id(&self) -> i64 {
        match self {
            MediaRequest::GetStatus(r) => r.request_id,
            MediaRequest::Load(r) => r.request_id,
            MediaRequest::Play(r) => r.request_id,
            MediaRequest::PlayAgain(r) => r.request_id,
            MediaRequest::Pause(r) => r.request_id,
            MediaRequest::SkipAd(r) => r.request_id,
            MediaRequest::Seek(r) => r.request_id,
            MediaRequest::Stop(r) => r.request_id,
            MediaRequest::SetVolume(r) => r.request_id,
            Self::SetPlaybackRate(r) => r.request_id,
            Self::EditTracksInfo(r) | Self::EditAudioTracks(r) => r.request_id,
            MediaRequest::QueueLoad(r) => r.request_id,
            Self::QueueInsert(r)
            | Self::QueueUpdate(r)
            | Self::QueueRemove(r)
            | Self::QueueReorder(r)
            | Self::QueueGetItems(r)
            | Self::QueueGetItemRange(r)
            | Self::QueueNext(r)
            | Self::QueuePrev(r)
            | Self::QueueShuffle(r) => r.request_id,
            MediaRequest::QueueGetItemIds(r) => r.request_id,
        }
    }
}

// --- Sub-models -----------------------------------------------------------

/// Extended status shown during loading (player_state = "LOADING").
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtendedStatus {
    /// Extended player state (e.g. "LOADING").
    pub player_state: String,
    /// Media being prepared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<MediaInfo>,
    /// Media session id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_session_id: Option<i64>,
}

/// DVR window in seconds on the same timeline as currentTime.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveSeekableRange {
    pub start: f64,
    pub end: f64,
    #[serde(default)]
    pub is_moving_window: bool,
    #[serde(default)]
    pub is_live_done: bool,
}

/// Dynamic range of the current video, independent of display capabilities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HdrType {
    Sdr,
    Hdr,
    Dv,
}

/// Dimensions and dynamic range reported by the active player.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoInformation {
    pub width: u32,
    pub height: u32,
    pub hdr_type: HdrType,
}

/// A single media-session status entry within a MEDIA_STATUS response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub break_status: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_seekable_range: Option<LiveSeekableRange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_info: Option<VideoInformation>,
    /// Media session id.
    pub media_session_id: i64,
    /// Current media (omitted while IDLE).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<MediaInfo>,
    /// Playback state.
    #[serde(default)]
    pub player_state: PlayerState,
    /// Current position in seconds.
    #[serde(default)]
    pub current_time: f64,
    /// Supported command bitmask.
    #[serde(default)]
    pub supported_media_commands: i64,
    /// Current volume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<Volume>,
    /// Idle reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_reason: Option<IdleReason>,
    /// App-specific data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_data: Option<Value>,
    /// Playback rate (1.0 playing, 0.0 otherwise).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playback_rate: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_track_ids: Option<Vec<i64>>,
    /// Current queue item id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_item_id: Option<i64>,
    /// Queue repeat mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_mode: Option<RepeatMode>,
    /// Current receiver-managed queue, in playback order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<QueueItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_data: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loading_item_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preloaded_item_id: Option<i64>,
    /// Extended (loading) status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extended_status: Option<ExtendedStatus>,
}

// --- Outbound (receiver -> sender) ----------------------------------------

/// MEDIA_STATUS response/broadcast.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaStatusResponse {
    #[serde(rename = "type")]
    kind: &'static str,
    /// Request id (0 for broadcasts).
    pub request_id: i64,
    /// Status entries (empty when there is no active media).
    pub status: Vec<MediaStatus>,
}

impl MediaStatusResponse {
    /// Build a MEDIA_STATUS response.
    #[must_use]
    pub fn new(request_id: i64, status: Vec<MediaStatus>) -> Self {
        Self {
            kind: "MEDIA_STATUS",
            request_id,
            status,
        }
    }
}

/// LOAD_FAILED response.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadFailedResponse {
    #[serde(rename = "type")]
    kind: &'static str,
    /// Request id.
    pub request_id: i64,
    /// Failure reason code.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl LoadFailedResponse {
    /// Build a LOAD_FAILED response.
    #[must_use]
    pub fn new(request_id: i64, reason: impl Into<String>) -> Self {
        Self {
            kind: "LOAD_FAILED",
            request_id,
            reason: Some(reason.into()),
        }
    }
}

/// INVALID_REQUEST response for the media namespace.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaInvalidRequestResponse {
    #[serde(rename = "type")]
    kind: &'static str,
    /// Request id.
    pub request_id: i64,
    /// Failure reason.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl MediaInvalidRequestResponse {
    /// Build an INVALID_REQUEST response.
    #[must_use]
    pub fn new(request_id: i64, reason: impl Into<String>) -> Self {
        Self {
            kind: "INVALID_REQUEST",
            request_id,
            reason: Some(reason.into()),
        }
    }
}

/// QUEUE_ITEM_IDS response.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueItemIdsResponse {
    #[serde(rename = "type")]
    kind: &'static str,
    /// Request id.
    pub request_id: i64,
    /// Item ids.
    pub item_ids: Vec<i64>,
    /// Sequence number.
    pub sequence_number: i64,
}

impl QueueItemIdsResponse {
    /// Build a QUEUE_ITEM_IDS response.
    #[must_use]
    pub fn new(request_id: i64, item_ids: Vec<i64>) -> Self {
        Self {
            kind: "QUEUE_ITEM_IDS",
            request_id,
            item_ids,
            sequence_number: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_load_request_via_union() {
        let request: MediaRequest = serde_json::from_value(json!({
            "type": "LOAD",
            "requestId": 8,
            "media": {"contentId": "egWnL16", "contentType": "video/mp4"},
            "autoplay": true,
            "currentTime": 12.5
        }))
        .unwrap();
        match request {
            MediaRequest::Load(load) => {
                assert_eq!(load.request_id, 8);
                assert_eq!(load.media.content_id, "egWnL16");
                assert_eq!(load.current_time, Some(12.5));
                assert!(load.autoplay);
            }
            _ => panic!("expected LOAD"),
        }
    }

    #[test]
    fn load_accepts_distinct_media_identifiers_and_rejects_empty_requests() {
        for media in [
            json!({"contentUrl":"https://example.test/clip.mp4"}),
            json!({"entity":"example:episode:7"}),
            json!({"contentId":"clip", "entity":"example:episode:7", "contentUrl":"https://example.test/clip.mp4"}),
        ] {
            let request = json!({"type":"LOAD", "requestId":7, "media":media});
            let MediaRequest::Load(load) = serde_json::from_value(request).unwrap() else {
                panic!("expected LOAD");
            };
            assert_eq!(
                load.media.content_id,
                media["contentId"].as_str().unwrap_or_default()
            );
            assert_eq!(
                load.media.content_url.as_deref(),
                media["contentUrl"].as_str()
            );
            assert_eq!(load.media.entity.as_deref(), media["entity"].as_str());
        }
        for media in [
            json!({}),
            json!({"contentUrl":"  "}),
            json!({"entity":false}),
        ] {
            let request = json!({"type":"LOAD", "requestId":7, "media":media});
            assert!(serde_json::from_value::<MediaRequest>(request).is_err());
        }
    }

    #[test]
    fn parses_seek_and_reports_request_id() {
        let request: MediaRequest = serde_json::from_value(json!({
            "type": "SEEK", "requestId": 3, "mediaSessionId": 1, "currentTime": 42.0
        }))
        .unwrap();
        assert_eq!(request.request_id(), 3);
        assert!(matches!(request, MediaRequest::Seek(_)));
    }

    #[test]
    fn unknown_media_type_fails_to_parse() {
        let result: Result<MediaRequest, _> =
            serde_json::from_value(json!({"type": "BOGUS", "requestId": 1}));
        assert!(result.is_err());
    }

    #[test]
    fn media_status_serializes_camel_case_and_omits_none() {
        let status = MediaStatus {
            break_status: None,
            live_seekable_range: None,
            video_info: None,
            media_session_id: 2,
            media: None,
            player_state: PlayerState::Playing,
            current_time: 10.0,
            supported_media_commands: media_command::ACTIVE,
            volume: None,
            idle_reason: None,
            custom_data: None,
            playback_rate: Some(1.0),
            active_track_ids: None,
            current_item_id: Some(1),
            repeat_mode: Some(RepeatMode::RepeatOff),
            items: vec![],
            queue_data: None,
            loading_item_id: None,
            preloaded_item_id: None,
            extended_status: None,
        };
        let value = serde_json::to_value(MediaStatusResponse::new(5, vec![status])).unwrap();
        assert_eq!(value["type"], "MEDIA_STATUS");
        assert_eq!(value["requestId"], 5);
        assert_eq!(value["status"][0]["playerState"], "PLAYING");
        assert_eq!(value["status"][0]["supportedMediaCommands"], 15);
        assert_eq!(value["status"][0]["repeatMode"], "REPEAT_OFF");
        assert!(value["status"][0].get("media").is_none());
    }

    #[test]
    fn load_failed_serializes() {
        let value = serde_json::to_value(LoadFailedResponse::new(7, "AUTH_REQUIRED")).unwrap();
        assert_eq!(value["type"], "LOAD_FAILED");
        assert_eq!(value["requestId"], 7);
        assert_eq!(value["reason"], "AUTH_REQUIRED");
    }
}
