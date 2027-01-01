//! Optional media commands and Cast playback status, independent of the player.
#![forbid(unsafe_code)]
use cast_receiver::{messages::*, namespace::MEDIA, Channel, Sender};
use serde_json::Value;
const LOADING_PLAYER_STATE: &str = "LOADING";

// The tagged MediaRequest enum loses nested error paths. Diagnose only failed
// LOADs against the concrete type. Never log wire values or serde error text.
fn invalid_load_field(data: &Value) -> (String, &'static str) {
    use serde_path_to_error::Segment;
    let Err(error) = serde_path_to_error::deserialize::<_, LoadRequest>(data) else {
        return ("request".into(), "unknown");
    };
    let mut field = String::new();
    let mut value = data;
    for segment in error.path() {
        match segment {
            Segment::Map { key } => {
                if !field.is_empty() {
                    field.push('.');
                }
                field.push_str(key);
                value = &value[key];
            }
            Segment::Seq { index } => value = &value[*index],
            // Enum variants can come from sender values. Never include them.
            _ => break,
        }
    }
    let kind = match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => {
            return match field.as_str() {
                "" if value.get("requestId").is_none() => ("requestId".into(), "missing"),
                "" if value.get("media").is_none() => ("media".into(), "missing"),
                "media" => ("media.contentId/contentUrl/entity".into(), "missing"),
                "media.metadata.images" if value.get("url").is_none() => {
                    ("media.metadata.images.url".into(), "missing")
                }
                _ => (field, "object"),
            }
        }
    };
    (field, kind)
}

/// Serialized playback state for one app session.
pub struct MediaSession {
    pub media_session_id: i64,
    pub player_state: PlayerState,
    pub current_time: f64,
    pub idle_reason: Option<IdleReason>,
    pub current_media: Option<MediaInfo>,
    pub volume: Volume,
}

impl MediaSession {
    pub fn new(volume: Volume) -> Self {
        Self {
            media_session_id: 1,
            player_state: PlayerState::Idle,
            current_time: 0.0,
            idle_reason: None,
            current_media: None,
            volume,
        }
    }

    /// Transition to a terminal IDLE state.
    pub fn set_idle(&mut self, idle_reason: Option<IdleReason>) {
        self.player_state = PlayerState::Idle;
        self.current_time = 0.0;
        self.idle_reason = idle_reason;
    }

    /// Clear the current media descriptors.
    pub fn clear_media(&mut self) {
        self.current_media = None;
    }

    /// Build the current MEDIA_STATUS response (empty status when idle with no
    /// media and no idle reason).
    pub fn status_response(&self, request_id: i64) -> MediaStatusResponse {
        MediaStatusResponse::new(
            request_id,
            self.media_status()
                .map(|status| vec![status])
                .unwrap_or_default(),
        )
    }

    fn media_status(&self) -> Option<MediaStatus> {
        if self.current_media.is_none() && self.idle_reason.is_none() {
            return None;
        }
        let is_idle = self.player_state == PlayerState::Idle;
        let is_active = matches!(
            self.player_state,
            PlayerState::Playing | PlayerState::Paused | PlayerState::Buffering
        );
        let commands = if is_active {
            media_command::ACTIVE
        } else {
            media_command::IDLE
        };
        let playback_rate = if self.player_state == PlayerState::Playing {
            1.0
        } else {
            0.0
        };
        Some(MediaStatus {
            media_session_id: self.media_session_id,
            media: if is_idle {
                None
            } else {
                self.current_media.clone()
            },
            player_state: self.player_state,
            current_time: self.current_time,
            supported_media_commands: commands,
            volume: Some(self.volume.clone()),
            idle_reason: self.idle_reason,
            custom_data: None,
            playback_rate: Some(playback_rate),
            current_item_id: Some(1),
            repeat_mode: if is_active {
                Some(RepeatMode::RepeatOff)
            } else {
                None
            },
            extended_status: None,
        })
    }

    /// Build an IDLE + LOADING extended status during media resolution.
    pub fn loading_response(&self, request_id: i64, media: &MediaInfo) -> MediaStatusResponse {
        let status = MediaStatus {
            media_session_id: self.media_session_id,
            media: Some(media.clone()),
            player_state: PlayerState::Idle,
            current_time: 0.0,
            supported_media_commands: media_command::IDLE,
            volume: Some(self.volume.clone()),
            idle_reason: None,
            custom_data: None,
            playback_rate: Some(1.0),
            current_item_id: Some(1),
            repeat_mode: Some(RepeatMode::RepeatOff),
            extended_status: Some(ExtendedStatus {
                player_state: LOADING_PLAYER_STATE.to_string(),
                media: Some(media.clone()),
                media_session_id: Some(self.media_session_id),
            }),
        };
        MediaStatusResponse::new(request_id, vec![status])
    }
}

