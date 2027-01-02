//! App-author SDK for vibecast.
//!
//! Implement [`AppProvider`] (a factory) and [`AppSession`] (an owned,
//! per-launch session) to add a Cast app. `launch` returns a shared session
//! that *owns* its state for the session's lifetime; the runtime holds it
//! behind an [`Arc`] so callbacks can run off the routing task.
//!
//! App crates depend ONLY on this crate — no transport, TLS, or bridge types
//! leak in. The Cast protocol types apps need ([`LoadRequest`], [`MediaInfo`],
//! [`PlayerState`], etc.) are re-exported here so an app's entire dependency on
//! vibecast is this one crate.
//!
//! # Writing an app
//!
//! 1. Implement [`AppProvider`] — return an [`AppManifest`] declaring the Cast
//!    app ids, display metadata, custom namespaces, stable app key, and typed
//!    settings schema.
//! 2. Implement [`AppSession::resolve_media`] — translate a Cast `LOAD` request
//!    (the `content_id` in [`LoadRequest`]) into a [`PlaybackMedia`] describing
//!    the playable streams and DRM info. Failures map to typed
//!    [`MediaResolveError`] codes (sent back to the sender as `LOAD_FAILED`).
//! 3. Optionally override the other [`AppSession`] callbacks:
//!    - [`AppSession::on_message`] for custom-namespace messages (declared via
//!      [`AppManifest::namespaces`]).
//!    - [`AppSession::resolve_license`] to transform DRM challenges/responses
//!      before they hit the license proxy (e.g. Prime Video's custom flow). The
//!      default forwards unchanged.
//!    - [`AppSession::on_playback_update`] to react to canonical playback state
//!      (e.g. broadcast progress on a custom namespace).
//!    - [`AppSession::on_sender_connected`] / [`AppSession::on_stop`] for
//!      lifecycle hooks.
//! 4. Register the provider in `crates/vibecast-cli/src/main.rs::apps`.
//!
//! `vibecast-apps-svtplay` is the reference app — model new apps on it.
//!
//! # Minimal skeleton
//!
//! ```no_run
//! use std::sync::Arc;
//! use async_trait::async_trait;
//! use vibecast_sdk::{
//!     AppContext, AppManifest, AppProvider, AppSession, LaunchCredentials,
//!     LaunchError, LoadRequest, MediaResolveError, PlaybackMedia,
//! };
//!
//! pub struct MyApp;
//!
//! #[async_trait]
//! impl AppProvider for MyApp {
//!     fn manifest(&self) -> AppManifest {
//!         AppManifest::without_settings("myapp", &["DEADBEEF"], "My App")
//!     }
//!
//!     async fn launch(
//!         &self,
//!         _ctx: &AppContext,
//!         _credentials: LaunchCredentials,
//!     ) -> Result<Arc<dyn AppSession>, LaunchError> {
//!         Ok(Arc::new(MySession))
//!     }
//! }
//!
//! pub struct MySession;
//!
//! #[async_trait]
//! impl AppSession for MySession {
//!     async fn resolve_media(
//!         &self,
//!         _ctx: &AppContext,
//!         request: &LoadRequest,
//!     ) -> Result<PlaybackMedia, MediaResolveError> {
//!         // resolve request.media.content_id into streams + DRM, then:
//!         # unreachable!()
//!     }
//! }
//! ```
//!
//! Generate the full API docs with `cargo doc -p vibecast-sdk --open`.

#![forbid(unsafe_code)]

mod capabilities;
mod codec;
mod context;
mod error;
mod license;
mod types;

pub use capabilities::{
    DrmCapability, DrmSecurityLevel, Platform, PlayerCapabilities, Resolution, VideoDecoding,
};
pub use context::{
    AppContext, NoopSenderChannel, PlaybackController, QueueOperation, ReceiverContext,
    SenderChannel, StatusDelivery, TrackUpdate, VideoPlaybackQuality,
};
pub use error::{LaunchError, MediaErrorData, MediaErrorType, MediaResolveCode, MediaResolveError};
pub use license::{LicenseForwarder, LicenseRequest, LicenseResponse, LicenseRoute};
pub use types::{
    DrmInfo, DrmSystem, InlineMedia, LaunchCredentials, MediaBuffer, MediaFiles, MediaResources,
    NetworkHooks, NetworkRequest, NetworkResource, PlaybackMedia, PlaybackState, PlaybackStream,
    StreamSource,
};

