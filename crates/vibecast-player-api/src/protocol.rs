//! WebSocket wire protocol between the bridge and external players.
//!
//! [`PlayerCommand`] flows bridge → player; [`PlayerReport`] flows player →
//! bridge. Both are `#[serde(tag = "type")]` enums with camelCase field names
//! on the wire.

use std::collections::{BTreeMap, HashMap};

use cast_messages::{
    IdleReason, LiveSeekableRange, MediaImage, PlayerState, StreamType, Track, VideoInformation,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use vibecast_settings::SettingValue;

/// Supported DRM key systems (EME key-system identifiers).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DrmSystem {
    /// Google Widevine.
    #[serde(rename = "com.widevine.alpha")]
    Widevine,
    /// Microsoft PlayReady.
    #[serde(rename = "com.microsoft.playready")]
    PlayReady,
    /// W3C ClearKey.
    #[serde(rename = "org.w3.clearkey")]
    ClearKey,
    /// Apple FairPlay Streaming.
    #[serde(rename = "com.apple.fps")]
    FairPlay,
}

/// DRM configuration attached to a stream on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DrmPayload {
    /// Key system.
    pub system: DrmSystem,
    /// License acquisition URL (rewritten to the bridge proxy by the coordinator).
    pub license_url: String,
    /// Extra headers the player should attach to license requests.
    #[serde(default)]
    pub headers: HashMap<String, String>,
}

/// One playable stream candidate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackStreamPayload {
    /// The receiver already fetches and retains a rolling window of segments.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub receiver_buffered: bool,
    /// If present, playback must use these exact player-owned MediaKeys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eme: Option<crate::eme::backend::Attachment>,
    /// Alternative for a failed direct network fetch, scoped to this load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    /// Manifest / media URL.
    pub url: String,
    /// MIME type.
    pub content_type: String,
    /// DRM configuration, if the stream is protected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drm: Option<DrmPayload>,
    /// HTTP headers the player must send on the stream's media (segment)
    /// requests. The manifest is fetched through the proxy, which applies them.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub headers: HashMap<String, String>,
}

/// Media description carried by a `load` command.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackMediaPayload {
    /// This queue item can run to its natural end on the player's audio timeline.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gapless: bool,
    /// Only a promoted preload carries the corresponding token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preload_id: Option<std::num::NonZeroU64>,
    #[serde(default = "normal_rate")]
    pub playback_rate: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tracks: Vec<Track>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_track_ids: Option<Vec<i64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_track_style: Option<Value>,
    /// Echo in player reports to discard events from a previous queue item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_id: Option<i64>,
    /// Stream candidates in preference order.
    #[serde(default)]
    pub streams: Vec<PlaybackStreamPayload>,
    /// On-demand vs live.
    pub stream_type: StreamType,
    /// Display title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Display subtitle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    /// Poster / artwork images.
    #[serde(default)]
    pub images: Vec<MediaImage>,
    /// Duration in seconds, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    /// Whether playback starts automatically.
    #[serde(default = "default_true")]
    pub autoplay: bool,
    /// Resume position in seconds.
    #[serde(default)]
    pub start_time: f64,
    /// For live streams, distinguish joining live from seeking to zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_at_live_edge: Option<bool>,
    /// App-specific opaque data.
    #[serde(default = "empty_object")]
    pub custom_data: Value,
}

impl Default for PlaybackMediaPayload {
    fn default() -> Self {
        Self {
            playback_rate: 1.0,
            gapless: false,
            preload_id: None,
            tracks: Vec::new(),
            active_track_ids: None,
            text_track_style: None,
            load_id: None,
            streams: Vec::new(),
            stream_type: StreamType::default(),
            title: None,
            subtitle: None,
            images: Vec::new(),
            duration: None,
            autoplay: true,
            start_time: 0.0,
            start_at_live_edge: None,
            custom_data: empty_object(),
        }
    }
}

fn normal_rate() -> f64 {
    1.0
}

fn default_true() -> bool {
    true
}

fn empty_object() -> Value {
    Value::Object(Map::new())
}

