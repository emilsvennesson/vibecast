//! Optional media commands and Cast playback status, independent of the player.
#![forbid(unsafe_code)]
use cast_receiver::{messages::*, namespace::MEDIA, Channel, Sender};
mod ads;
pub use ads::{stream_time, ClientBreak};
mod controls;
mod queue;
use queue::{Action, Edit, Queue};
use serde_json::{json, Value};
/// A validated receiver playlist that can be resolved before replacing playback.
pub struct PreparedQueue {
    queue: Queue,
    initial: LoadRequest,
}

impl PreparedQueue {
    /// Receiver providers may assign stable item IDs.
    pub fn from_receiver(request: QueueLoadRequest) -> Option<Self> {
        if request.playback_rate.is_some_and(|rate| rate != 1.0) {
            return None;
        }
        let (queue, initial) = Queue::from_load(request, true)?;
        Some(Self { queue, initial })
    }

    /// The selected item, including the effective start time and track preferences.
    pub fn initial(&self) -> &LoadRequest {
        &self.initial
    }
}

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

type QueueObserver = Box<dyn Fn(i64, &[QueueItem]) + Send + Sync>;

/// Identity of one speculative resolution. Edits invalidate previous results.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PreloadKey {
    generation: i64,
    sequence: i64,
    item_id: i64,
}