// Re-export the Cast protocol types apps need so they depend on this crate only.
pub use cast_messages::{
    DisconnectReason, DisplayState, HdrType, IdleReason, LoadRequest, MediaImage, MediaInfo,
    MediaMetadata, PlaybackMetrics, PlayerState, QueueItem, StreamType, Track, TrackType,
    VideoInformation,
};

// Re-export the HTTP header types used in the license proxy API so app crates
// depend only on this crate.
pub use http::{HeaderMap, HeaderName, HeaderValue};

// Re-export the typed app-facing settings surface so app crates continue to
// depend only on this SDK.
pub use vibecast_settings::{
    AppSettingsReader, AppSettingsSchema, CatalogError, ChoiceOption, SettingDescriptor,
    SettingKey, SettingScope, SettingType, SettingValue, SettingValueKind, SettingsSnapshot,
    SnapshotTypeError, ValueValidationError,
};

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

/// A client-stitched clip failed, but the programme can continue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakClipError {
    /// The VAST request yielded no playable creative.
    Resolution,
    /// The player exhausted the clip's available renditions.
    Playback,
}

/// Outcome of an app custom-namespace message handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageDisposition {
    /// The app consumed the message.
    Handled,
    /// The app did not handle the message.
    Unhandled,
}

/// Static app identity and its typed settings schema.
#[derive(Clone, Debug, PartialEq)]
pub struct AppManifest {
    /// Stable key used for settings and per-app data directories.
    pub app_key: &'static str,
    /// Cast application ids this app handles.
    pub app_ids: &'static [&'static str],
    /// Human-readable name shown in receiver status.
    pub display_name: &'static str,
    /// Icon URL advertised in receiver status.
    pub icon_url: Option<&'static str>,
    /// Custom namespaces (besides media) this app handles.
    pub namespaces: &'static [&'static str],
    /// Validated settings exposed by this app.
    pub settings: AppSettingsSchema,
}

impl AppManifest {
    /// Build a manifest around an already validated settings schema.
    #[must_use]
    pub fn new(
        app_key: &'static str,
        app_ids: &'static [&'static str],
        display_name: &'static str,
        settings: AppSettingsSchema,
    ) -> Self {
        assert_eq!(
            app_key,
            settings.app_id(),
            "app manifest key must match its settings schema"
        );
        Self {
            app_key,
            app_ids,
            display_name,
            icon_url: None,
            namespaces: &[],
            settings,
        }
    }

    /// Build a manifest for an app with no configurable settings.
    #[must_use]
    pub fn without_settings(
        app_key: &'static str,
        app_ids: &'static [&'static str],
        display_name: &'static str,
    ) -> Self {
        let settings = AppSettingsSchema::with_display_name(app_key, display_name, Vec::new())
            .expect("static app manifest must have a valid key and display name");
        Self::new(app_key, app_ids, display_name, settings)
    }

    /// Attach an icon URL to the manifest.
    #[must_use]
    pub fn with_icon_url(mut self, icon_url: &'static str) -> Self {
        self.icon_url = Some(icon_url);
        self
    }

    /// Declare the custom namespaces handled by the app.
    #[must_use]
    pub fn with_namespaces(mut self, namespaces: &'static [&'static str]) -> Self {
        self.namespaces = namespaces;
        self
    }
}

/// A Cast app: a factory that launches owned [`AppSession`]s.
#[async_trait]
pub trait AppProvider: Send + Sync {
    /// Return this app's identity, protocol declarations, and settings schema.
    fn manifest(&self) -> AppManifest;

    /// Launch a session for one of the manifest's Cast application ids.
    ///
    /// The returned session is shared: the runtime keeps it behind an [`Arc`]
    /// so per-sender callbacks can run outside the routing task.
    async fn launch(
        &self,
        ctx: &AppContext,
        credentials: LaunchCredentials,
    ) -> Result<Arc<dyn AppSession>, LaunchError>;
}

/// An owned, running app session.
#[async_trait]
pub trait AppSession: Send + Sync {
    /// Translate a Cast `LOAD` request into canonical playback media.
    async fn resolve_media(
        &self,
        ctx: &AppContext,
        request: &LoadRequest,
    ) -> Result<PlaybackMedia, MediaResolveError>;

