//! Per-session app context and the custom-message sender seam.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;

use crate::capabilities::PlayerCapabilities;
use crate::types::PlaybackMedia;
use crate::AppSettingsReader;

/// Sends custom-namespace messages on behalf of an app callback.
///
/// The coordinator supplies a per-callback implementation that writes directly
/// to the relevant sender connection(s), so it never routes back through the
/// hub mailbox that is awaiting the callback.
#[async_trait]
pub trait SenderChannel: Send + Sync {
    /// Sender bound to this callback, when available.
    fn sender_id(&self) -> Option<&str> {
        None
    }
    /// User agent supplied by the bound sender, if any.
    fn sender_user_agent(&self) -> Option<&str> {
        None
    }
    /// Send to the sender that triggered the callback (broadcasts if unbound).
    async fn send_custom(&self, namespace: &str, data: Value);
    /// Broadcast to all senders subscribed to this transport.
    async fn broadcast_custom(&self, namespace: &str, data: Value);
}

/// A no-op channel for contexts without a live transport (tests, teardown).
pub struct NoopSenderChannel;

#[async_trait]
impl SenderChannel for NoopSenderChannel {
    async fn send_custom(&self, _namespace: &str, _data: Value) {}
    async fn broadcast_custom(&self, _namespace: &str, _data: Value) {}
}

/// A receiver-originated queue operation on the current media session.
#[derive(serde::Deserialize)]
#[serde(
    tag = "type",
    rename_all = "SCREAMING_SNAKE_CASE",
    rename_all_fields = "camelCase"
)]
pub enum QueueOperation {
    Insert {
        items: Vec<Value>,
        insert_before: Option<i64>,
    },
    Update {
        items: Vec<Value>,
    },
    Remove {
        item_ids: Vec<i64>,
    },
    Metadata {
        container_metadata: Option<Value>,
    },
    Limit {
        enabled: bool,
    },
}

/// Receiver track edits scoped to one active queue item.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackUpdate {
    pub media_session_id: i64,
    pub item_id: i64,
    pub tracks: Vec<crate::Track>,
    pub active_track_ids: Option<Vec<i64>>,
    pub text_track_style: Option<Value>,
}

/// Per-message selection for a receiver-initiated MEDIA_STATUS.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusDelivery {
    /// CAF sender identity, or None for an explicit broadcast.
    pub sender_id: Option<String>,
    pub request_id: i64,
    pub include_media: bool,
    pub include_queue_items: bool,
    pub custom_data: Option<Value>,
}

/// Drives playback when an app receives commands outside the Cast media
/// namespace, as YouTube does through its Lounge connection.
#[async_trait]
pub trait PlaybackController: Send + Sync {
    /// Replace the current media and start loading it.
    async fn load(&self, media: PlaybackMedia);
    /// Resolve and install a receiver-generated LOAD with queueData outside the media channel.
    async fn load_queue(
        &self,
        _ctx: &AppContext,
        _app: &dyn crate::AppSession,
        _envelope: Value,
    ) -> Result<(), crate::MediaResolveError> {
        Err(crate::MediaResolveError::invalid_request(
            "QUEUE_UNSUPPORTED",
        ))
    }
    /// Replace the decoder input for a pending seek without starting a new Cast item.
    async fn resume_seek(&self, _generation: i64, _media: PlaybackMedia) {}
    /// Enrich the active item without restarting playback. Missing fields are preserved.
    async fn update_metadata(&self, _content_id: String, _metadata: crate::MediaMetadata) {}
    /// Update the public media descriptor without changing the playback source.
    async fn set_media_information(&self, info: crate::MediaInfo, _broadcast: bool) {
        if let Some(metadata) = info.metadata {
            self.update_metadata(info.content_id, metadata).await;
        }
    }
    /// Apply a local queue edit scoped to the current media session.
    async fn edit_queue(&self, _session_id: i64, _operation: QueueOperation) {}
    /// Monitor sender connectivity independently of the media playback clock.
    fn set_inactivity_timeout(&self, _timeout: std::time::Duration) {}
    /// End the application session, even when there is no active media.
    fn stop_application(&self) {}
    /// Set public receiver status text. None restores the registered application name.
    fn set_application_state(&self, _text: Option<String>) {}
    /// Deliver the current status to the selected sender or all connected senders.
    async fn send_status(&self, _delivery: StatusDelivery) {}
    /// Add sidecar tracks and apply a selection without reloading playback.
    async fn update_tracks(&self, _update: TrackUpdate) {}
    /// Resume playback.
    async fn play(&self);
    /// Pause playback.
    async fn pause(&self);
    /// Seek to a position in seconds.
    async fn seek(&self, position: f64);
    /// Allow previously watched client-stitched breaks to play again.
    async fn set_play_watched_break(&self, _enabled: bool) {}
    /// Seek with a receiver-selected list of breaks, in playback order.
    async fn seek_with_breaks(&self, position: f64, _breaks: Vec<String>) {
        self.seek(position).await
    }
    /// Stop playback and clear the current media.
    async fn stop(&self);
}