/// A command sent from the bridge to players.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(
    tag = "type",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum PlayerCommand {
    /// Speculative adaptive stream. Omitting media cancels this preparation.
    Preload {
        session_id: String,
        preload_id: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        media: Option<Box<PlaybackMediaPayload>>,
    },
    /// Load and prepare media.
    Load {
        /// Owning session id.
        session_id: String,
        /// Media to load.
        media: PlaybackMediaPayload,
    },
    /// Replace the display metadata of the current load without changing playback.
    Metadata {
        /// Owning session id.
        session_id: String,
        /// Display title.
        title: Option<String>,
        /// Display subtitle.
        subtitle: Option<String>,
        /// Poster / artwork images.
        images: Vec<MediaImage>,
    },
    /// Update speed without restarting playback.
    Rate {
        session_id: String,
        playback_rate: f64,
    },
    /// Select audio and subtitle tracks on the active item.
    Tracks {
        session_id: String,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        added_tracks: Vec<Track>,
        active_track_ids: Vec<i64>,
        text_track_style: Option<Value>,
    },
    /// Resume playback.
    Play {
        /// Owning session id.
        session_id: String,
    },
    /// Pause playback.
    Pause {
        /// Owning session id.
        session_id: String,
    },
    /// Seek to a position (seconds).
    Seek {
        /// Owning session id.
        session_id: String,
        /// Target seconds in the same clock as the player's state reports.
        position: f64,
    },
    /// Stop playback and tear down.
    Stop {
        /// Owning session id.
        session_id: String,
    },
    /// Update player volume.
    Volume {
        /// Owning session id.
        session_id: String,
        /// Level in `[0.0, 1.0]`.
        level: f64,
        /// Mute state.
        muted: bool,
    },
}

impl PlayerCommand {
    /// The session this command targets.
    #[must_use]
    pub fn session_id(&self) -> &str {
        match self {
            PlayerCommand::Preload { session_id, .. }
            | PlayerCommand::Load { session_id, .. }
            | PlayerCommand::Metadata { session_id, .. }
            | PlayerCommand::Rate { session_id, .. }
            | PlayerCommand::Tracks { session_id, .. }
            | PlayerCommand::Play { session_id }
            | PlayerCommand::Pause { session_id }
            | PlayerCommand::Seek { session_id, .. }
            | PlayerCommand::Stop { session_id }
            | PlayerCommand::Volume { session_id, .. } => session_id,
        }
    }
}

/// Absolute frame counters since the current player load started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoQuality {
    pub total_video_frames: u32,
    pub dropped_video_frames: u32,
    pub corrupted_video_frames: Option<u32>,
}

/// A report sent from the primary player back to the bridge.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum PlayerReport {
    /// Player state update.
    State {
        /// Owning session id.
        session_id: String,
        #[serde(default)]
        load_id: Option<i64>,
        /// Current playback state.
        player_state: PlayerState,
        /// Current position in seconds.
        #[serde(default)]
        current_time: f64,
        /// Use seconds from the playlist start for currentTime, bufferedUntil
        /// and seek commands. Live seekable bounds remain presentation times.
        #[serde(default)]
        window_relative: bool,
        /// Total duration in seconds, if known.
        #[serde(default)]
        duration: Option<f64>,
        /// Reason for entering IDLE, if applicable.
        #[serde(default)]
        idle_reason: Option<IdleReason>,
        #[serde(default)]
        live_seekable_range: Option<LiveSeekableRange>,
        /// Current decoded video. Omit for audio or unknown dimensions.
        #[serde(default)]
        video_info: Option<VideoInformation>,
        #[serde(default)]
        video_quality: Option<VideoQuality>,
        /// Optional measurements for this physical load.
        #[serde(default)]
        metrics: Option<Box<cast_messages::PlaybackMetrics>>,
        /// End of the continuous buffer containing the playback position.
        #[serde(default)]
        buffered_until: Option<f64>,
        #[serde(default)]
        playback_rate_range: Option<[u16; 2]>,
    },
    /// Actual tracks discovered by the player after loading the stream.
    Tracks {
        session_id: String,
        load_id: i64,
        tracks: Vec<Track>,
        active_track_ids: Vec<i64>,
    },
    /// Player error.
    Error {
        /// Owning session id.
        session_id: String,
        #[serde(default)]
        load_id: Option<i64>,
        /// Error code.
        code: String,
        /// Human-readable message.
        message: String,
    },
}