/// Serialized playback state for one app session.
pub struct MediaSession {
    pub media_session_id: i64,
    pub player_state: PlayerState,
    /// Physical player clock, including embedded breaks.
    pub current_time: f64,
    pub idle_reason: Option<IdleReason>,
    pub current_media: Option<MediaInfo>,
    pub volume: Volume,
    queue: Queue,
    // Keep only the original item so replay can resolve a fresh stream.
    finished_item: Option<Box<QueueItem>>,
    pub prepared: Option<PreloadKey>,
    pub buffered_until: Option<f64>,
    skipped_until: Option<f64>,
    breaks: ads::BreakPlayback,
    pub client_break: Option<ClientBreak>,
    queue_observer: Option<QueueObserver>,
    /// Allow a receiver-managed queue to supply stable item IDs.
    pub receiver_queue: bool,
    /// Keep long playlists pageable unless the app requests a full list.
    pub limit_queue_status: bool,
    /// Changes on every physical load, including transitions inside one media session.
    pub generation: i64,
    pub loading: bool,
    pending: Option<(Sender, i64)>,
    transfer_owner: Option<(Sender, i64)>,
    pub live_seekable_range: Option<LiveSeekableRange>,
    video_info: Option<(i64, VideoInformation)>,
    pub playback_rate: f64,
    pub playback_rate_range: Option<[u16; 2]>,
    pub track_control: bool,
    pub active_track_ids: Vec<i64>,
    previous_caption: Option<i64>,
    forced_subtitles: Vec<Track>,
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
            finished_item: None,
            prepared: None,
            buffered_until: None,
            skipped_until: None,
            breaks: Default::default(),
            client_break: None,
            queue_observer: None,
            receiver_queue: false,
            limit_queue_status: true,
            generation: 0,
            loading: false,
            pending: None,
            transfer_owner: None,
            live_seekable_range: None,
            video_info: None,
            playback_rate: 1.0,
            playback_rate_range: None,
            track_control: false,
            active_track_ids: Vec::new(),
            previous_caption: None,
            forced_subtitles: Vec::new(),
        }
    }

    /// Deliver full structural changes to the host before sending a size-limited status.
    pub fn observe_queue(&mut self, observer: impl Fn(i64, &[QueueItem]) + Send + Sync + 'static) {
        self.queue_observer = Some(Box::new(observer));
    }

    fn publish_queue(&self) {
        if let Some(observer) = &self.queue_observer {
            observer(self.media_session_id, &self.queue.items);
        }
    }

    /// Transition to a terminal IDLE state.
    pub fn set_idle(&mut self, idle_reason: Option<IdleReason>) {
        self.player_state = PlayerState::Idle;
        self.current_time = 0.0;
        self.breaks = Default::default();
        self.client_break = None;
        self.skipped_until = None;
        self.idle_reason = idle_reason;
    }

    /// Clear the current media descriptors.
    pub fn clear_media(&mut self) {
        self.transfer_owner = None;
        self.finished_item = if self.idle_reason == Some(IdleReason::Finished) {
            self.queue.active().cloned().map(|mut item| {
                item.autoplay = true;
                item.custom_data = item.custom_data.or_else(|| self.queue.custom_data.take());
                Box::new(item)
            })
        } else {
            None
        };
        self.current_media = None;
        self.client_break = None;
        self.live_seekable_range = None;
        self.buffered_until = None;
        self.queue = Queue::default();
        self.active_track_ids.clear();
        self.previous_caption = None;
        self.forced_subtitles.clear();
        self.playback_rate = 1.0;
        self.resolved();
        self.pending = None;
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

    /// Build a sender-specific status without changing the state used for other replies.
    pub fn status_message(
        &self,
        request_id: i64,
        include_media: bool,
        include_items: bool,
        custom_data: Option<Value>,
    ) -> Value {
        let mut response = self.status_response(request_id);
        for status in &mut response.status {
            if !include_items {
                status.items.clear();
            }
            if !include_media {
                status.media = None;
                status.queue_data = None;
                if let Some(extended) = &mut status.extended_status {
                    extended.media = None;
                }
            }
            status.custom_data.clone_from(&custom_data);
        }
        let mut message = json!(response);
        // An outbound summary can omit media, while a QueueItem used to load
        // or insert content always requires it.
        if !include_media {
            if let Some(items) = message
                .pointer_mut("/status/0/items")
                .and_then(Value::as_array_mut)
            {
                for item in items {
                    if let Some(fields) = item.as_object_mut() {
                        fields.remove("media");
                    }
                }
            }
        }
        message
    }

    /// Bind observed video to this physical load, including during ad transitions.
    pub fn set_video_info(&mut self, info: Option<VideoInformation>) {
        self.video_info = info
            .filter(|v| v.width > 0 && v.height > 0)
            .map(|v| (self.generation, v));
    }

    /// Last video observation for the active load, shared by sender and app callbacks.
    pub fn video_info(&self) -> Option<VideoInformation> {
        let (generation, info) = self.video_info?;
        (generation == self.generation && !self.loading && self.player_state != PlayerState::Idle)
            .then_some(info)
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
        let ad = self.active_ad();
        let client = self.client_break.as_ref().filter(|_| is_active);
        let commands = if let Some(clip) = client {
            let mut flags = media_command::ACTIVE & !media_command::SEEK;
            if clip.skippable() {
                flags |= media_command::SKIP_AD;
            }
            flags
        } else if is_active {
            let mut flags = media_command::ACTIVE | self.queue.flags();
            if self.can_transfer() {
                flags |= media_command::STREAM_TRANSFER;
            }
            if self.live_seekable_range.is_some_and(|r| r.start == r.end) {
                flags &= !media_command::SEEK;
            }
            if ad.as_ref().is_some_and(|clip| clip.skip_to.is_some()) {
                flags |= media_command::SKIP_AD;
            }
            if self.playback_rate_range.is_some() {
                flags |= media_command::PLAYBACK_RATE;
            }
            if self.track_control
                && self
                    .current_media
                    .as_ref()
                    .is_some_and(|m| !m.tracks.is_empty())
            {
                flags |= media_command::EDIT_TRACKS;
            }
            flags
        } else {
            media_command::IDLE
        };
        let playback_rate = if self.player_state == PlayerState::Playing {
            self.playback_rate
        } else {
            0.0
        };
        Some(MediaStatus {
            break_status: client
                .map(ClientBreak::status)
                .or_else(|| ad.map(|clip| clip.status)),
            video_info: self.video_info(),
            live_seekable_range: self.live_seekable_range.filter(|_| is_active).map(|range| {
                LiveSeekableRange {
                    start: self.content_time(range.start),
                    end: self.content_time(range.end),
                    ..range
                }
            }),
            media_session_id: self.media_session_id,
            media: if is_idle {
                None
            } else {
                self.current_media.clone()
            },
            player_state: self.player_state,
            current_time: self.content_time(self.current_time),
            supported_media_commands: commands,
            volume: Some(self.volume.clone()),
            idle_reason: self.idle_reason,
            custom_data: None,
            playback_rate: Some(playback_rate),
            active_track_ids: (is_active && self.track_control)
                .then(|| self.active_track_ids.clone()),
            current_item_id: (!is_idle).then_some(self.queue.current.max(1)),
            repeat_mode: is_active.then_some(self.queue.repeat),
            items: if is_active {
                self.status_items()
            } else {
                Vec::new()
            },
            queue_data: self.queue_status().filter(|_| is_active),
            loading_item_id: None,
            preloaded_item_id: self
                .prepared
                .filter(|key| self.preload_target() == Some(*key))
                .map(|key| key.item_id),
            extended_status: None,
        })
    }

    /// Build an IDLE + LOADING extended status during media resolution.
    pub fn loading_response(&self, request_id: i64, media: &MediaInfo) -> MediaStatusResponse {
        let status = MediaStatus {
            break_status: None,
            live_seekable_range: None,
            video_info: None,
            media_session_id: self.media_session_id,
            media: Some(media.clone()),
            player_state: PlayerState::Idle,
            current_time: 0.0,
            supported_media_commands: media_command::IDLE,
            volume: Some(self.volume.clone()),
            idle_reason: None,
            custom_data: None,
            playback_rate: Some(self.playback_rate),
            active_track_ids: self.track_control.then(|| self.active_track_ids.clone()),
            current_item_id: Some(self.queue.current.max(1)),
            repeat_mode: Some(self.queue.repeat),
            items: self.status_items(),
            queue_data: self.queue_status(),
            loading_item_id: Some(self.queue.current.max(1)),
            preloaded_item_id: None,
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
        ads: request.media.ads.clone(),
        content_id: request.media.content_id.clone(),
        entity: request.media.entity.clone(),
        tracks: request.media.tracks.clone(),
        text_track_style: request.media.text_track_style.clone(),
        content_type,
        stream_type: StreamType::None,
        metadata: request.media.metadata.clone(),
        duration: Some(0.0),
        custom_data: None,
        content_url: None,
        media_category: Some(MediaCategory::Video),
        start_absolute_time: request.media.start_absolute_time,
        is_live_media: request.media.is_live_media,
    }
}

/// Commands that require action by the host. Protocol queries are answered directly.
pub enum Command {
    Load(Box<LoadRequest>),
    Play(i64),
    Pause(i64),
    Seek(i64, f64, Option<bool>),
    SkipAd(i64),
    Rate(i64),
    Tracks(i64),
    Stop(i64),
    Volume(i64),
}

impl MediaSession {
    fn status_items(&self) -> Vec<QueueItem> {
        if !self.queue.explicit {
            return self
                .queue
                .active()
                .cloned()
                .map(|mut item| {
                    if let Some(media) = &self.current_media {
                        item.media.clone_from(media);
                    }
                    item
                })
                .into_iter()
                .collect();
        }
        // Large queues are paged by QUEUE_GET_ITEMS. Avoid repeating a full
        // playlist on every clock tick.
        if self.limit_queue_status && self.queue.items.len() > 20 {
            return self.queue.active().cloned().into_iter().collect();
        }
        self.queue.items.clone()
    }

    /// Update the public container without touching the current playback source.
    pub fn set_container_metadata(&mut self, metadata: Option<Value>) {
        self.queue.explicit = true;
        self.queue.description.container_metadata = metadata;
    }

    fn queue_status(&self) -> Option<Value> {
        self.queue.explicit.then(|| {
            let mut data = json!(self.queue.description);
            data["repeatMode"] = json!(self.queue.repeat);
            data["sequenceNumber"] = json!(self.queue.sequence);
            data["shuffle"] = json!(self.queue.shuffled());
            data
        })
    }

    /// Bind private transfer data to the connection that supplied the load.
    pub fn set_transfer_owner(&mut self, sender: Sender) {
        self.transfer_owner = Some((sender, self.media_session_id));
    }

    /// Request IDs can overlap across connections. Zero is unsolicited.
    pub fn has_pending_request(&self, sender: &Sender, id: i64) -> bool {
        id != 0
            && self
                .pending
                .as_ref()
                .is_some_and(|(owner, request)| owner == sender && *request == id)
    }

    /// A reconnect with the same sender ID must not inherit ownership.
    pub fn forget_sender(&mut self, sender: &Sender) {
        if self
            .pending
            .as_ref()
            .is_some_and(|(owner, _)| owner == sender)
        {
            self.pending = None;
        }
        if self
            .transfer_owner
            .as_ref()
            .is_some_and(|(owner, _)| owner == sender)
        {
            self.transfer_owner = None;
        }
    }

    fn can_transfer(&self) -> bool {
        !self.loading
            && self.client_break.is_none()
            && matches!(
                self.player_state,
                PlayerState::Playing | PlayerState::Paused
            )
            && self.current_media.as_ref().is_some_and(|m| {
                m.stream_type != StreamType::Live || self.live_seekable_range.is_some()
            })
            && self
                .transfer_owner
                .as_ref()
                .is_some_and(|(_, id)| *id == self.media_session_id)
    }

    /// Reconstruct a transfer LOAD using the original item and current playback clock.
    /// Only send the result to the requesting sender, never to the entire session.
    pub fn transfer_load(&self, sender: &Sender) -> Option<Value> {
        if !self.can_transfer() || &self.transfer_owner.as_ref()?.0 != sender {
            return None;
        }
        let item = self.queue.active()?;
        let live = self.current_media.as_ref()?.stream_type == StreamType::Live;
        let mut time = self.content_time(self.current_time);
        if live {
            let range = self.live_seekable_range?;
            time = if range.start == range.end {
                0.0
            } else {
                (time - self.content_time(range.end)).min(0.0)
            };
        }
        let mut load = json!({
            "type":"LOAD", "requestId":0, "media":item.media,
            "currentTime":time, "autoplay":self.player_state == PlayerState::Playing,
            "playbackRate":self.playback_rate, "activeTrackIds":self.active_track_ids
        });
        if live {
            load["media"]["streamType"] = json!("LIVE");
        }
        if let Some(custom) = item
            .custom_data
            .as_ref()
            .or(self.queue.custom_data.as_ref())
        {
            load["customData"] = custom.clone();
        }
        if self.queue.explicit {
            let mut queue = json!(self.queue.description);
            let index = self
                .queue
                .items
                .iter()
                .position(|i| i.item_id == item.item_id)?;
            queue["startIndex"] = json!(index);
            queue["startTime"] = json!(time);
            queue["repeatMode"] = json!(self.queue.repeat);
            queue["items"] = json!(self.queue.items);
            queue["items"][index]["media"] = load["media"].clone();
            // Sender-managed item IDs are allocated afresh by the destination.
            if !self.receiver_queue {
                for item in queue["items"].as_array_mut()? {
                    item.as_object_mut()?.remove("itemId");
                }
            }
            load["queueData"] = queue;
        }
        Some(load)
    }

    /// Extract the signed offset from a RESUME_SESSION load before ordinary LOAD validation.
    pub fn take_live_offset(load: &mut Value) -> Option<f64> {
        if load["type"] != "LOAD" || load["media"]["streamType"] != "LIVE" {
            return None;
        }
        let queue = &load["queueData"];
        if let Some(items) = queue["items"].as_array() {
            let index = queue["startIndex"].as_u64().unwrap_or_default() as usize;
            if items.get(index)?["media"]["streamType"] != "LIVE" {
                return None;
            }
        }
        let time = load
            .get("currentTime")
            .unwrap_or(&queue["startTime"])
            .as_f64()?;
        if time > 0. {
            return None;
        }
        load.as_object_mut()?.remove("currentTime");
        if let Some(queue) = load.get_mut("queueData").and_then(Value::as_object_mut) {
            queue.remove("startTime");
        }
        Some(time)
    }

    /// Convert a stored content offset to a seek in the destination stream.
    pub fn live_resume_position(&self, offset: f64) -> Option<f64> {
        let range = self.live_seekable_range?;
        if self.current_media.as_ref()?.stream_type != StreamType::Live || range.start >= range.end
        {
            return None;
        }
        let target = self.stream_time((self.content_time(range.end) + offset).max(0.));
        Some(target.clamp(range.start, range.end))
    }

    /// Keep paged and inline queue metadata consistent with the active media.
    pub fn sync_queue_metadata(&mut self) {
        if let Some(item) = self
            .queue
            .items
            .iter_mut()
            .find(|i| i.item_id == self.queue.current)
        {
            if let Some(info) = &self.current_media {
                item.media.metadata.clone_from(&info.metadata);
                item.media.ads.clone_from(&info.ads);
            }
        }
    }

    pub fn initial_tracks(&self) -> Option<Vec<i64>> {
        self.queue.active()?.active_track_ids.clone()
    }

    /// Notify the originating sender if another load or STOP took its place.
    pub async fn cancel_pending(&mut self, channel: &Channel) {
        if let Some((sender, request)) = self.pending.take() {
            let _ = channel
                .reply(
                    &sender,
                    MEDIA,
                    &json!({
                        "type": "LOAD_CANCELLED", "requestId": request
                    }),
                )
                .await;
        }
    }

    pub fn begin_app_load(&mut self) {
        self.idle_reason = None;
        self.clear_media();
        self.media_session_id += 1;
    }

    /// Install a resolved playlist without creating a pending sender media request.
    pub fn begin_app_queue(&mut self, prepared: PreparedQueue) {
        self.pending = None;
        self.playback_rate = 1.0;
        self.queue = prepared.queue;
        self.media_session_id += 1;
        self.begin_item(&prepared.initial);
        self.publish_queue();
    }

    fn begin_item(&mut self, load: &LoadRequest) {
        self.finished_item = None;
        self.generation += 1;
        self.previous_caption = None;
        self.forced_subtitles.clear();
        self.active_track_ids = load.active_track_ids.clone().unwrap_or_default();
        self.live_seekable_range = None;
        self.buffered_until = None;
        self.loading = true;
        self.set_idle(None);
        self.current_media = Some(loading_media_info(load));
    }

    /// Decide from the playback clock, including clips and repeat wraparound.
    pub fn preload_target(&self) -> Option<PreloadKey> {
        if self.loading || self.player_state == PlayerState::Idle || !self.queue.explicit {
            return None;
        }
        let next = self.queue.next_item()?;
        let lead = next.preload_time.unwrap_or_default();
        if lead < 0.0 || next.item_id == self.queue.current {
            return None;
        }
        let duration = self.current_media.as_ref()?.duration;
        let end = match (self.clip_end(), duration) {
            (Some(clip), Some(d)) if d > 0.0 => clip.min(d),
            (Some(clip), _) => clip,
            (_, d) => d.filter(|d| *d > 0.0)?,
        };
        let end = self.stream_time(end);
        // Use the receiver guide's default window when full buffering isn't observed.
        let ready = if lead > 0.0 {
            self.current_time + lead >= end
        } else {
            self.buffered_until.is_some_and(|t| t >= end - 0.05) || self.current_time + 20.0 >= end
        };
        if !ready {
            return None;
        }
        Some(PreloadKey {
            generation: self.generation,
            sequence: self.queue.sequence,
            item_id: next.item_id,
        })
    }

    /// Build a separate request without advancing the current item.
    pub fn preload_request(&self) -> Option<LoadRequest> {
        self.queue.item_load(self.queue.next_item()?, 0, None)
    }

    /// A prepared item may only transfer to the immediately following load.
    pub fn can_promote(&self, key: PreloadKey) -> bool {
        self.generation == key.generation + 1
            && self.queue.sequence == key.sequence
            && self.queue.current == key.item_id
            && self.prepared == Some(key)
    }

    /// Only delegate a natural, autoplaying transition between distinct items.
    pub fn allows_gapless(&self) -> bool {
        let (Some(current), Some(next)) = (self.queue.active(), self.queue.next_item()) else {
            return false;
        };
        self.queue.explicit
            && self.clip_end().is_none()
            && next.autoplay
            && next.start_time.unwrap_or_default() == 0.0
            && next.preload_time.unwrap_or_default() >= 0.0
            && current
                .media
                .content_url
                .as_ref()
                .unwrap_or(&current.media.content_id)
                != next
                    .media
                    .content_url
                    .as_ref()
                    .unwrap_or(&next.media.content_id)
    }

    /// Anchor and revision for an asynchronous continuation at the end of a queue.
    pub fn queue_tail(&self) -> Option<(i64, i64)> {
        let q = &self.queue;
        (self.receiver_queue
            && !self.loading
            && q.explicit
            && q.repeat == RepeatMode::RepeatOff
            && q.items.last()?.item_id == q.current)
            .then_some((q.current, q.sequence))
    }

    /// Called by the host on natural completion, before reporting terminal IDLE.
    pub fn advance(&mut self) -> Option<Box<LoadRequest>> {
        if self.loading {
            return None;
        }
        let load = self.queue.advance()?;
        self.pending = None;
        self.begin_item(&load);
        Some(Box::new(load))
    }

    /// Absolute end position for a clipped queue item.
    pub fn clip_end(&self) -> Option<f64> {
        let item = self.queue.active()?;
        Some(item.start_time.unwrap_or_default() + item.playback_duration?)
    }

    fn play_again(&mut self, id: i64) -> Option<Action> {
        if self.loading || self.client_break.is_some() {
            return None;
        }
        if self.current_media.is_some() {
            if self.live_seekable_range.is_some_and(|r| r.start == r.end) {
                return None;
            }
            let start = self.queue.active().and_then(|item| item.start_time);
            return Some(Action::Seek(start.unwrap_or_default()));
        }
        let item = self.finished_item.take()?;
        let load = self.queue.item_load(&item, id, None)?;
        self.queue = Queue::single_item(*item, None);
        self.media_session_id += 1;
        Some(Action::Load(Box::new(load)))
    }

    fn queue_load(&mut self, request: QueueLoadRequest) -> Option<Action> {
        let rate = request.playback_rate.unwrap_or(1.0);
        if rate != 1.0 && !self.supports_rate(rate) {
            return None;
        }
        let (queue, mut load) = Queue::from_load(request, self.receiver_queue)?;
        load.playback_rate = Some(rate);
        self.playback_rate = rate;
        self.queue = queue;
        self.media_session_id += 1;
        self.publish_queue();
        Some(Action::Load(Box::new(load)))
    }

    pub async fn handle(
        &mut self,
        channel: &Channel,
        sender: &Sender,
        data: Value,
    ) -> Option<Command> {
        self.handle_with_breaks(channel, sender, data, None).await
    }

    /// Break selection comes from the receiver and is never read from sender JSON.
    pub async fn handle_with_breaks(
        &mut self,
        channel: &Channel,
        sender: &Sender,
        mut data: Value,
        selection: Option<&[String]>,
    ) -> Option<Command> {
        let id = extract_request_id(&data);
        let invalid = |reason| MediaInvalidRequestResponse::new(id, reason);
        if self.has_pending_request(sender, id) {
            let _ = channel
                .reply(sender, MEDIA, &invalid("DUPLICATE_REQUESTID"))
                .await;
            return None;
        }
        if data["type"] == "LOAD" && data["queueData"]["items"].is_array() {
            let mut queue = data["queueData"].take();
            queue["type"] = json!("QUEUE_LOAD");
            queue["requestId"] = data["requestId"].take();
            if let Some(time) = data.get("currentTime").filter(|v| v.is_number()) {
                queue.as_object_mut()?.remove("startTime");
                queue["currentTime"] = time.clone();
            }
            let index = queue["startIndex"].as_u64().unwrap_or_default() as usize;
            if let Some(item) = queue["items"].get_mut(index).filter(|v| v.is_object()) {
                for key in ["autoplay", "activeTrackIds"] {
                    if !data[key].is_null() {
                        item[key] = data[key].take();
                    }
                }
            }
            for key in ["customData", "playbackRate", "sequenceNumber"] {
                if !data[key].is_null() {
                    queue[key] = data[key].take();
                }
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
                    .reply(sender, MEDIA, &invalid("INVALID_PARAMS"))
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
        let mut resume = None;
        let mut change = None;
        let action = match request {
            R::Load(mut load)
                if load.current_time.is_none_or(|time| time >= 0.0)
                    && load
                        .playback_rate
                        .is_none_or(|rate| rate == 1.0 || self.supports_rate(rate))
                    && controls::valid_tracks(
                        &load.media.tracks,
                        load.active_track_ids.as_deref().unwrap_or_default(),
                    ) =>
            {
                self.playback_rate = load.playback_rate.unwrap_or(1.0);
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
            R::GetStatus(r) => {
                let message = self.status_message(id, r.options & 1 == 0, r.options & 2 == 0, None);
                let _ = channel.reply(sender, MEDIA, &message).await;
                return None;
            }
            R::QueueGetItemIds(_) => {
                let mut ids = QueueItemIdsResponse::new(id, self.queue.ids());
                ids.sequence_number = self.queue.sequence;
                let _ = channel.reply(sender, MEDIA, &ids).await;
                return None;
            }
            R::QueueGetItems(r) | R::QueueGetItemRange(r) => {
                let range = data["type"] == "QUEUE_GET_ITEM_RANGE";
                if range && self.receiver_queue && !r.items.is_empty() {
                    let Some(events) = self.queue.extend_range(&r) else {
                        let _ = channel
                            .reply(sender, MEDIA, &invalid("INVALID_PARAMS"))
                            .await;
                        return None;
                    };
                    self.publish_queue();
                    for mut event in events {
                        event["mediaSessionId"] = json!(self.media_session_id);
                        let _ = channel.broadcast(MEDIA, &event).await;
                    }
                    let _ = channel.broadcast(MEDIA, &self.status_response(0)).await;
                }
                if let Some(mut response) = self.queue.query(&r, range) {
                    response["mediaSessionId"] = json!(self.media_session_id);
                    let _ = channel.reply(sender, MEDIA, &response).await;
                    return None;
                }
                None
            }
            R::PlayAgain(_) => {
                resume = Some(true);
                self.play_again(id)
            }
            _ if self.current_media.is_none() => None,
            R::Play(_) => return Some(Command::Play(id)),
            R::Pause(_) => return Some(Command::Pause(id)),
            R::SkipAd(_)
                if self
                    .client_break
                    .as_ref()
                    .is_some_and(ClientBreak::skippable) =>
            {
                return Some(Command::SkipAd(id));
            }
            R::Seek(_) | R::SetPlaybackRate(_) | R::EditTracksInfo(_) | R::EditAudioTracks(_)
                if self.client_break.is_some() =>
            {
                None
            }
            R::SkipAd(_) => {
                if let Some(end) = self.skip_target() {
                    return Some(Command::Seek(id, end, None));
                }
                None
            }
            R::Seek(_) if self.live_seekable_range.is_some_and(|r| r.start == r.end) => None,
            R::Seek(r) => {
                let position = r
                    .relative_time
                    .map(|t| (self.content_time(self.current_time) + t).max(0.0))
                    .or(r.current_time);
                let state = match r.resume_state.as_deref() {
                    Some("PLAYBACK_START") => Some(Some(true)),
                    Some("PLAYBACK_PAUSE") => Some(Some(false)),
                    None => Some(None),
                    _ => None,
                };
                state.zip(position).and_then(|(play, t)| {
                    resume = play;
                    if !t.is_finite() || t < 0.0 {
                        return None;
                    }
                    Some(Action::Seek(t))
                })
            }
            R::SetPlaybackRate(r) => {
                let rate = r.playback_rate.or_else(|| {
                    r.relative_playback_rate
                        .map(|factor| factor * self.playback_rate)
                });
                if let Some(rate) = rate.filter(|r| self.supports_rate(*r)) {
                    self.playback_rate = rate;
                    return Some(Command::Rate(id));
                }
                None
            }
            R::EditAudioTracks(r) => {
                if self.edit_audio_tracks(r).is_some() {
                    return Some(Command::Tracks(id));
                }
                None
            }
            R::EditTracksInfo(r) => {
                if self.edit_tracks(r).is_some() {
                    return Some(Command::Tracks(id));
                }
                None
            }
            R::Stop(_) => Some(Action::Stop),
            R::SetVolume(r) if r.volume.level.set().is_none_or(|v| (0.0..=1.0).contains(v)) => {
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
                        r.shuffle.get_or_insert(true);
                        Edit::Update
                    }
                    _ => Edit::Update,
                };
                let selection_changed = r.items.iter().any(|patch| {
                    patch["itemId"] == self.queue.current && patch.get("activeTrackIds").is_some()
                });
                self.queue.edit(edit, *r).map(|(action, event)| {
                    if selection_changed && self.track_control && matches!(action, Action::Status) {
                        self.set_track_ids(self.initial_tracks().unwrap_or_default());
                        change = event;
                        return Action::Tracks;
                    }
                    change = event;
                    action
                })
            }
            _ => None,
        };
        if let Some(mut change) = change {
            self.publish_queue();
            change["mediaSessionId"] = json!(self.media_session_id);
            let _ = channel.broadcast(MEDIA, &change).await;
        }
        match action {
            Some(Action::Load(load)) => {
                self.cancel_pending(channel).await;
                self.pending = Some((sender.clone(), id));
                self.begin_item(&load);
                let _ = channel.broadcast(MEDIA, &self.status_response(id)).await;
                Some(Command::Load(load))
            }
            Some(Action::Stop) => {
                self.cancel_pending(channel).await;
                Some(Command::Stop(id))
            }
            Some(Action::Seek(time)) => Some(Command::Seek(
                id,
                self.seek_with_breaks(time, selection),
                resume,
            )),
            Some(Action::Tracks) => Some(Command::Tracks(id)),
            Some(Action::Status) => {
                let _ = channel.broadcast(MEDIA, &self.status_response(id)).await;
                None
            }
            None => {
                let _ = channel
                    .reply(sender, MEDIA, &invalid("INVALID_PARAMS"))
                    .await;
                None
            }
        }
    }

    /// The host has resolved the load and handed it to a player.
    pub fn resolved(&mut self) {
        self.loading = false;
    }

    /// Notify the original sender when decoding fails before playback begins.
    pub async fn fail_pending(&mut self, channel: &Channel) {
        if let Some((sender, request)) = self.pending.take() {
            let _ = channel
                .reply(
                    &sender,
                    MEDIA,
                    &LoadFailedResponse::new(request, "LOAD_FAILED"),
                )
                .await;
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
        self.resolved();
        if state != PlayerState::Buffering {
            self.pending = None;
        }
        self.player_state = state;
        self.current_time = position;
        if self.skipped_until.is_some_and(|end| position >= end) {
            self.skipped_until = None;
        }
        self.idle_reason = reason;
        if state == PlayerState::Playing {
            if let Some(ad) = self.active_ad() {
                if let Some(media) = &mut self.current_media {
                    let br = &mut media.ads.breaks[ad.index];
                    if br["isWatched"] != true {
                        br["isWatched"] = json!(true);
                        self.sync_queue_metadata();
                    }
                }
            }
        }
        let duration = duration.map(|d| self.content_time(d));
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
    fn embedded_breaks_pause_content_time_without_stopping_the_clip_clock() {
        let request = serde_json::from_value(json!({"requestId":1,"media":{
            "contentId":"show","breaks":[
                {"id":"mid","isEmbedded":true,"position":10,"breakClipIds":["a","b"]},
                {"id":"expanded","isEmbedded":true,"expanded":true,"position":18,"breakClipIds":["b"]},
                {"id":"pre","isEmbedded":true,"position":0,"breakClipIds":["b"]},
                {"id":"post","isEmbedded":true,"position":30,"breakClipIds":["a"]}],
            "breakClips":[{"id":"a","duration":5,"whenSkippable":1},{"id":"b","duration":3}]
        }})).unwrap();
        let mut session = MediaSession::new(Volume::default());
        session.begin_item(&request);
        let mut at = |time| {
            json!(session.report(PlayerState::Playing, time, Some(46.), None, 0))["status"][0]
                .clone()
        };
        assert_eq!(at(1.)["currentTime"], 0.);
        assert_eq!(at(5.)["currentTime"], 2.);
        let mid = at(15.);
        assert_eq!(mid["currentTime"], 10.);
        assert_eq!(mid["media"]["duration"], 30.);
        assert_eq!(mid["breakStatus"]["currentBreakTime"], 2.);
        assert_eq!(mid["media"]["breaks"][0]["isWatched"], true);
        let second = at(19.);
        assert_eq!(second["currentTime"], 10.);
        assert_eq!(second["breakStatus"]["currentBreakClipTime"], 1.);
        assert_eq!(second["breakStatus"]["currentBreakTime"], 6.);
        assert!(at(21.)["breakStatus"].is_null());
        let expanded = at(30.);
        assert_eq!(expanded["currentTime"], 19.);
        assert_eq!(expanded["breakStatus"]["breakId"], "expanded");
        assert_eq!(at(44.)["currentTime"], 30.);
        assert_eq!(at(44.)["breakStatus"]["breakId"], "post");
        assert_eq!(at(46.)["currentTime"], 30.);
        assert_eq!(session.stream_time(0.), 0.);
        assert_eq!(session.stream_time(10.), 13.);
        assert_eq!(session.stream_time(11.), 22.);
        assert_eq!(session.stream_time(30.), 41.);
    }

    #[test]
    fn embedded_expanded_clips_follow_player_clock_and_gate_skip() {
        let request = serde_json::from_value(json!({"requestId":1,"media":{
            "contentId":"show","breaks":[{"id":"mid","isEmbedded":true,"expanded":true,
                "position":10,"breakClipIds":["a","b"]}],
            "breakClips":[{"id":"a","duration":5},{"id":"b","duration":7,"whenSkippable":2}]
        }}))
        .unwrap();
        let mut session = MediaSession::new(Volume::default());
        session.begin_item(&request);
        let mut at = |time| {
            json!(session.report(PlayerState::Playing, time, Some(90.), None, 0))["status"][0]
                .clone()
        };
        assert!(at(9.)["breakStatus"].is_null());
        let first = at(12.);
        assert_eq!(first["breakStatus"]["breakClipId"], "a");
        assert_eq!(first["media"]["breakClips"][1]["duration"], 7);
        let second = at(15.);
        assert_eq!(second["breakStatus"]["currentBreakTime"], 5.);
        assert_eq!(second["breakStatus"]["currentBreakClipTime"], 0.);
        assert_eq!(second["supportedMediaCommands"].as_i64().unwrap() & 512, 0);
        assert_ne!(at(17.)["supportedMediaCommands"].as_i64().unwrap() & 512, 0);
        assert!(at(22.)["breakStatus"].is_null());
        assert_eq!(at(23.)["media"]["duration"], 90.);
    }

    #[test]
    fn transfer_uses_original_media_and_requires_the_same_connection_and_session() {
        let mut session = MediaSession::new(Volume::default());
        let load = serde_json::from_value(json!({"requestId":1,"media":{"contentId":"series:42"}}))
            .unwrap();
        session.queue = Queue::single(&load);
        session.begin_item(&load);
        let owner = Sender {
            connection: 1,
            id: "sender".into(),
        };
        let other = Sender {
            connection: 2,
            id: owner.id.clone(),
        };
        session.set_transfer_owner(owner.clone());
        assert!(session.transfer_load(&owner).is_none());
        session.current_media.as_mut().unwrap().content_url =
            Some("https://private.invalid".into());
        session.report(PlayerState::Playing, 12.5, Some(90.0), None, 0);
        session.active_track_ids = vec![2];
        session.forget_sender(&other);
        assert!(session.transfer_load(&other).is_none());
        let data = session.transfer_load(&owner).unwrap();
        assert_eq!(data["media"]["contentId"], "series:42");
        assert!(data["media"].get("contentUrl").is_none());
        assert_eq!(data["currentTime"], 12.5);
        assert_eq!(data["autoplay"], true);
        assert_eq!(data["activeTrackIds"], json!([2]));
        session.current_media.as_mut().unwrap().stream_type = StreamType::Live;
        assert!(session.transfer_load(&owner).is_none());
        session.live_seekable_range = Some(LiveSeekableRange {
            start: 5.,
            end: 30.,
            is_moving_window: true,
            is_live_done: false,
        });
        let mut live = session.transfer_load(&owner).unwrap();
        assert_eq!(live["media"]["streamType"], "LIVE");
        assert_eq!(live["currentTime"], -17.5);
        let offset = MediaSession::take_live_offset(&mut live).unwrap();
        assert!(live.get("currentTime").is_none());
        assert_eq!(session.live_resume_position(offset), Some(12.5));
        session.live_seekable_range.as_mut().unwrap().start = 30.;
        assert_eq!(session.transfer_load(&owner).unwrap()["currentTime"], 0.);
        session.current_media.as_mut().unwrap().stream_type = StreamType::Buffered;
        session.forget_sender(&owner);
        assert!(session.transfer_load(&owner).is_none());
        session.set_transfer_owner(owner.clone());
        session.media_session_id += 1;
        assert!(session.transfer_load(&owner).is_none());
    }

    #[test]
    fn replay_keeps_the_clip_but_discards_the_resolved_source_and_old_queue() {
        let mut session = MediaSession::new(Volume::default());
        let request = serde_json::from_value(json!({"requestId":1,"startIndex":1,
        "customData":{"collection":7},"items":[
            {"media":{"contentId":"first"}},
            {"media":{"contentId":"last"},"startTime":5,"playbackDuration":8,"autoplay":false}
        ]}))
        .unwrap();
        let Some(Action::Load(load)) = session.queue_load(request) else {
            panic!("queue")
        };
        session.begin_item(&load);
        let id = session.media_session_id;
        assert!(session.play_again(2).is_none());
        session.report(PlayerState::Paused, 9.0, Some(60.0), None, 0);
        assert!(matches!(session.play_again(3), Some(Action::Seek(5.0))));
        assert_eq!(id, session.media_session_id);
        session.current_media.as_mut().unwrap().content_url =
            Some("https://expired.invalid".into());
        session.report(PlayerState::Idle, 13.0, None, Some(IdleReason::Finished), 0);
        session.clear_media();
        assert!(session.queue.ids().is_empty());
        let Some(Action::Load(replay)) = session.play_again(4) else {
            panic!("expected replay")
        };
        assert_eq!(replay.request_id, 4);
        assert_eq!(replay.media.content_id, "last");
        assert!(replay.media.content_url.is_none());
        assert_eq!(replay.current_time, Some(5.0));
        assert_eq!(replay.custom_data, Some(json!({"collection":7})));
        assert!(replay.autoplay);
        assert_eq!(session.clip_end(), Some(13.0));
        assert_eq!(session.media_session_id, id + 1);
        assert_eq!(session.queue.ids(), [1]);
        session.begin_item(&replay);
        session.report(PlayerState::Idle, 6.0, None, Some(IdleReason::Error), 0);
        session.clear_media();
        assert!(session.play_again(5).is_none());
    }

    #[test]
    fn receiver_queue_starts_at_selected_clip_and_advances_in_the_same_session() {
        let request = serde_json::from_value(json!({"requestId":8,"startIndex":1,"items":[
            {"itemId":4,"media":{"contentId":"first"}},
            {"itemId":7,"media":{"contentId":"second"},"startTime":3,"playbackDuration":8},
            {"itemId":9,"media":{"contentId":"last"},"autoplay":false}
        ]}))
        .unwrap();
        let prepared = PreparedQueue::from_receiver(request).unwrap();
        assert_eq!(prepared.initial().media.content_id, "second");
        assert_eq!(prepared.initial().current_time, Some(3.0));
        let mut session = MediaSession::new(Volume::default());
        session.begin_app_queue(prepared);
        let id = session.media_session_id;
        assert_eq!(session.clip_end(), Some(11.0));
        assert!(session.advance().is_none());
        session.resolved();
        let next = session.advance().unwrap();
        assert_eq!(next.media.content_id, "last");
        assert!(!next.autoplay);
        assert_eq!(session.media_session_id, id);
    }

    #[test]
    fn preload_uses_buffer_or_remaining_clip_and_invalidates_on_edit() {
        let mut session = MediaSession::new(Volume::default());
        let request = serde_json::from_value(json!({"requestId":1,"items":[
            {"media":{"contentId":"first"},"startTime":5,"playbackDuration":50},
            {"media":{"contentId":"second"},"startTime":3}
        ]}))
        .unwrap();
        let Some(Action::Load(load)) = session.queue_load(request) else {
            panic!("queue")
        };
        session.begin_item(&load);
        session.report(PlayerState::Playing, 5.0, Some(90.0), None, 0);
        assert!(session.preload_target().is_none());
        session.buffered_until = Some(55.0);
        let key = session.preload_target().unwrap();
        assert_eq!(session.preload_request().unwrap().current_time, Some(3.0));
        session.prepared = Some(key);
        assert_eq!(
            session.status_response(0).status[0].preloaded_item_id,
            Some(2)
        );
        session
            .queue
            .edit(
                Edit::Update,
                serde_json::from_value(json!({
                    "requestId":2,"mediaSessionId":2,"items":[{"itemId":2,"preloadTime":10}]
                }))
                .unwrap(),
            )
            .unwrap();
        assert!(session.preload_target().is_none());
        session.report(PlayerState::Playing, 45.0, None, None, 0);
        assert_ne!(session.preload_target().unwrap(), key);
        assert_eq!(session.status_response(0).status[0].preloaded_item_id, None);
        session.advance().unwrap();
        assert!(!session.can_promote(key));
    }

    #[test]
    fn video_information_belongs_to_one_physical_load() {
        let mut session = MediaSession::new(Volume::default());
        let load =
            serde_json::from_value(json!({"requestId":1,"media":{"contentId":"one"}})).unwrap();
        session.begin_item(&load);
        let info = VideoInformation {
            width: 1920,
            height: 1080,
            hdr_type: HdrType::Hdr,
        };
        session.set_video_info(Some(info));
        assert_eq!(session.status_response(0).status[0].video_info, None);
        let ready = session.report(PlayerState::Playing, 0., None, None, 0);
        assert_eq!(ready.status[0].video_info, Some(info));
        session.generation += 1;
        assert_eq!(session.status_response(0).status[0].video_info, None);
        session.set_video_info(Some(VideoInformation { width: 0, ..info }));
        assert_eq!(session.status_response(0).status[0].video_info, None);
        session.set_video_info(Some(info));
        let idle = session.report(PlayerState::Idle, 10., None, Some(IdleReason::Finished), 0);
        assert_eq!(idle.status[0].video_info, None);
    }

    #[test]
    fn status_selection_preserves_empty_and_loading_state() {
        let mut session = MediaSession::new(Volume::default());
        let empty = session.status_message(1, false, true, None);
        assert_eq!(empty["status"], json!([]));
        let load: LoadRequest =
            serde_json::from_value(json!({"requestId":1,"media":{"contentId":"one"}})).unwrap();
        session.queue = Queue::single(&load);
        session.begin_item(&load);
        let reduced = session.status_message(2, false, true, Some(json!({"example":1})));
        let item = &reduced["status"][0];
        assert!(item.get("media").is_none());
        assert!(item["extendedStatus"].get("media").is_none());
        assert_eq!(item["items"][0]["itemId"], 1);
        assert!(item["items"][0].get("media").is_none());
        assert_eq!(item["customData"]["example"], 1);
        let full = session.status_message(3, true, true, None);
        let item = &full["status"][0];
        assert_eq!(item["media"]["contentId"], "one");
        assert_eq!(item["items"][0]["media"]["contentId"], "one");
        assert!(item.get("customData").is_none());
    }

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