/// Build a minimal `MediaInfo` from the original LOAD request for the initial
/// LOADING broadcast (before the app resolves streams).
pub fn loading_media_info(request: &LoadRequest) -> MediaInfo {
    let content_type = if request.media.content_type.is_empty() {
        "video/*".to_string()
    } else {
        request.media.content_type.clone()
    };
    MediaInfo {
        content_id: request.media.content_id.clone(),
        entity: request.media.entity.clone(),
        content_type,
        stream_type: StreamType::None,
        metadata: request.media.metadata.clone(),
        duration: Some(0.0),
        custom_data: None,
        content_url: None,
        media_category: Some(MediaCategory::Video),
        start_absolute_time: None,
        is_live_media: None,
    }
}

/// Commands that require action by the host. Protocol queries are answered directly.
pub enum Command {
    Load(Box<LoadRequest>),
    Play(i64),
    Pause(i64),
    Seek(i64, f64),
    Stop(i64),
    Volume(i64),
}

impl MediaSession {
    pub async fn handle(
        &mut self,
        channel: &Channel,
        sender: &Sender,
        data: Value,
    ) -> Option<Command> {
        let request = match serde_json::from_value::<MediaRequest>(data.clone()) {
            Ok(r) => r,
            Err(_) => {
                if data["type"] == "LOAD" {
                    let (field, kind) = invalid_load_field(&data);
                    tracing::warn!(
                        request_id = extract_request_id(&data),
                        field,
                        kind,
                        "invalid media LOAD"
                    );
                }
                let response = MediaInvalidRequestResponse::new(
                    extract_request_id(&data),
                    "Invalid media request",
                );
                let _ = channel.reply(sender, MEDIA, &response).await;
                return None;
            }
        };
        match request {
            MediaRequest::Load(mut load) => {
                tracing::debug!(
                    request_id = load.request_id,
                    has_id = !load.media.content_id.is_empty(),
                    has_url = load.media.content_url.is_some(),
                    has_entity = load.media.entity.is_some(),
                    "accepted media LOAD"
                );
                self.media_session_id += 1;
                // Keep signed URLs out of public content IDs and preserve the
                // original contentUrl and entity for the receiver's interceptor.
                if load.media.content_id.trim().is_empty() {
                    load.media.content_id = format!("load-{}", self.media_session_id);
                }
                self.set_idle(None);
                let info = loading_media_info(&load);
                self.current_media = Some(info.clone());
                let _ = channel
                    .broadcast(MEDIA, &self.loading_response(load.request_id, &info))
                    .await;
                return Some(Command::Load(load));
            }
            MediaRequest::Play(r) => return Some(Command::Play(r.request_id)),
            MediaRequest::Pause(r) => return Some(Command::Pause(r.request_id)),
            MediaRequest::Seek(r) => return Some(Command::Seek(r.request_id, r.current_time)),
            MediaRequest::Stop(r) => return Some(Command::Stop(r.request_id)),
            MediaRequest::SetVolume(r) => {
                self.volume.apply_update(&r.volume);
                let _ = channel
                    .broadcast(MEDIA, &self.status_response(r.request_id))
                    .await;
                return Some(Command::Volume(r.request_id));
            }
            MediaRequest::GetStatus(r) => {
                let _ = channel
                    .reply(sender, MEDIA, &self.status_response(r.request_id))
                    .await;
            }
            MediaRequest::QueueGetItemIds(r) => {
                let ids = if self.current_media.is_some() && self.player_state != PlayerState::Idle
                {
                    vec![self.media_session_id]
                } else {
                    vec![]
                };
                let _ = channel
                    .reply(sender, MEDIA, &QueueItemIdsResponse::new(r.request_id, ids))
                    .await;
            }
            MediaRequest::QueueLoad(r) => {
                let _ = channel
                    .reply(
                        sender,
                        MEDIA,
                        &MediaStatusResponse::new(r.request_id, vec![]),
                    )
                    .await;
            }
        }
        None
    }
    pub fn report(
        &mut self,
        state: PlayerState,
        position: f64,
        duration: Option<f64>,
        reason: Option<IdleReason>,
        request_id: i64,
    ) -> MediaStatusResponse {
        self.player_state = state;
        self.current_time = position;
        self.idle_reason = reason;
        if let (Some(media), Some(duration)) = (&mut self.current_media, duration) {
            media.duration = Some(duration);
        }
        self.status_response(request_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn load_diagnostics_identify_fields_without_sender_values() {
        for (media, field, kind) in [
            (
                json!({"contentType":"video/mp4"}),
                "media.contentId/contentUrl/entity",
                "missing",
            ),
            (
                json!({"contentId":"item","streamType":"private"}),
                "media.streamType",
                "string",
            ),
            (
                json!({"contentId":"item","metadata":{"images":[{"url":"private","width":"private"}]}}),
                "media.metadata.images.width",
                "string",
            ),
            (
                json!({"contentId":"item","metadata":{"images":[{}]}}),
                "media.metadata.images.url",
                "missing",
            ),
        ] {
            let request = json!({"requestId":1,"type":"LOAD","media":media});
            assert_eq!(invalid_load_field(&request), (field.into(), kind));
        }
    }
}