    /// Associate creative information with generated VAST clip IDs.
    async fn vast_creatives(&self, _ctx: &AppContext, _data: Value) {}

    /// Report a failed clip independently of any VAST tracking URLs.
    async fn on_break_clip_error(&self, _ctx: &AppContext, _error: BreakClipError) {}

    /// Return the tracking URLs the host should send for this event.
    async fn vast_tracking(&self, _ctx: &AppContext, urls: Vec<String>) -> Vec<String> {
        urls
    }

    /// Resolve the client-stitched clips for one break, in playback order.
    /// These playback URLs are private to the receiver and player.
    async fn resolve_break_clips(
        &self,
        _ctx: &AppContext,
        _br: Value,
        clips: Vec<Value>,
    ) -> Vec<Value> {
        clips
    }

    /// Resolve the next queue item without replacing active playback or its network hooks.
    async fn prepare_preload(
        &self,
        _ctx: &AppContext,
        _id: u64,
        _request: &LoadRequest,
    ) -> Option<PlaybackMedia> {
        None
    }

    /// Release a speculative resolution or make its private state current.
    /// Returning false on activation requests ordinary LOAD resolution.
    async fn finish_preload(&self, _ctx: &AppContext, _id: u64, _activate: bool) -> bool {
        true
    }

    /// Resolve a validated sender LOAD or QUEUE_LOAD with its original fields.
    /// The envelope may contain credentials. Never trace it or echo it in status.
    /// Internally generated queue transitions use [Self::resolve_media].
    async fn resolve_sender_load(
        &self,
        ctx: &AppContext,
        request: &LoadRequest,
        _envelope: Value,
    ) -> Result<PlaybackMedia, MediaResolveError> {
        self.resolve_media(ctx, request).await
    }

    /// Fetch more items after natural completion of the last known queue item.
    async fn next_queue_items(
        &self,
        _ctx: &AppContext,
        _item_id: i64,
    ) -> Result<Vec<cast_messages::QueueItem>, MediaResolveError> {
        Ok(Vec::new())
    }

    /// Full ordered playlist for the receiver, independent of sender status limits.
    async fn on_queue_items(
        &self,
        _ctx: &AppContext,
        _session_id: i64,
        _items: &[cast_messages::QueueItem],
    ) {
    }

    /// A receiver queue initializes LOAD before the host selects and resolves an item.
    fn manages_queue(&self) -> bool {
        false
    }

    /// Custom namespaces that exchange raw UTF-8 strings instead of JSON.
    fn string_namespaces(&self) -> &[String] {
        &[]
    }

    /// Enable ordered interception of standard media traffic. LOAD resolution
    /// stays on its cancellable task so a slow load cannot hold up the router.
    fn intercepts_media(&self) -> bool {
        false
    }

    /// Return the transformed message, or None to suppress default handling.
    /// A sender ID denotes an inbound request. Outbound messages omit it.
    async fn intercept_media(
        &self,
        _ctx: &AppContext,
        _sender: Option<&str>,
        data: Value,
    ) -> Result<Option<Value>, MediaResolveError> {
        Ok(Some(data))
    }

    /// An optional ordered list of receiver-selected breaks accompanies a seek.
    /// Keep it separate from the sender's JSON, including after interception.
    async fn intercept_media_with_breaks(
        &self,
        ctx: &AppContext,
        sender: Option<&str>,
        data: Value,
    ) -> Result<Option<(Value, Option<Vec<String>>)>, MediaResolveError> {
        Ok(self
            .intercept_media(ctx, sender, data)
            .await?
            .map(|message| (message, None)))
    }

    /// Handle a custom-namespace message (namespaces other than media).
    async fn on_message(
        &self,
        _ctx: &AppContext,
        _namespace: &str,
        _data: &Value,
    ) -> MessageDisposition {
        MessageDisposition::Unhandled
    }

    /// Called when a sender connects to this app transport.
    async fn on_sender_connected(&self, _ctx: &AppContext, _sender_id: &str) {}

    /// Called when a sender leaves the app transport.
    async fn on_sender_disconnected(&self, _ctx: &AppContext, _sender_id: &str) {}