struct NoopPlaybackController;

#[async_trait]
impl PlaybackController for NoopPlaybackController {
    async fn load(&self, _media: PlaybackMedia) {}
    async fn play(&self) {}
    async fn pause(&self) {}
    async fn seek(&self, _position: f64) {}
    async fn stop(&self) {}
}

/// Receiver metadata made available to app sessions.
#[derive(Debug, Clone)]
pub struct ReceiverContext {
    /// Receiver friendly name.
    pub friendly_name: String,
    /// Device model string.
    pub device_model: String,
    /// Stable device id.
    pub device_id: String,
    /// Per-app data directory.
    pub data_dir: PathBuf,
    /// User-agent header apps should send.
    pub user_agent: String,
    /// Cast device-capabilities header value.
    pub cast_device_capabilities: String,
    /// Capabilities of the player bound to this receiver.
    pub capabilities: PlayerCapabilities,
}

impl ReceiverContext {
    /// Build a receiver context with default capabilities and empty header hints.
    #[must_use]
    pub fn new(
        friendly_name: impl Into<String>,
        device_model: impl Into<String>,
        device_id: impl Into<String>,
        data_dir: PathBuf,
    ) -> Self {
        Self {
            friendly_name: friendly_name.into(),
            device_model: device_model.into(),
            device_id: device_id.into(),
            data_dir,
            user_agent: String::new(),
            cast_device_capabilities: String::new(),
            capabilities: PlayerCapabilities::default(),
        }
    }
}

/// Player counters scoped to one physical load. A seek refill may change the
/// load ID while preserving the receiver's media element.
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoPlaybackQuality {
    pub load_id: i64,
    pub total_video_frames: u32,
    pub dropped_video_frames: u32,
    pub corrupted_video_frames: Option<u32>,
}

/// Context passed to app callbacks for one session.
#[derive(Clone)]
pub struct AppContext {
    /// Session id.
    pub session_id: String,
    /// Local presentation owning this playback callback, if supplied by the app.
    pub presentation_id: Option<Arc<str>>,
    /// Observed video on this playback callback, independent of receiver limits.
    pub video_info: Option<crate::VideoInformation>,
    /// Latest valid frame counters, which can belong to the preceding load at a transition.
    pub video_quality: Option<VideoPlaybackQuality>,
    /// Latest measurements from the active player load.
    pub metrics: Option<Arc<crate::PlaybackMetrics>>,
    /// Transport id for the session.
    pub transport_id: String,
    /// Launched Cast app id.
    pub app_id: String,
    /// Shared HTTP client for app API calls.
    pub http: reqwest::Client,
    /// Receiver metadata.
    pub receiver: ReceiverContext,
    /// Live effective settings for this app and player.
    pub settings: AppSettingsReader,
    sender: Arc<dyn SenderChannel>,
    playback: Arc<dyn PlaybackController>,
}

impl AppContext {
    /// Sender bound to this callback, when available.
    pub fn sender_id(&self) -> Option<&str> {
        self.sender.sender_id()
    }
    /// Untrusted sender metadata from CONNECT, independent of the receiver profile.
    pub fn sender_user_agent(&self) -> Option<&str> {
        self.sender.sender_user_agent()
    }
    /// Build a context bound to the given custom-message sender channel.
    #[must_use]
    pub fn new(
        session_id: impl Into<String>,
        transport_id: impl Into<String>,
        app_id: impl Into<String>,
        http: reqwest::Client,
        receiver: ReceiverContext,
        sender: Arc<dyn SenderChannel>,
    ) -> Self {
        let app_id = app_id.into();
        Self {
            session_id: session_id.into(),
            presentation_id: None,
            video_info: None,
            video_quality: None,
            metrics: None,
            transport_id: transport_id.into(),
            settings: vibecast_settings::SettingsService::empty_reader(app_id.clone()),
            app_id,
            http,
            receiver,
            sender,
            playback: Arc::new(NoopPlaybackController),
        }
    }

    /// Bind this callback to its sender channel.
    #[must_use]
    pub fn with_sender(mut self, sender: Arc<dyn SenderChannel>) -> Self {
        self.sender = sender;
        self
    }