impl PlayerReport {
    pub fn load_id(&self) -> Option<i64> {
        match self {
            Self::Tracks { load_id, .. } => Some(*load_id),
            Self::State { load_id, .. } | Self::Error { load_id, .. } => *load_id,
        }
    }

    /// The session this report concerns.
    #[must_use]
    pub fn session_id(&self) -> &str {
        match self {
            PlayerReport::Tracks { session_id, .. }
            | PlayerReport::State { session_id, .. }
            | PlayerReport::Error { session_id, .. } => session_id,
        }
    }
}

/// Player identity and capabilities supplied by the mandatory registration frame.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerRegistration {
    pub player_id: String,
    pub name: String,
    #[serde(default)]
    pub capabilities: PlayerCapabilitiesPayload,
}

/// One clear MP4 MediaCapabilities prediction at a specific operating point.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoDecodingPayload {
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub framerate: u32,
    pub bitrate: u32,
    pub supported: bool,
    pub smooth: bool,
    pub power_efficient: bool,
}

/// Complete capability profile sent by a player.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PlayerCapabilitiesPayload {
    pub preload: bool,
    pub gapless_audio: bool,
    pub playback_rate_range: Option<[u16; 2]>,
    pub track_control: bool,
    pub platform: Option<String>,
    pub drm: Vec<DrmCapabilityPayload>,
    pub eme_profiles: Vec<crate::eme::Profile>,
    /// Highest AVC level_idc, for example 41 for level 4.1.
    pub max_avc_level_idc: Option<u8>,
    /// Highest HEVC general_level_idc, for example 153 for level 5.1.
    pub max_hevc_level_idc: Option<u8>,
    /// Highest VP9 vpcC level, for example 41 for level 4.1.
    pub max_vp9_level: Option<u8>,
    /// Highest AV1 seq_level_idx_0, for example 9 for level 4.1.
    pub max_av1_level_idx: Option<u8>,
    pub video_codecs: Vec<String>,
    pub audio_codecs: Vec<String>,
    pub max_resolution: Option<ResolutionPayload>,
    pub hdr_formats: Vec<String>,
    /// Codec sample entries supported for each measured HDR format.
    pub hdr_video_codecs: BTreeMap<String, Vec<String>>,
    pub frame_rates: Vec<u32>,
    pub video_decoding: Vec<VideoDecodingPayload>,
    pub subtitle_formats: Vec<String>,
    pub hdcp_level: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DrmCapabilityPayload {
    pub system: String,
    #[serde(default)]
    pub security_level: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct ResolutionPayload {
    pub width: u32,
    pub height: u32,
}

/// One app setting as rendered by generic player clients.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingPayload {
    pub key: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub kind: String,
    pub default: SettingValue,
    pub value: SettingValue,
    pub writable: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<SettingOptionPayload>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingOptionPayload {
    pub value: String,
    pub label: String,
}

/// Effective settings for one app and player.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettingsPayload {
    pub app_key: String,
    pub display_name: String,
    pub revision: u64,
    pub settings: Vec<SettingPayload>,
}

/// Every frame accepted from a connected player.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum ClientMessage {
    #[serde(rename = "register")]
    Register { player: PlayerRegistration },
    #[serde(rename = "display")]
    Display(cast_messages::DisplayState),
    #[serde(rename = "emeReply")]
    EmeReply {
        document_id: String,
        reply: crate::eme::backend::Reply,
    },
    #[serde(rename = "state")]
    State {
        session_id: String,
        #[serde(default)]
        load_id: Option<i64>,
        player_state: PlayerState,
        #[serde(default)]
        current_time: f64,
        /// Use seconds from the playlist start for currentTime, bufferedUntil
        /// and seek commands. Live seekable bounds remain presentation times.
        #[serde(default)]
        window_relative: bool,
        #[serde(default)]
        duration: Option<f64>,
        #[serde(default)]
        idle_reason: Option<IdleReason>,
        #[serde(default)]
        live_seekable_range: Option<LiveSeekableRange>,
        /// Current decoded video. Omit for audio or unknown dimensions.
        #[serde(default)]
        video_info: Option<VideoInformation>,
        #[serde(default)]
        video_quality: Option<VideoQuality>,
        /// Optional measurements for this physical load.
        #[serde(default)]
        metrics: Option<Box<cast_messages::PlaybackMetrics>>,
        /// End of the continuous buffer containing the playback position.
        #[serde(default)]
        buffered_until: Option<f64>,
        #[serde(default)]
        playback_rate_range: Option<[u16; 2]>,
    },
    #[serde(rename = "tracks")]
    Tracks {
        session_id: String,
        load_id: i64,
        tracks: Vec<Track>,
        active_track_ids: Vec<i64>,
    },
    #[serde(rename = "error")]
    Error {
        session_id: String,
        #[serde(default)]
        load_id: Option<i64>,
        code: String,
        message: String,
    },
    #[serde(rename = "settingsUpdate")]
    SettingsUpdate {
        request_id: String,
        app_key: String,
        expected_revision: u64,
        changes: BTreeMap<String, Option<SettingValue>>,
    },
}

