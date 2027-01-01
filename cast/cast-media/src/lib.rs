//! Optional media commands and Cast playback status, independent of the player.
#![forbid(unsafe_code)]
use cast_receiver::{messages::*, namespace::MEDIA, Channel, Sender};
mod queue;
use queue::{Action, Edit, Queue};
use serde_json::{json, Value};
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
    queue: Queue,
    /// Changes on every physical load, including transitions inside one media session.
    pub generation: i64,
    pub loading: bool,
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
            queue: Queue::default(),
            generation: 0,
            loading: false,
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
        self.queue = Queue::default();
        self.loading = false;
        self.generation += 1;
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
        if self.loading {
            return self
                .current_media
                .as_ref()
                .and_then(|media| self.loading_response(0, media).status.pop());
        }
        if self.current_media.is_none() && self.idle_reason.is_none() {
            return None;
        }
        let is_idle = self.player_state == PlayerState::Idle;
        let is_active = matches!(
            self.player_state,
            PlayerState::Playing | PlayerState::Paused | PlayerState::Buffering
        );
        let commands = if is_active {
            media_command::ACTIVE | self.queue.flags()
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
            current_item_id: (!is_idle).then_some(self.queue.current.max(1)),
            repeat_mode: is_active.then_some(self.queue.repeat),
            items: if is_active {
                self.status_items()
            } else {
                Vec::new()
            },
            queue_data: self.queue_status().filter(|_| is_active),
            loading_item_id: None,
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
            current_item_id: Some(self.queue.current.max(1)),
            repeat_mode: Some(self.queue.repeat),
            items: self.status_items(),
            queue_data: self.queue_status(),
            loading_item_id: Some(self.queue.current.max(1)),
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
    fn status_items(&self) -> Vec<QueueItem> {
        if !self.queue.explicit {
            return Vec::new();
        }
        // Large queues are paged by QUEUE_GET_ITEMS. Avoid repeating a full
        // playlist on every clock tick.
        if self.queue.items.len() > 20 {
            return self.queue.active().cloned().into_iter().collect();
        }
        self.queue.items.clone()
    }

    fn queue_status(&self) -> Option<Value> {
        self.queue
            .explicit
            .then(|| json!({"repeatMode":self.queue.repeat, "sequenceNumber":self.queue.sequence}))
    }

    pub fn begin_app_load(&mut self) {
        self.clear_media();
        self.media_session_id += 1;
        self.idle_reason = None;
    }

    fn begin_item(&mut self, load: &LoadRequest) {
        self.generation += 1;
        self.loading = true;
        self.set_idle(None);
        self.current_media = Some(loading_media_info(load));
    }

    /// Called by the host on natural completion, before reporting terminal IDLE.
    pub fn advance(&mut self) -> Option<Box<LoadRequest>> {
        if self.loading {
            return None;
        }
        let load = self.queue.advance()?;
        self.begin_item(&load);
        Some(Box::new(load))
    }

    /// Absolute end position for a clipped queue item.
    pub fn clip_end(&self) -> Option<f64> {
        let item = self.queue.active()?;
        Some(item.start_time + item.playback_duration?)
    }

    fn queue_load(&mut self, request: QueueLoadRequest) -> Option<Action> {
        let (queue, load) = Queue::from_load(request)?;
        self.queue = queue;
        self.media_session_id += 1;
        Some(Action::Load(Box::new(load)))
    }

    pub async fn handle(
        &mut self,
        channel: &Channel,
        sender: &Sender,
        mut data: Value,
    ) -> Option<Command> {
        let id = extract_request_id(&data);
        let invalid = |reason| MediaInvalidRequestResponse::new(id, reason);
        if data["type"] == "LOAD" && data["queueData"]["items"].is_array() {
            let mut queue = data["queueData"].take();
            queue["type"] = json!("QUEUE_LOAD");
            queue["requestId"] = data["requestId"].take();
            if let Some(time) = data.get("currentTime").filter(|v| v.is_number()) {
                queue.as_object_mut()?.remove("startTime");
                queue["currentTime"] = time.clone();
            }
            if let Some(autoplay) = data.get("autoplay").and_then(Value::as_bool) {
                let index = queue["startIndex"].as_u64().unwrap_or_default() as usize;
                if let Some(item) = queue["items"].get_mut(index).filter(|v| v.is_object()) {
                    item["autoplay"] = json!(autoplay);
                }
            }
            if !data["customData"].is_null() {
                queue["customData"] = data["customData"].take();
            }
            data = queue;
        }
        let request = match serde_json::from_value::<MediaRequest>(data.clone()) {
            Ok(r) => r,
            Err(_) => {
                if data["type"] == "LOAD" {
                    let (field, kind) = invalid_load_field(&data);
                    tracing::warn!(request_id = id, field, kind, "invalid media LOAD");
                }
                let _ = channel
                    .reply(sender, MEDIA, &invalid("INVALID_PARAMETER"))
                    .await;
                return None;
            }
        };
        use MediaRequest as R;
        if !matches!(request, R::Load(_) | R::QueueLoad(_))
            && data["mediaSessionId"]
                .as_i64()
                .is_some_and(|session| session != self.media_session_id)
        {
            let _ = channel
                .reply(sender, MEDIA, &invalid("INVALID_MEDIA_SESSION_ID"))
                .await;
            return None;
        }
        if data["sequenceNumber"]
            .as_i64()
            .is_some_and(|n| n != 0 && n != self.queue.sequence)
        {
            let _ = channel
                .reply(sender, MEDIA, &invalid("INVALID_SEQUENCE_NUMBER"))
                .await;
            return None;
        }
        let mut change = None;
        let action = match request {
            R::Load(mut load) if load.current_time >= 0.0 => {
                tracing::debug!(
                    request_id = id,
                    has_id = !load.media.content_id.is_empty(),
                    has_url = load.media.content_url.is_some(),
                    has_entity = load.media.entity.is_some(),
                    "accepted media LOAD"
                );
                self.media_session_id += 1;
                if load.media.content_id.trim().is_empty() {
                    load.media.content_id = format!("load-{}", self.media_session_id);
                }
                self.queue = Queue::single(&load);
                Some(Action::Load(load))
            }
            R::QueueLoad(r) => self.queue_load(r),
            R::GetStatus(_) => {
                let _ = channel
                    .reply(sender, MEDIA, &self.status_response(id))
                    .await;
                return None;
            }
            R::QueueGetItemIds(_) => {
                let mut ids = QueueItemIdsResponse::new(id, self.queue.ids());
                ids.sequence_number = self.queue.sequence;
                let _ = channel.reply(sender, MEDIA, &ids).await;
                return None;
            }
            R::QueueGetItems(r) | R::QueueGetItemRange(r) => {
                if let Some(mut response) =
                    self.queue.query(&r, data["type"] == "QUEUE_GET_ITEM_RANGE")
                {
                    response["mediaSessionId"] = json!(self.media_session_id);
                    let _ = channel.reply(sender, MEDIA, &response).await;
                    return None;
                }
                None
            }
            _ if self.current_media.is_none() => None,
            R::Play(_) => return Some(Command::Play(id)),
            R::Pause(_) => return Some(Command::Pause(id)),
            R::Seek(r) if r.current_time >= 0.0 => Some(Action::Seek(r.current_time)),
            R::Stop(_) => Some(Action::Stop),
            R::SetVolume(r) => {
                self.volume.apply_update(&r.volume);
                let _ = channel.broadcast(MEDIA, &self.status_response(id)).await;
                return Some(Command::Volume(id));
            }
            R::QueueInsert(mut r)
            | R::QueueRemove(mut r)
            | R::QueueReorder(mut r)
            | R::QueueUpdate(mut r)
            | R::QueueNext(mut r)
            | R::QueuePrev(mut r)
            | R::QueueShuffle(mut r) => {
                let edit = match data["type"].as_str()? {
                    "QUEUE_INSERT" => Edit::Insert,
                    "QUEUE_REMOVE" => Edit::Remove,
                    "QUEUE_REORDER" => Edit::Reorder,
                    "QUEUE_NEXT" => {
                        r.jump = Some(1);
                        Edit::Update
                    }
                    "QUEUE_PREV" => {
                        r.jump = Some(-1);
                        Edit::Update
                    }
                    "QUEUE_SHUFFLE" => {
                        r.shuffle = Some(true);
                        Edit::Update
                    }
                    _ => Edit::Update,
                };
                self.queue.edit(edit, *r).map(|(action, event)| {
                    change = event;
                    action
                })
            }
            _ => None,
        };
        if let Some(mut change) = change {
            change["mediaSessionId"] = json!(self.media_session_id);
            let _ = channel.broadcast(MEDIA, &change).await;
        }
        match action {
            Some(Action::Load(load)) => {
                self.begin_item(&load);
                let _ = channel.broadcast(MEDIA, &self.status_response(id)).await;
                Some(Command::Load(load))
            }
            Some(Action::Stop) => Some(Command::Stop(id)),
            Some(Action::Seek(time)) => Some(Command::Seek(id, time)),
            Some(Action::Status) => {
                let _ = channel.broadcast(MEDIA, &self.status_response(id)).await;
                None
            }
            None => {
                let _ = channel
                    .reply(sender, MEDIA, &invalid("INVALID_PARAMETER"))
                    .await;
                None
            }
        }
    }

    pub fn report(
        &mut self,
        state: PlayerState,
        position: f64,
        duration: Option<f64>,
        reason: Option<IdleReason>,
        request_id: i64,
    ) -> MediaStatusResponse {
        self.loading = false;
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