    /// Bind this context to the app's live effective settings.
    #[must_use]
    pub fn with_settings(mut self, settings: AppSettingsReader) -> Self {
        self.settings = settings;
        self
    }

    /// Bind this context to a live playback controller.
    #[must_use]
    pub fn with_playback_controller(mut self, playback: Arc<dyn PlaybackController>) -> Self {
        self.playback = playback;
        self
    }

    /// Clone the controller used for app-driven playback commands.
    #[must_use]
    pub fn playback_controller(&self) -> Arc<dyn PlaybackController> {
        self.playback.clone()
    }

    /// Send a custom-namespace message to the sender associated with this
    /// callback (broadcasts if there is no bound sender).
    ///
    /// Accepts any [`Serialize`] value, so apps can pass a typed message struct
    /// or a `serde_json::Value`. A serialization failure is logged rather than
    /// silently dropped.
    pub async fn send_custom<T: Serialize>(&self, namespace: &str, message: T) {
        match serde_json::to_value(&message) {
            Ok(value) => self.sender.send_custom(namespace, value).await,
            Err(error) => {
                tracing::error!(%error, namespace, "failed to serialize outbound app message");
            }
        }
    }

    /// Broadcast a custom-namespace message to all senders on this transport.
    ///
    /// Accepts any [`Serialize`] value; see [`send_custom`](Self::send_custom).
    pub async fn broadcast_custom<T: Serialize>(&self, namespace: &str, message: T) {
        match serde_json::to_value(&message) {
            Ok(value) => self.sender.broadcast_custom(namespace, value).await,
            Err(error) => {
                tracing::error!(%error, namespace, "failed to serialize outbound app message");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Serialize;
    use serde_json::{json, Value};
    use std::sync::Mutex;

    #[derive(Default)]
    struct CapturingChannel {
        sent: Mutex<Vec<(String, Value)>>,
        broadcast: Mutex<Vec<(String, Value)>>,
    }

    #[async_trait]
    impl SenderChannel for CapturingChannel {
        async fn send_custom(&self, namespace: &str, data: Value) {
            self.sent
                .lock()
                .expect("sent not poisoned")
                .push((namespace.to_string(), data));
        }
        async fn broadcast_custom(&self, namespace: &str, data: Value) {
            self.broadcast
                .lock()
                .expect("broadcast not poisoned")
                .push((namespace.to_string(), data));
        }
    }

    fn ctx(channel: Arc<CapturingChannel>) -> AppContext {
        AppContext::new(
            "s1",
            "t1",
            "APP",
            reqwest::Client::new(),
            ReceiverContext::new("vibecast", "Model", "device-1", PathBuf::new()),
            channel,
        )
    }

    #[derive(Serialize)]
    struct StatusMsg {
        status: &'static str,
        progress: f64,
    }

    #[tokio::test]
    async fn send_custom_forwards_typed_payload_as_json() {
        let channel = Arc::new(CapturingChannel::default());
        let ctx = ctx(channel.clone());
        ctx.send_custom(
            "urn:test:status",
            StatusMsg {
                status: "PLAYING",
                progress: 0.5,
            },
        )
        .await;
        let sent = channel.sent.lock().expect("sent not poisoned");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, "urn:test:status");
        assert_eq!(sent[0].1, json!({"status":"PLAYING","progress":0.5}));
    }

    #[tokio::test]
    async fn broadcast_custom_forwards_typed_payload_as_json() {
        let channel = Arc::new(CapturingChannel::default());
        let ctx = ctx(channel.clone());
        ctx.broadcast_custom(
            "urn:test:broadcast",
            StatusMsg {
                status: "IDLE",
                progress: 1.0,
            },
        )
        .await;
        let broadcast = channel.broadcast.lock().expect("broadcast not poisoned");
        assert_eq!(broadcast.len(), 1);
        assert_eq!(broadcast[0].0, "urn:test:broadcast");
        assert_eq!(broadcast[0].1, json!({"status":"IDLE","progress":1.0}));
        assert!(channel.sent.lock().expect("sent not poisoned").is_empty());
    }

    #[test]
    fn new_context_has_cloneable_empty_settings() {
        let ctx = ctx(Arc::new(CapturingChannel::default()));
        let cloned = ctx.clone();

        assert_eq!(ctx.settings.snapshot().app_id(), "APP");
        assert_eq!(ctx.settings.snapshot().revision(), 0);
        assert!(ctx.settings.snapshot().values().is_empty());
        assert_eq!(cloned.settings.snapshot(), ctx.settings.snapshot());
    }
}