impl ClientMessage {
    pub fn into_report(self) -> Option<PlayerReport> {
        match self {
            Self::State {
                session_id,
                load_id,
                player_state,
                current_time,
                window_relative,
                duration,
                idle_reason,
                live_seekable_range,
                video_info,
                video_quality,
                metrics,
                buffered_until,
                playback_rate_range,
            } => Some(PlayerReport::State {
                session_id,
                load_id,
                player_state,
                current_time,
                window_relative,
                duration,
                idle_reason,
                live_seekable_range,
                video_info,
                video_quality,
                metrics,
                buffered_until,
                playback_rate_range,
            }),
            Self::Error {
                session_id,
                load_id,
                code,
                message,
            } => Some(PlayerReport::Error {
                session_id,
                load_id,
                code,
                message,
            }),
            Self::Tracks {
                session_id,
                load_id,
                tracks,
                active_track_ids,
            } => Some(PlayerReport::Tracks {
                session_id,
                load_id,
                tracks,
                active_track_ids,
            }),
            Self::Display(_)
            | Self::Register { .. }
            | Self::SettingsUpdate { .. }
            | Self::EmeReply { .. } => None,
        }
    }
}

/// Every frame sent from the server to a player.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum ServerMessage {
    Playback(PlayerCommand),
    SettingsSnapshot(SettingsSnapshotMessage),
    SettingsUpdateResult(SettingsUpdateResultMessage),
}