    /// Reason-aware variant of the disconnect callback.
    async fn on_sender_disconnected_with_reason(
        &self,
        ctx: &AppContext,
        sender_id: &str,
        _reason: DisconnectReason,
    ) {
        self.on_sender_disconnected(ctx, sender_id).await;
    }

    /// Customize an upstream media request, including child playlists.
    async fn network_request(
        &self,
        _ctx: &AppContext,
        _id: u64,
        _resource: NetworkResource,
        request: NetworkRequest,
    ) -> Result<NetworkRequest, MediaResolveError> {
        Ok(request)
    }

    /// Transform segment or license bytes before returning them to the player.
    async fn binary_response(
        &self,
        _ctx: &AppContext,
        _id: u64,
        _resource: NetworkResource,
        _headers: &HeaderMap,
        body: Vec<u8>,
    ) -> Result<Vec<u8>, MediaResolveError> {
        Ok(body)
    }

    /// Transform a successful playlist before normalization and URL rewriting.
    async fn manifest_response(
        &self,
        _ctx: &AppContext,
        _id: u64,
        _headers: &HeaderMap,
        body: String,
    ) -> Result<String, MediaResolveError> {
        Ok(body)
    }

    /// Resolve a proxied DRM license request. The default forwards it unchanged;
    /// override to transform the challenge/response (e.g. Prime Video).
    async fn resolve_license(
        &self,
        _ctx: &AppContext,
        request: LicenseRequest,
        route: LicenseRoute,
        forward: &dyn LicenseForwarder,
    ) -> LicenseResponse {
        forward.forward(request, route).await
    }

    /// Display observations at launch and when the registered player reports a change.
    async fn on_display_state(&self, _ctx: &AppContext, _display: DisplayState) {}

    /// Receiver output level and mute state, independent of media stream gain.
    async fn on_system_volume(&self, _ctx: &AppContext, _level: f64, _muted: bool) {}

    /// Called when canonical playback state changes.
    async fn on_playback_update(&self, _ctx: &AppContext, _state: PlaybackState) {}

    /// Playback update including the physical stream clock for receivers with embedded ads.
    async fn on_timeline_update(&self, ctx: &AppContext, state: PlaybackState, _raw_time: f64) {
        self.on_playback_update(ctx, state).await;
    }

    /// A seek in app-buffered media. When the target is missing, supply fresh
    /// media with PlaybackController::resume_seek and the given generation.
    async fn on_seek(&self, _ctx: &AppContext, _position: f64, _refill: Option<i64>) {}

    /// Called before the session is torn down.
    async fn on_stop(&self, _ctx: &AppContext) {}
}

/// Normalize an app stream type to Cast media semantics (`NONE` -> `BUFFERED`).
#[must_use]
pub fn normalize_stream_type(stream_type: StreamType) -> StreamType {
    match stream_type {
        StreamType::None => StreamType::Buffered,
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_none_is_buffered() {
        assert_eq!(
            normalize_stream_type(StreamType::None),
            StreamType::Buffered
        );
    }

    #[test]
    fn normalize_passes_through_buffered_and_live() {
        assert_eq!(
            normalize_stream_type(StreamType::Buffered),
            StreamType::Buffered
        );
        assert_eq!(normalize_stream_type(StreamType::Live), StreamType::Live);
    }

    #[test]
    fn manifest_without_settings_uses_app_identity_for_empty_schema() {
        let manifest = AppManifest::without_settings("example", &["DEADBEEF"], "Example")
            .with_icon_url("https://example.com/icon.png")
            .with_namespaces(&["urn:x-cast:example"]);

        assert_eq!(manifest.app_key, "example");
        assert_eq!(manifest.app_ids, &["DEADBEEF"]);
        assert_eq!(manifest.display_name, "Example");
        assert_eq!(manifest.icon_url, Some("https://example.com/icon.png"));
        assert_eq!(manifest.namespaces, &["urn:x-cast:example"]);
        assert_eq!(manifest.settings.app_id(), "example");
        assert_eq!(manifest.settings.display_name(), "Example");
        assert!(manifest.settings.settings().is_empty());
    }

    #[test]
    #[should_panic(expected = "app manifest key must match its settings schema")]
    fn manifest_rejects_a_mismatched_settings_schema() {
        let settings = AppSettingsSchema::new("other", Vec::new()).unwrap();
        let _ = AppManifest::new("example", &["DEADBEEF"], "Example", settings);
    }
}