impl From<PlayerCommand> for ServerMessage {
    fn from(command: PlayerCommand) -> Self {
        Self::Playback(command)
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsSnapshotMessage {
    #[serde(rename = "type")]
    message_type: &'static str,
    pub apps: Vec<AppSettingsPayload>,
}

impl SettingsSnapshotMessage {
    pub fn new(apps: Vec<AppSettingsPayload>) -> Self {
        Self {
            message_type: "settingsSnapshot",
            apps,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsUpdateResultMessage {
    #[serde(rename = "type")]
    message_type: &'static str,
    pub request_id: String,
    pub status: SettingsUpdateStatus,
    pub app: AppSettingsPayload,
}

impl SettingsUpdateResultMessage {
    pub fn new(request_id: String, status: SettingsUpdateStatus, app: AppSettingsPayload) -> Self {
        Self {
            message_type: "settingsUpdateResult",
            request_id,
            status,
            app,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SettingsUpdateStatus {
    Applied,
    Conflict,
    Rejected,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn load_command_serializes_camel_case_with_type_tag() {
        let command = PlayerCommand::Load {
            session_id: "s1".into(),
            media: PlaybackMediaPayload {
                streams: vec![PlaybackStreamPayload {
                    receiver_buffered: false,
                    eme: None,
                    relay_url: None,
                    url: "https://example.com/manifest.mpd".into(),
                    content_type: "application/dash+xml".into(),
                    drm: None,
                    headers: HashMap::new(),
                }],
                stream_type: StreamType::Buffered,
                ..Default::default()
            },
        };
        let value = serde_json::to_value(&command).unwrap();
        assert_eq!(value["type"], "load");
        assert_eq!(value["sessionId"], "s1");
        assert_eq!(value["media"]["streamType"], "BUFFERED");
        assert_eq!(
            value["media"]["streams"][0]["url"],
            "https://example.com/manifest.mpd"
        );
        assert_eq!(value["media"]["autoplay"], true);
        assert_eq!(value["media"]["startTime"], 0.0);
        // Omit optional stream fields for ordinary playback.
        assert!(value["media"]["streams"][0]
            .get("receiverBuffered")
            .is_none());
        assert!(value["media"]["streams"][0].get("drm").is_none());
        assert!(value["media"]["streams"][0].get("headers").is_none());
    }

    #[test]
    fn stream_headers_are_serialized_for_players() {
        let stream = PlaybackStreamPayload {
            receiver_buffered: false,
            eme: None,
            relay_url: None,
            url: "https://example.com/manifest.mpd".into(),
            content_type: "application/dash+xml".into(),
            drm: None,
            headers: HashMap::from([("User-Agent".to_string(), "Agent/1".to_string())]),
        };
        let value = serde_json::to_value(&stream).unwrap();
        assert_eq!(value["headers"], json!({"User-Agent": "Agent/1"}));
    }

    #[test]
    fn drm_payload_uses_key_system_identifiers() {
        let value = serde_json::to_value(DrmPayload {
            system: DrmSystem::Widevine,
            license_url: "https://lic".into(),
            headers: HashMap::new(),
        })
        .unwrap();
        assert_eq!(value["system"], "com.widevine.alpha");
        assert_eq!(value["licenseUrl"], "https://lic");
    }

    #[test]
    fn state_report_parses_camel_case() {
        let report: PlayerReport = serde_json::from_value(json!({
            "type": "state",
            "sessionId": "s1",
            "playerState": "PLAYING",
            "currentTime": 21.5
        }))
        .unwrap();
        match report {
            PlayerReport::State {
                session_id,
                player_state,
                current_time,
                ..
            } => {
                assert_eq!(session_id, "s1");
                assert_eq!(player_state, PlayerState::Playing);
                assert_eq!(current_time, 21.5);
            }
            _ => panic!("expected state report"),
        }
    }

    #[test]
    fn error_report_parses() {
        let report: PlayerReport = serde_json::from_value(json!({
            "type": "error",
            "sessionId": "s1",
            "code": "LOAD_FAILED",
            "message": "boom"
        }))
        .unwrap();
        assert!(matches!(report, PlayerReport::Error { .. }));
        assert_eq!(report.session_id(), "s1");
    }

    #[test]
    fn display_snapshots_distinguish_unknown_input_from_standby() {
        for (frame, visible, standby) in [
            (json!({"type":"display"}), None, None),
            (
                json!({"type":"display","activeInput":true}),
                Some(true),
                None,
            ),
            (json!({"type":"display","standby":false}), None, Some(false)),
            (
                json!({"type":"display","standby":true}),
                Some(false),
                Some(true),
            ),
            (
                json!({"type":"display","standby":true,"activeInput":true}),
                Some(false),
                Some(true),
            ),
        ] {
            let ClientMessage::Display(display) = serde_json::from_value(frame).unwrap() else {
                panic!("expected display snapshot");
            };
            assert_eq!(display.visible(), visible);
            assert_eq!(display.standby, standby);
        }
    }

    #[test]
    fn registration_uses_nested_player_envelope() {
        let message: ClientMessage = serde_json::from_value(json!({
            "type": "register",
            "player": {
                "playerId": "p1",
                "name": "Kodi",
                "capabilities": { "videoCodecs": ["h264"] }
            }
        }))
        .unwrap();
        let ClientMessage::Register { player } = message else {
            panic!("expected registration");
        };
        assert_eq!(player.player_id, "p1");
        assert_eq!(player.capabilities.video_codecs, ["h264"]);
    }

    #[test]
    fn settings_update_supports_set_and_reset() {
        let message: ClientMessage = serde_json::from_value(json!({
            "type": "settingsUpdate",
            "requestId": "r1",
            "appKey": "youtube",
            "expectedRevision": 2,
            "changes": { "codec": "vp9", "other": null }
        }))
        .unwrap();
        let ClientMessage::SettingsUpdate { changes, .. } = message else {
            panic!("expected settings update");
        };
        assert_eq!(changes["codec"], Some(SettingValue::String("vp9".into())));
        assert_eq!(changes["other"], None);
    }
}
