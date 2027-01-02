//! Adapt vibecast providers, player reports and proxy registration to Cast sessions.
mod stitched;
mod vast;
use async_trait::async_trait;
use cast_media::{Command, MediaSession as Coordinator, PreloadKey};
use cast_messages::{
    DisconnectReason, DisplayState, IdleReason, LaunchRequest, LoadFailedResponse, LoadRequest,
    MediaInfo, MediaMetadata, PlayerState, Volume,
};
use cast_receiver::{
    namespace as ns, Application, Channel, DeviceIdentity, Event, Handler, Sender, SessionError,
};
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::mpsc;
use vibecast_player_api::{Player, PlayerCommand, PlayerReport, ProxyRegistrar};
use vibecast_sdk::{
    AppContext, AppSession, LaunchCredentials, MediaResolveError, MessageDisposition,
    NoopSenderChannel, PlaybackController, PlaybackMedia, PlaybackState, PlayerCapabilities,
    QueueOperation, ReceiverContext, SenderChannel, StatusDelivery,
};
use vibecast_settings::PlayerSettings;

use crate::coordinator::media_info;
use crate::proxy::{collect_routes, rewrite_streams, to_payload, SessionProxy};
use crate::registry::AppRegistry;

struct HubSender {
    channel: Channel,
    bound: Option<Sender>,
    alias: Option<String>,
    user_agent: Option<Arc<str>>,
}
#[async_trait]
impl SenderChannel for HubSender {
    fn sender_id(&self) -> Option<&str> {
        self.alias
            .as_deref()
            .or_else(|| self.bound.as_ref().map(|sender| sender.id.as_str()))
    }
    fn sender_user_agent(&self) -> Option<&str> {
        self.user_agent.as_deref()
    }
    async fn send_custom(&self, namespace: &str, data: Value) {
        if let Some(sender) = &self.bound {
            let _ = self.channel.reply(sender, namespace, &data).await;
        } else {
            self.broadcast_custom(namespace, data).await;
        }
    }
    async fn broadcast_custom(&self, namespace: &str, data: Value) {
        let _ = self.channel.broadcast(namespace, &data).await;
    }
}

/// Routes app-driven playback back through the hub's canonical media state
/// machine instead of letting an app talk directly to a concrete player.
struct HubPlaybackController {
    tx: mpsc::Sender<HubEvent>,
    channel: Channel,
}

#[async_trait]
impl PlaybackController for HubPlaybackController {
    async fn load(&self, mut media: PlaybackMedia) {
        let deferred = vast::schedule(&mut media).await;
        self.send(AppPlaybackCommand::Load(media, deferred, None))
            .await;
    }

    async fn load_queue(
        &self,
        ctx: &AppContext,
        app: &dyn AppSession,
        envelope: Value,
    ) -> Result<(), MediaResolveError> {
        let invalid = || MediaResolveError::invalid_request("INVALID_RECEIVER_QUEUE");
        let mut data = envelope["queueData"].clone();
        if !data.is_object() {
            return Err(invalid());
        }
        data["requestId"] = envelope["requestId"].clone();
        let request = serde_json::from_value(data).map_err(|_| invalid())?;
        let queue = cast_media::PreparedQueue::from_receiver(request).ok_or_else(invalid)?;
        let mut media = app
            .resolve_sender_load(ctx, queue.initial(), envelope)
            .await?;
        let deferred = vast::schedule(&mut media).await;
        self.send(AppPlaybackCommand::Load(
            media,
            deferred,
            Some(Box::new(queue)),
        ))
        .await;
        Ok(())
    }

    async fn resume_seek(&self, generation: i64, media: PlaybackMedia) {
        self.send(AppPlaybackCommand::Resume(media, generation))
            .await;
    }

    async fn update_metadata(&self, content_id: String, metadata: MediaMetadata) {
        self.send(AppPlaybackCommand::Metadata(content_id, metadata))
            .await;
    }

    async fn set_media_information(&self, info: MediaInfo, broadcast: bool) {
        self.send(AppPlaybackCommand::Information(Box::new(info), broadcast))
            .await;
    }

    async fn edit_queue(&self, id: i64, edit: QueueOperation) {
        self.send(AppPlaybackCommand::Queue(id, edit)).await;
    }

    fn set_inactivity_timeout(&self, timeout: std::time::Duration) {
        self.channel.set_inactivity_timeout(timeout);
    }

    fn stop_application(&self) {
        self.channel.stop_application();
    }

    fn set_application_state(&self, text: Option<String>) {
        self.channel.set_application_state(text);
    }

    async fn send_status(&self, delivery: StatusDelivery) {
        self.send(AppPlaybackCommand::Status(delivery)).await;
    }

    async fn play(&self) {
        self.send(AppPlaybackCommand::Play).await;
    }

    async fn pause(&self) {
        self.send(AppPlaybackCommand::Pause).await;
    }

    async fn seek(&self, position: f64) {
        self.send(AppPlaybackCommand::Seek(position, None)).await;
    }

    async fn update_tracks(&self, update: vibecast_sdk::TrackUpdate) {
        self.send(AppPlaybackCommand::Tracks(update)).await;
    }

    async fn set_play_watched_break(&self, enabled: bool) {
        self.send(AppPlaybackCommand::PlayWatchedBreak(enabled))
            .await;
    }

    async fn seek_with_breaks(&self, position: f64, breaks: Vec<String>) {
        self.send(AppPlaybackCommand::Seek(position, Some(breaks)))
            .await;
    }

    async fn stop(&self) {
        self.send(AppPlaybackCommand::Stop).await;
    }
}

impl HubPlaybackController {
    async fn send(&self, command: AppPlaybackCommand) {
        let _ = self
            .tx
            .send(HubEvent::AppPlayback(AppPlaybackEvent {
                session_id: self.channel.id.clone(),
                command,
            }))
            .await;
    }
}

pub struct Input(HubEvent);
struct QueueBoundary {
    session_id: String,
    generation: i64,
    epoch: u64,
    tail: (i64, i64),
    current_time: f64,
    duration: Option<f64>,
    clipped: bool,
}

enum Interception {
    Forward {
        data: Value,
        breaks: Option<Vec<String>>,
        live_offset: Option<f64>,
    },
    Reply(Value),
    Handled,
}

enum HubEvent {
    Display(DisplayState),
    RefillExpired(String, i64),
    BreakResolved(String, stitched::Resolution),
    Prepared(String, u64, Box<PlaybackMedia>),
    QueuePage(
        QueueBoundary,
        Result<Vec<cast_messages::QueueItem>, MediaResolveError>,
    ),
    Intercepted {
        request_id: i64,
        outcome: Interception,
        queue_epoch: Option<u64>,
        session_id: String,
        sender: Sender,
    },
    /// A player report from the player bridge.
    Report(PlayerReport),
    /// The result of an app's `resolve_media` (internal feedback).
    MediaResolved(MediaResolved),
    /// Playback initiated by an app-specific control channel.
    AppPlayback(AppPlaybackEvent),
}

struct AppPlaybackEvent {
    session_id: String,
    command: AppPlaybackCommand,
}

fn is_progressive_audio(media: &PlaybackMedia) -> bool {
    media.stream_type == vibecast_sdk::StreamType::Buffered
        && media.streams.first().is_some_and(|s| {
            s.drm.is_none()
                && s.content_type.starts_with("audio/")
                && crate::proxy::manifest_kind_for(s).is_none()
        })
}

fn inherit_track_info(media: &mut PlaybackMedia, original: &MediaInfo) {
    if media.tracks.is_empty() {
        media.tracks.clone_from(&original.tracks);
    }
    if media.text_track_style.is_none() {
        media
            .text_track_style
            .clone_from(&original.text_track_style);
    }
}

fn receiver_error(failure: &MediaResolveError, request_id: i64) -> Option<Value> {
    let mut reply = serde_json::to_value(failure.response.as_deref()?).ok()?;
    reply["requestId"] = Value::from(request_id);
    Some(reply)
}

enum AppPlaybackCommand {
    Load(
        PlaybackMedia,
        vast::Deferred,
        Option<Box<cast_media::PreparedQueue>>,
    ),
    Resume(PlaybackMedia, i64),
    Metadata(String, MediaMetadata),
    Information(Box<MediaInfo>, bool),
    Status(StatusDelivery),
    Queue(i64, QueueOperation),
    Play,
    Pause,
    Tracks(vibecast_sdk::TrackUpdate),
    PlayWatchedBreak(bool),
    Seek(f64, Option<Vec<String>>),
    Stop,
}

/// The (spawned) result of resolving media for one LOAD request.
struct MediaResolved {
    deferred: vast::Deferred,
    generation: i64,
    session_id: String,
    request_id: i64,
    connection_id: u64,
    sender_id: String,
    player_preload: Option<Box<PlayerPreload>>,
    result: Result<PlaybackMedia, MediaResolveError>,
}

/// A unit of app-callback work run on a session's dedicated, ordered task so a
/// slow app (HTTP auth, token exchange, ...) never blocks the hub mailbox. Jobs
/// for one session run in the order the hub enqueues them.
enum AppJob {
    Display(DisplayState),
    SystemVolume(f64, bool),
    ResolveBreak(stitched::Resolution),
    BreakClipErrors(vibecast_sdk::BreakClipError, usize),
    Tracking(Vec<String>),
    Creatives(Value),
    Prepare(u64, Box<LoadRequest>),
    CancelPreload(u64),
    NextPage(QueueBoundary),
    MediaRequest(Sender, String, Value, Option<u64>),
    MediaResponse(Option<Sender>, Value),
    QueueItems(i64, Vec<cast_messages::QueueItem>),
    /// A sender connected to the app transport.
    SenderConnected {
        ctx: AppContext,
        sender_id: String,
    },
    SenderDisconnected {
        reason: DisconnectReason,
        ctx: AppContext,
        sender_id: String,
    },
    /// A custom-namespace message arrived.
    Message {
        ctx: AppContext,
        namespace: String,
        data: Value,
    },
    Seek(AppContext, f64, Option<i64>),
    /// Canonical playback state changed.
    PlaybackUpdate {
        ctx: AppContext,
        state: PlaybackState,
        raw_time: f64,
    },
    /// The session is being torn down (final job).
    Stop {
        ctx: AppContext,
    },
}

/// Drive one app session's callbacks in order, off the hub mailbox.
async fn run_app_session(
    app: Arc<dyn AppSession>,
    mut jobs: mpsc::Receiver<AppJob>,
    channel: Channel,
    ctx: AppContext,
    hub: mpsc::Sender<HubEvent>,
) {
    while let Some(job) = jobs.recv().await {
        match job {
            AppJob::Display(display) => app.on_display_state(&ctx, display).await,
            AppJob::SystemVolume(level, muted) => app.on_system_volume(&ctx, level, muted).await,
            AppJob::MediaRequest(sender, sender_id, data, queue_epoch) => {
                let id = cast_messages::extract_request_id(&data);
                let resume = data["type"] == "RESUME_SESSION";
                let store = data["type"] == "STORE_SESSION";
                // LOAD must wait for sender registration too. Its interceptor
                // runs once, on the separate cancellable resolution task.
                let result = if data["type"] == "LOAD" && !app.manages_queue() {
                    Ok(Some((data, None)))
                } else {
                    app.intercept_media_with_breaks(&ctx, Some(&sender_id), data)
                        .await
                };
                let outcome = match result {
                    Ok(Some((data, _))) if store && data["type"] == "SESSION_STATE" => {
                        Interception::Reply(data)
                    }
                    Ok(Some((mut data, breaks))) => {
                        let live_offset = if resume {
                            Coordinator::take_live_offset(&mut data)
                        } else {
                            None
                        };
                        Interception::Forward {
                            data,
                            breaks,
                            live_offset,
                        }
                    }
                    Ok(None) => Interception::Handled,
                    Err(failure) => {
                        Interception::Reply(receiver_error(&failure, id).unwrap_or_else(|| {
                            serde_json::json!(cast_messages::MediaInvalidRequestResponse::new(
                                id,
                                "INVALID_PARAMS"
                            ))
                        }))
                    }
                };
                let _ = hub
                    .send(HubEvent::Intercepted {
                        request_id: id,
                        outcome,
                        queue_epoch,
                        session_id: channel.id.clone(),
                        sender,
                    })
                    .await;
            }
            AppJob::Creatives(data) => app.vast_creatives(&ctx, data).await,
            AppJob::BreakClipErrors(error, count) => {
                for _ in 0..count {
                    app.on_break_clip_error(&ctx, error).await;
                }
            }
            AppJob::Tracking(urls) => {
                let urls = app.vast_tracking(&ctx, urls).await;
                if !urls.is_empty() {
                    tokio::spawn(vast::send(urls));
                }
            }
            AppJob::ResolveBreak(mut resolution) => {
                resolution.resolve(app.as_ref(), &ctx).await;
                let _ = hub
                    .send(HubEvent::BreakResolved(channel.id.clone(), resolution))
                    .await;
            }
            AppJob::Prepare(id, load) => {
                if let Some(mut media) = app
                    .prepare_preload(&ctx, id, &load)
                    .await
                    .filter(|m| !m.streams.is_empty())
                {
                    inherit_track_info(&mut media, &load.media);
                    let _ = hub
                        .send(HubEvent::Prepared(channel.id.clone(), id, Box::new(media)))
                        .await;
                }
            }
            AppJob::CancelPreload(id) => {
                app.finish_preload(&ctx, id, false).await;
            }
            AppJob::NextPage(boundary) => {
                let items = app.next_queue_items(&ctx, boundary.tail.0).await;
                let _ = hub.send(HubEvent::QueuePage(boundary, items)).await;
            }
            AppJob::QueueItems(id, items) => app.on_queue_items(&ctx, id, &items).await,
            AppJob::MediaResponse(target, data) => {
                if let Ok(Some(message)) = app.intercept_media(&ctx, None, data).await {
                    if let Some(sender) = target {
                        let _ = channel.reply(&sender, ns::MEDIA, &message).await;
                    } else {
                        let _ = channel.broadcast(ns::MEDIA, &message).await;
                    }
                }
            }
            AppJob::SenderConnected { ctx, sender_id } => {
                app.on_sender_connected(&ctx, &sender_id).await;
            }
            AppJob::SenderDisconnected {
                ctx,
                sender_id,
                reason,
            } => {
                app.on_sender_disconnected_with_reason(&ctx, &sender_id, reason)
                    .await;
            }
            AppJob::Message {
                ctx,
                namespace,
                data,
            } => {
                if app.on_message(&ctx, &namespace, &data).await == MessageDisposition::Unhandled {
                    tracing::debug!(namespace = %namespace, "app left message unhandled");
                }
            }
            AppJob::Seek(ctx, position, refill) => app.on_seek(&ctx, position, refill).await,
            AppJob::PlaybackUpdate {
                ctx,
                state,
                raw_time,
            } => app.on_timeline_update(&ctx, state, raw_time).await,
            AppJob::Stop { ctx } => {
                app.on_stop(&ctx).await;
                break;
            }
        }
    }
}

struct PlaybackRoutes {
    base: String,
    proxy: Arc<SessionProxy>,
}

impl PlaybackRoutes {
    fn register_caption(&self, raw: &str) -> Option<String> {
        let path = self.proxy.relay.register_public(raw)?;
        Some(format!("{}/{path}", self.base))
    }
}

// Keep the next manifest and its segments alive across handoff without
// touching the active load's routes. Aborting a resolver also drops its routes.
struct PlayerPreload {
    routes: Option<PlaybackRoutes>,
    session_id: String,
    id: u64,
    route: String,
    proxy: Arc<dyn ProxyRegistrar>,
    player: Arc<dyn Player>,
    payload: Option<vibecast_player_api::PlaybackMediaPayload>,
}

impl Drop for PlayerPreload {
    fn drop(&mut self) {
        if self.payload.is_some() {
            self.player.try_preload(PlayerCommand::Preload {
                session_id: self.session_id.clone(),
                preload_id: self.id,
                media: None,
            });
        }
        self.proxy.unregister_manifest(&self.route);
        self.proxy.unregister_license(&self.route);
    }
}

struct Preload {
    requested_start: Option<f64>,
    player: Option<Box<PlayerPreload>>,
    key: PreloadKey,
    media: Option<Box<PlaybackMedia>>,
}

/// Keep a missing-range seek pending until the decoder reaches the target.
struct Refill {
    autoplay: bool,
    decoder_start: Option<f64>,
    retried: bool,
}

/// A running app session registered as a Cast transport (id == transport id).
struct Session {
    channel: Channel,
    // Private protocol replies must not wait behind a blocked app interceptor.
    direct: Channel,
    system_volume: Volume,
    playing: bool,
    sender_ids: HashMap<Sender, String>,
    intercepting: HashSet<(Sender, i64)>,
    queue_epoch: u64,
    resolving: Option<tokio::task::JoinHandle<()>>,
    preload_id: u64,
    preload: Option<Preload>,
    routes: Option<PlaybackRoutes>,
    clock: crate::clock::PlayerClock,
    video_quality: Option<vibecast_sdk::VideoPlaybackQuality>,
    metrics: Option<(i64, Arc<cast_messages::PlaybackMetrics>)>,
    live_resume: Option<(i64, f64)>,
    refill: Option<Refill>,
    active_route: Option<Box<PlayerPreload>>,
    play_watched_break: bool,
    stitched: Option<stitched::Stitched>,
    app_key: String,
    app: Arc<dyn AppSession>,
    ctx: AppContext,
    coordinator: Coordinator,
    /// Ordered mailbox for this session's app callbacks (run off the hub task).
    jobs: mpsc::Sender<AppJob>,
    worker: tokio::task::JoinHandle<()>,
}

impl Session {
    fn output_volume(&self) -> PlayerCommand {
        PlayerCommand::Volume {
            session_id: self.channel.id.clone(),
            level: self.system_volume.level * self.coordinator.volume.level,
            muted: self.system_volume.muted || self.coordinator.volume.muted,
        }
    }

    fn buffer(&self) -> Option<Vec<vibecast_sdk::MediaBuffer>> {
        self.routes.as_ref()?.proxy.resource_buffer()
    }

    fn discard_preload(&mut self) {
        self.coordinator.prepared = None;
        if self.preload.take().is_some() {
            let _ = self.jobs.try_send(AppJob::CancelPreload(self.preload_id));
        }
    }

    fn update_preload(&mut self) {
        if self.coordinator.client_break.is_some() {
            return;
        }
        let target = self.coordinator.preload_target();
        if self.preload.as_ref().map(|p| p.key) == target {
            return;
        }
        self.discard_preload();
        if self.coordinator.player_state != PlayerState::Playing {
            return;
        }
        if let Some(key) = target {
            if let Some(load) = self.coordinator.preload_request() {
                self.preload_id += 1;
                let requested_start = load.current_time;
                if self
                    .jobs
                    .try_send(AppJob::Prepare(self.preload_id, Box::new(load)))
                    .is_ok()
                {
                    self.preload = Some(Preload {
                        requested_start,
                        key,
                        media: None,
                        player: None,
                    });
                }
            }
        }
    }

    async fn cancel_load(&mut self) {
        self.live_resume = None;
        self.refill = None;
        self.discard_preload();
        if let Some(task) = self.resolving.take() {
            task.abort();
        }
        self.coordinator.cancel_pending(&self.channel).await;
    }
}

/// Construction parameters for the hub.
pub struct HubConfig {
    /// Device identity.
    pub identity: DeviceIdentity,
    /// App registry.
    pub registry: AppRegistry,
    /// Player commands sink (the player bridge).
    pub player: Arc<dyn Player>,
    /// Session proxy registration (the player bridge).
    pub proxy: Arc<dyn ProxyRegistrar>,
    /// Shared HTTP client for apps and the license/manifest proxy.
    pub http: reqwest::Client,
    /// Base data directory.
    pub data_dir: PathBuf,
    /// User-Agent placed in each app session's `ReceiverContext`.
    pub user_agent: String,
    /// `CAST-DEVICE-CAPABILITIES` header value for app sessions.
    pub cast_device_capabilities: String,
    /// Capabilities of the player bound to this receiver.
    pub capabilities: PlayerCapabilities,
    /// Live settings scoped to the player bound to this receiver.
    pub player_settings: PlayerSettings,
}

/// The device hub actor.
pub struct DeviceHub {
    display: DisplayState,
    display_updates: Option<tokio::sync::watch::Receiver<DisplayState>>,
    prepared: Option<crate::PreparedApp>,
    identity: DeviceIdentity,
    registry: AppRegistry,
    player: Arc<dyn Player>,
    proxy: Arc<dyn ProxyRegistrar>,
    http: reqwest::Client,
    data_dir: PathBuf,
    user_agent: String,
    cast_device_capabilities: String,
    capabilities: PlayerCapabilities,
    player_settings: PlayerSettings,

    reports: mpsc::Receiver<PlayerReport>,
    events: mpsc::Receiver<HubEvent>,
    sessions: HashMap<String, Session>,
    self_tx: mpsc::Sender<HubEvent>,
}
impl DeviceHub {
    pub fn new(config: HubConfig, reports: mpsc::Receiver<PlayerReport>) -> Self {
        let (tx, rx) = mpsc::channel(128);
        let mut display_updates = config.player.display_updates();
        let display = display_updates
            .as_mut()
            .map(|updates| *updates.borrow_and_update())
            .unwrap_or_default();
        Self {
            display,
            display_updates,
            prepared: None,
            identity: config.identity,
            registry: config.registry,
            player: config.player,
            proxy: config.proxy,
            http: config.http,
            data_dir: config.data_dir,
            user_agent: config.user_agent,
            cast_device_capabilities: config.cast_device_capabilities,
            capabilities: config.capabilities,
            player_settings: config.player_settings,
            sessions: HashMap::new(),
            self_tx: tx,
            events: rx,
            reports,
        }
    }
}
#[async_trait]
impl Handler for DeviceHub {
    type Input = Input;
    fn supports(&self, id: &str) -> bool {
        self.registry.get(id).is_some()
            || self
                .registry
                .resolver
                .as_ref()
                .is_some_and(|r| r.supports(id))
    }
    fn prepare_launch(
        &self,
        id: &str,
        identity: &cast_receiver::LaunchIdentity,
    ) -> Option<cast_receiver::Preparation<Self>> {
        if self.registry.get(id).is_some() {
            return None;
        }
        let resolver = self.registry.resolver.clone()?;
        let id = id.to_owned();
        let player = self.capabilities.clone();
        let eme = self.player.eme();
        let identity = identity.clone();
        Some(Box::pin(async move {
            let prepared = resolver
                .prepare_launch(&id, &player, &identity, eme)
                .await?;
            Ok(
                Box::new(move |hub: &mut Self| hub.prepared = Some(prepared))
                    as cast_receiver::Activation<Self>,
            )
        }))
    }
    fn available(&self, _: &str) -> bool {
        true
    }
    fn display_state(&self) -> DisplayState {
        self.display
    }

    async fn next_input(&mut self) -> Input {
        tokio::select! {
            Some(display) = async {
                let updates = self.display_updates.as_mut()?;
                updates.changed().await.ok()?;
                Some(*updates.borrow_and_update())
            } => Input(HubEvent::Display(display)),
            Some(event)=self.events.recv()=>Input(event),
            Some(report)=self.reports.recv()=>Input(HubEvent::Report(report)),
        }
    }

    async fn input(&mut self, input: Input) {
        match input.0 {
            HubEvent::Display(display) => {
                if display != self.display {
                    self.display = display;
                    for session in self.sessions.values() {
                        let _ = session.jobs.send(AppJob::Display(display)).await;
                    }
                }
            }
            HubEvent::Intercepted {
                request_id,
                outcome,
                session_id,
                sender,
                queue_epoch,
            } => {
                let Some(session) = self.sessions.get_mut(&session_id) else {
                    return;
                };
                session.intercepting.remove(&(sender.clone(), request_id));
                let (data, breaks, live_offset) = match outcome {
                    Interception::Handled => return,
                    Interception::Reply(reply) => {
                        let _ = session.direct.reply(&sender, ns::MEDIA, &reply).await;
                        return;
                    }
                    Interception::Forward {
                        data,
                        breaks,
                        live_offset,
                    } => (data, breaks, live_offset),
                };
                if queue_epoch.is_some_and(|epoch| epoch != session.queue_epoch) {
                    let response = if matches!(data["type"].as_str(), Some("LOAD" | "QUEUE_LOAD")) {
                        serde_json::json!({"type":"LOAD_CANCELLED","requestId":request_id})
                    } else {
                        serde_json::json!(cast_messages::MediaInvalidRequestResponse::new(
                            request_id,
                            "INVALID_MEDIA_SESSION_ID"
                        ))
                    };
                    let _ = session.channel.reply(&sender, ns::MEDIA, &response).await;
                    return;
                }
                self.handle_media(&session_id, sender, data, breaks.as_deref(), live_offset)
                    .await;
            }
            HubEvent::RefillExpired(id, generation) => {
                if self
                    .sessions
                    .get(&id)
                    .is_some_and(|s| s.refill.is_some() && s.coordinator.generation == generation)
                {
                    self.player
                        .send(PlayerCommand::Stop {
                            session_id: id.clone(),
                        })
                        .await;
                    self.fail_load(&id, 0, "", 0, &MediaResolveError::internal("SEEK_TIMEOUT"))
                        .await;
                }
            }
            HubEvent::BreakResolved(id, resolution) => {
                if let Some(request) = self
                    .sessions
                    .get_mut(&id)
                    .and_then(|s| s.accept_break(resolution))
                {
                    self.next_clip(&id, request).await;
                }
            }
            HubEvent::QueuePage(boundary, result) => self.on_queue_page(boundary, result).await,
            HubEvent::Prepared(session_id, id, media) => {
                let Some(session) = self.sessions.get(&session_id) else {
                    return;
                };
                let Some(key) = session.preload.as_ref().map(|p| p.key) else {
                    return;
                };
                if id != session.preload_id || session.coordinator.preload_target() != Some(key) {
                    return;
                }
                let player = self.prepare_player(&session_id, id, &media);
                let session = self.sessions.get_mut(&session_id).unwrap();
                let preload = session.preload.as_mut().unwrap();
                preload.media = Some(media);
                preload.player = player;
                session.coordinator.prepared = Some(key);
                let status = session.coordinator.status_response(0);
                self.broadcast(&session_id, ns::MEDIA, &status).await;
            }
            HubEvent::Report(report) => self.on_report(report).await,
            HubEvent::MediaResolved(resolved) => self.on_media_resolved(resolved).await,
            HubEvent::AppPlayback(event) => self.on_app_playback(event).await,
        }
    }
    async fn launch(
        &mut self,
        request: &LaunchRequest,
        channel: Channel,
        volume: Volume,
    ) -> Result<Application, SessionError> {
        let registered = self.registry.get(&request.app_id);
        let (app_key, settings) = if let Some(provider) = &registered {
            let key = provider.manifest.app_key;
            (
                key,
                self.player_settings
                    .reader(key)
                    .await
                    .map_err(|_| SessionError::Rejected)?,
            )
        } else {
            (
                "dynamic",
                vibecast_settings::SettingsService::empty_reader(request.app_id.clone()),
            )
        };
        let session_id = channel.id.clone();
        let (credentials, credentials_type) = request.resolved_credentials();

        let data_dir = self.data_dir.join("apps").join(app_key);
        let _ = std::fs::create_dir_all(&data_dir);

        // The stored session context carries only data + a no-op sender; the
        // hub builds a fresh, sender-bound context per callback that can send.
        let ctx = AppContext::new(
            session_id.clone(),
            session_id.clone(),
            request.app_id.clone(),
            self.prepared
                .as_ref()
                .map_or_else(|| self.http.clone(), |app| app.http.clone()),
            ReceiverContext {
                friendly_name: self.identity.friendly_name.clone(),
                device_model: self.identity.device_model.clone(),
                device_id: self.identity.device_id.clone(),
                data_dir,
                user_agent: self.user_agent.clone(),
                cast_device_capabilities: self.cast_device_capabilities.clone(),
                capabilities: self.capabilities.clone(),
            },
            Arc::new(NoopSenderChannel),
        )
        .with_settings(settings)
        .with_playback_controller(Arc::new(HubPlaybackController {
            tx: self.self_tx.clone(),
            channel: channel.clone(),
        }));

        let (app, display_name, icon_url, mut namespaces) = if let Some(registered) = registered {
            let manifest = &registered.manifest;
            let app = registered
                .provider
                .launch(
                    &ctx,
                    LaunchCredentials {
                        credentials,
                        credentials_type,
                    },
                )
                .await
                .map_err(|_| SessionError::Rejected)?;
            (
                app,
                manifest.display_name.to_owned(),
                manifest.icon_url.map(str::to_string),
                manifest
                    .namespaces
                    .iter()
                    .map(|name| name.to_string())
                    .collect::<Vec<_>>(),
            )
        } else {
            let prepared = self.prepared.take().ok_or(SessionError::Rejected)?;
            (
                prepared.session,
                prepared.display_name,
                None,
                prepared.namespaces,
            )
        };
        tracing::info!(app_id=%request.app_id, app_key,session_id=%session_id,"app launched");
        channel.set_string_namespaces(app.string_namespaces());
        namespaces.retain(|name| name != ns::MEDIA);
        namespaces.sort();
        namespaces.push(ns::MEDIA.to_string());

        // Per-session callback task: app callbacks run here, in order, so a slow
        // app never blocks the hub mailbox.
        let (jobs_tx, jobs_rx) = mpsc::channel(32);
        let callback = ctx.clone().with_sender(Arc::new(HubSender {
            channel: channel.clone(),
            bound: None,
            alias: None,
            user_agent: None,
        }));
        let worker = tokio::spawn(run_app_session(
            app.clone(),
            jobs_rx,
            channel.clone(),
            callback,
            self.self_tx.clone(),
        ));
        let direct = channel.clone();
        let channel = if app.intercepts_media() {
            let jobs = jobs_tx.downgrade();
            channel.with_outbox(ns::MEDIA, move |target, data| {
                jobs.upgrade()
                    .ok_or(SessionError::Closed)?
                    .try_send(AppJob::MediaResponse(target, data))
                    .map_err(|_| SessionError::Busy)
            })
        } else {
            channel
        };

        // Reconcile changes made while an asynchronous receiver was starting.
        let _ = jobs_tx.send(AppJob::Display(self.display)).await;
        let _ = jobs_tx
            .send(AppJob::SystemVolume(volume.level, volume.muted))
            .await;
        let mut coordinator = Coordinator::new(Volume::default());
        coordinator.receiver_queue = app.manages_queue();
        if app.intercepts_media() {
            let jobs = jobs_tx.downgrade();
            coordinator.observe_queue(move |id, items| {
                if let Some(jobs) = jobs.upgrade() {
                    if let Ok(permit) = jobs.try_reserve() {
                        permit.send(AppJob::QueueItems(id, items.to_vec()));
                    }
                }
            });
        }
        coordinator.playback_rate_range = self.capabilities.playback_rate_range;
        coordinator.track_control = self.capabilities.track_control;
        let session = Session {
            channel,
            direct,
            system_volume: volume,
            playing: false,
            sender_ids: HashMap::new(),
            intercepting: HashSet::new(),
            queue_epoch: 0,
            resolving: None,
            preload_id: 0,
            preload: None,
            routes: None,
            clock: Default::default(),
            video_quality: None,
            metrics: None,
            live_resume: None,
            refill: None,
            active_route: None,
            play_watched_break: false,
            stitched: None,
            app_key: app_key.to_string(),
            app,
            ctx,
            coordinator,
            jobs: jobs_tx,
            worker,
        };
        self.sessions.insert(session_id, session);
        Ok(Application {
            display_name,
            icon_url,
            namespaces,
        })
    }

    async fn system_volume_changed(&mut self, volume: &Volume) {
        for session in self.sessions.values_mut() {
            session.system_volume = volume.clone();
            if session.playing {
                self.player.send(session.output_volume()).await;
            }
            let _ = session
                .jobs
                .send(AppJob::SystemVolume(volume.level, volume.muted))
                .await;
        }
    }

    async fn disconnected(&mut self, id: &str, sender: Sender, reason: DisconnectReason) {
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        session.coordinator.forget_sender(&sender);
        let Some(sender_id) = session.sender_ids.remove(&sender) else {
            return;
        };
        let ctx = Self::callback_context(session, None);
        let _ = session
            .jobs
            .send(AppJob::SenderDisconnected {
                ctx,
                sender_id,
                reason,
            })
            .await;
    }

    async fn event(&mut self, id: &str, event: Event) {
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        match event {
            Event::Connected(sender) => {
                // Transport source IDs are scoped to a connection. CAF sender
                // IDs must remain unique until the corresponding disconnect.
                if !session.sender_ids.contains_key(&sender) {
                    let mut sender_id = sender.id.clone();
                    while session.sender_ids.values().any(|id| id == &sender_id) {
                        sender_id.push_str(&format!("-{}", sender.connection));
                    }
                    session.sender_ids.insert(sender.clone(), sender_id.clone());
                    let ctx = Self::callback_context(session, Some(sender.clone()));
                    let _ = session
                        .jobs
                        .send(AppJob::SenderConnected { ctx, sender_id })
                        .await;
                }
                let _ = session
                    .channel
                    .reply(&sender, ns::MEDIA, &session.coordinator.status_response(0))
                    .await;
            }
            Event::Message {
                sender,
                namespace,
                data,
            } if namespace == ns::MEDIA => {
                if session.app.intercepts_media() {
                    let Some(sender_id) = session.sender_ids.get(&sender).cloned() else {
                        return;
                    };
                    // Reject retries before callbacks or queue invalidation can affect the original.
                    let request_id = cast_messages::extract_request_id(&data);
                    let key = (sender.clone(), request_id);
                    if session.coordinator.has_pending_request(&sender, request_id)
                        || session.intercepting.contains(&key)
                    {
                        let error = cast_messages::MediaInvalidRequestResponse::new(
                            request_id,
                            "DUPLICATE_REQUESTID",
                        );
                        let _ = session.direct.reply(&sender, ns::MEDIA, &error).await;
                        return;
                    }
                    let mut data = data;
                    let current = session.coordinator.media_session_id;
                    // Validate before queue invalidation or application callbacks. A stale
                    // STOP must not cancel a page fetch, even while the worker is blocked.
                    // The coordinator checks again after asynchronous interception.
                    let kind = data["type"].as_str().unwrap_or_default();
                    let session_id = data["mediaSessionId"].as_i64();
                    let stale = match kind {
                        "LOAD" | "QUEUE_LOAD" | "RESUME_SESSION" => false,
                        "STORE_SESSION" | "USER_ACTION" => {
                            data.get("mediaSessionId").is_some() && session_id != Some(current)
                        }
                        _ => session_id.is_some_and(|id| id != current),
                    };
                    let store = kind == "STORE_SESSION";
                    let snapshot = if store && !stale {
                        session.coordinator.transfer_load(&sender)
                    } else {
                        None
                    };
                    let malformed_stop = kind == "STOP" && session_id.is_none();
                    if stale || (store && snapshot.is_none()) || malformed_stop {
                        let reason = if malformed_stop {
                            "INVALID_PARAMS"
                        } else {
                            "INVALID_MEDIA_SESSION_ID"
                        };
                        let error =
                            cast_messages::MediaInvalidRequestResponse::new(request_id, reason);
                        let _ = session.direct.reply(&sender, ns::MEDIA, &error).await;
                        return;
                    }
                    if let Some(load) = snapshot {
                        // Replace any sender-supplied snapshot on a store request.
                        data["sessionState"] = serde_json::json!({"loadRequestData":load});
                    }
                    let kind = data["type"].as_str().unwrap_or_default();
                    // Invalidate outstanding page requests at receipt. The ordered
                    // worker may still be awaiting HTTP when another sender replaces the queue.
                    if matches!(kind, "LOAD" | "QUEUE_LOAD" | "RESUME_SESSION" | "STOP") {
                        session.queue_epoch += 1;
                    }
                    let queue_epoch = (session.app.manages_queue()
                        && (matches!(kind, "LOAD" | "RESUME_SESSION")
                            || kind.starts_with("QUEUE_")))
                    .then_some(session.queue_epoch);
                    if session
                        .jobs
                        .send(AppJob::MediaRequest(sender, sender_id, data, queue_epoch))
                        .await
                        .is_ok()
                        && request_id != 0
                    {
                        session.intercepting.insert(key);
                    }
                } else {
                    self.handle_media(id, sender, data, None, None).await;
                }
            }
            Event::Message {
                sender,
                namespace,
                data,
            } => {
                let ctx = Self::callback_context(session, Some(sender));
                let _ = session
                    .jobs
                    .send(AppJob::Message {
                        ctx,
                        namespace,
                        data,
                    })
                    .await;
            }
            Event::Disconnected(sender) => {
                self.disconnected(id, sender, DisconnectReason::Unknown)
                    .await
            }
            Event::Stopped => self.stop_session(id).await,
        }
    }
}
impl DeviceHub {
    async fn stop_session(&mut self, session_id: &str) {
        let Some(mut session) = self.sessions.remove(session_id) else {
            return;
        };
        session.cancel_load().await;
        tracing::info!(session_id = %session_id, app_key = %session.app_key, "stopping session");
        if session.playing {
            self.player
                .send(PlayerCommand::Stop {
                    session_id: session_id.to_string(),
                })
                .await;
        }
        self.unregister_proxies(session_id);
        // Drain callbacks while the old session can still broadcast its last update.
        let ctx = Self::callback_context(&session, None);
        let mut worker = session.worker;
        let drain = async {
            let _ = session.jobs.send(AppJob::Stop { ctx }).await;
            let _ = (&mut worker).await;
        };
        if tokio::time::timeout(std::time::Duration::from_secs(3), drain)
            .await
            .is_err()
        {
            worker.abort();
        }
    }

    async fn load_player(&self, id: &str, media: vibecast_player_api::PlaybackMediaPayload) {
        self.player
            .send(PlayerCommand::Load {
                session_id: id.into(),
                media,
            })
            .await;
        let output = self.sessions[id].output_volume();
        // Leave the player's own output settings alone on an untouched receiver.
        if !matches!(
            output,
            PlayerCommand::Volume {
                level: 1.0,
                muted: false,
                ..
            }
        ) {
            self.player.send(output).await;
        }
    }

    async fn handle_media(
        &mut self,
        id: &str,
        sender: Sender,
        data: Value,
        breaks: Option<&[String]>,
        live_offset: Option<f64>,
    ) {
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        let envelope =
            matches!(data["type"].as_str(), Some("LOAD" | "QUEUE_LOAD")).then(|| data.clone());
        let Some(cmd) = session
            .coordinator
            .handle_with_breaks(&session.channel, &sender, data, breaks)
            .await
        else {
            session.update_preload();
            return;
        };
        match cmd {
            Command::Load(mut load) => {
                if live_offset.is_some() {
                    // Start at the edge even when a queued item has a start time.
                    load.current_time = None;
                }
                session.live_resume = live_offset
                    .filter(|t| *t < 0.)
                    .map(|t| (session.coordinator.generation, t));
                if envelope.is_some()
                    && session.app.intercepts_media()
                    && session.sender_ids.contains_key(&sender)
                {
                    session.coordinator.set_transfer_owner(sender.clone());
                }
                self.media_load(sender.connection, id, &sender.id, load, envelope)
                    .await
            }
            Command::Play(r) => self.set_playing(id, r, true).await,
            Command::Pause(r) => self.set_playing(id, r, false).await,
            Command::SkipAd(r) => {
                session.track_skip();
                self.next_clip(id, r).await
            }
            Command::Seek(r, time, resume) => {
                let autoplay =
                    resume.unwrap_or(session.coordinator.player_state != PlayerState::Paused);
                if session.start_break(time, stitched::Trigger::Seek, autoplay, breaks) {
                    self.resolve_break(id, r).await;
                } else {
                    self.seek(id, r, time, resume).await;
                }
            }
            Command::Rate(r) | Command::Tracks(r) => {
                let coordinator = &session.coordinator;
                let command = if matches!(cmd, Command::Rate(_)) {
                    PlayerCommand::Rate {
                        session_id: id.into(),
                        playback_rate: coordinator.playback_rate,
                    }
                } else {
                    PlayerCommand::Tracks {
                        added_tracks: vec![],
                        session_id: id.into(),
                        active_track_ids: coordinator.player_track_ids(),
                        text_track_style: coordinator
                            .current_media
                            .as_ref()
                            .and_then(|media| media.text_track_style.clone()),
                    }
                };
                let response = coordinator.status_response(r);
                self.player.send(command).await;
                self.broadcast(id, ns::MEDIA, &response).await;
            }
            Command::Stop(r) => self.stop_playback(id, r).await,
            Command::Volume(_) => {
                self.player.send(session.output_volume()).await;
                self.notify_app(id).await;
            }
        }
    }
    /// Apply a coordinator mutation and broadcast the resulting status. The
    /// caller then drives the player and notifies the app.
    async fn transition(
        &mut self,
        transport: &str,
        request_id: i64,
        mutate: impl FnOnce(&mut Coordinator),
    ) {
        let response = match self.sessions.get_mut(transport) {
            Some(session) => {
                mutate(&mut session.coordinator);
                session.update_preload();
                session.coordinator.status_response(request_id)
            }
            None => return,
        };
        self.broadcast(transport, ns::MEDIA, &response).await;
    }

    async fn send_play_state(&self, id: &str, play: bool) {
        let session_id = id.to_owned();
        self.player
            .send(if play {
                PlayerCommand::Play { session_id }
            } else {
                PlayerCommand::Pause { session_id }
            })
            .await;
    }

    async fn set_playing(&mut self, id: &str, request_id: i64, play: bool) {
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        if let Some(refill) = &mut session.refill {
            // Remember changes while fetching. Only command an open decoder.
            refill.autoplay = play;
            let status = session.coordinator.status_response(request_id);
            if session.playing {
                self.send_play_state(id, play).await;
            }
            self.broadcast(id, ns::MEDIA, &status).await;
            return;
        }
        let c = &session.coordinator;
        if play && c.player_state == PlayerState::Paused {
            if let Some(range) = c.live_seekable_range.filter(|r| c.current_time < r.start) {
                self.seek(id, request_id, range.start, Some(true)).await;
                return;
            }
        }
        self.transition(id, request_id, |c| {
            c.player_state = if play {
                PlayerState::Playing
            } else {
                PlayerState::Paused
            };
            c.idle_reason = None;
        })
        .await;
        self.send_play_state(id, play).await;
        self.notify_app(id).await;
    }

    async fn seek(
        &mut self,
        session_id: &str,
        request_id: i64,
        position: f64,
        resume: Option<bool>,
    ) {
        let Some(session) = self.sessions.get_mut(session_id) else {
            return;
        };
        session.live_resume = None;
        let buffer = session.buffer();
        let position = if buffer.is_some() || session.refill.is_some() {
            session
                .coordinator
                .current_media
                .as_ref()
                .and_then(|m| m.duration)
                .map_or(position, |duration| position.min(duration))
        } else {
            position
        };
        if session.refill.is_some()
            || buffer.as_ref().is_some_and(|ranges| {
                !ranges
                    .iter()
                    .any(|r| r.start <= position && position < r.end)
                    && ranges.last().is_none_or(|r| position != r.end)
            })
        {
            let play = resume
                .or_else(|| session.refill.as_ref().map(|r| r.autoplay))
                .unwrap_or(session.coordinator.player_state != PlayerState::Paused);
            session.cancel_load().await;
            session.playing = false;
            session.refill = Some(Refill {
                autoplay: play,
                decoder_start: None,
                retried: false,
            });
            session.coordinator.generation += 1;
            let generation = session.coordinator.generation;
            let tx = self.self_tx.clone();
            let id = session_id.to_string();
            session.resolving = Some(tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                let _ = tx.send(HubEvent::RefillExpired(id, generation)).await;
            }));
            self.unregister_proxies(session_id);
            self.player
                .send(PlayerCommand::Stop {
                    session_id: session_id.into(),
                })
                .await;
            self.transition(session_id, request_id, |c| {
                c.current_time = position;
                c.buffered_until = None;
                c.player_state = PlayerState::Buffering;
                c.idle_reason = None;
            })
            .await;
            // The refill owns the waiting event. Mark the seek before reporting
            // buffering so the app cannot mistake it for a playback stall.
            let session = &self.sessions[session_id];
            let _ = session
                .jobs
                .send(AppJob::Seek(
                    Self::callback_context(session, None),
                    position,
                    Some(generation),
                ))
                .await;
            self.notify_app(session_id).await;
            return;
        }
        let start = buffer
            .as_ref()
            .and_then(|b| b.first())
            .map(|r| r.start)
            .or_else(|| session.coordinator.live_seekable_range.map(|r| r.start));
        let player_position = session.clock.seek(position, start);
        self.transition(session_id, request_id, |coordinator| {
            coordinator.buffered_until = None;
            coordinator.current_time = position;
            if let Some(play) = resume {
                coordinator.player_state = if play {
                    PlayerState::Playing
                } else {
                    PlayerState::Paused
                };
            }
            coordinator.idle_reason = None;
        })
        .await;
        self.player
            .send(PlayerCommand::Seek {
                session_id: session_id.to_string(),
                position: player_position,
            })
            .await;
        if let Some(play) = resume {
            self.send_play_state(session_id, play).await;
        }
        self.notify_app(session_id).await;
        if buffer.is_some() {
            let session = &self.sessions[session_id];
            let _ = session
                .jobs
                .send(AppJob::Seek(
                    Self::callback_context(session, None),
                    position,
                    None,
                ))
                .await;
        }
    }

    async fn stop_playback(&mut self, session_id: &str, request_id: i64) {
        if let Some(session) = self.sessions.get_mut(session_id) {
            session.cancel_load().await;
        }
        self.transition(session_id, request_id, |coordinator| {
            coordinator.resolved();
            coordinator.set_idle(Some(IdleReason::Cancelled));
        })
        .await;
        self.player
            .send(PlayerCommand::Stop {
                session_id: session_id.to_string(),
            })
            .await;
        if let Some(session) = self.sessions.get_mut(session_id) {
            session.playing = false;
            session.coordinator.clear_media();
        }
        self.unregister_proxies(session_id);
        self.notify_app(session_id).await;
    }

    async fn media_load(
        &mut self,
        conn_id: u64,
        transport: &str,
        source: &str,
        load: Box<LoadRequest>,
        envelope: Option<Value>,
    ) {
        let generation = self.sessions[transport].coordinator.generation;
        // Phase 2: resolve media off the mailbox and feed the result back. The
        // context is broadcast-capable so apps can push custom messages while
        // resolving (e.g. TV4's legacy snapshot).
        let (app, ctx) = match self.sessions.get(transport) {
            Some(session) => {
                let bound = (conn_id != 0 && session.app.intercepts_media()).then(|| Sender {
                    connection: conn_id,
                    id: source.to_owned(),
                });
                (session.app.clone(), Self::callback_context(session, bound))
            }
            None => return,
        };
        let self_tx = self.self_tx.clone();
        let session_id = transport.to_string();
        let sender_id = source.to_string();
        let request_id = load.request_id;
        let session = self.sessions.get_mut(transport).unwrap();
        session.refill = None;
        if let Some(previous) = session.resolving.take() {
            previous.abort();
        }
        let prepared = session
            .preload
            .as_mut()
            .filter(|p| {
                // A jump can override the queued position, including live edge → zero.
                envelope.is_none()
                    && p.requested_start == load.current_time
                    && session.coordinator.can_promote(p.key)
            })
            .and_then(|p| p.media.take());
        let preload_id = session.preload_id;
        let mut player_preload = None;
        if prepared.is_some() {
            session.coordinator.prepared = None;
            player_preload = session.preload.take().and_then(|p| p.player);
        } else {
            session.discard_preload();
        }
        session.resolving = Some(tokio::spawn(async move {
            let mut result = match (envelope, prepared) {
                (None, Some(media)) if app.finish_preload(&ctx, preload_id, true).await => {
                    Ok(*media)
                }
                (Some(data), _) => app.resolve_sender_load(&ctx, &load, data).await,
                (None, _) => {
                    player_preload = None;
                    app.resolve_media(&ctx, &load).await
                }
            };
            let deferred = if let Ok(media) = &mut result {
                if media.stream_type == vibecast_sdk::StreamType::Live {
                    media
                        .start_at_live_edge
                        .get_or_insert(load.current_time.is_none() && media.start_time == 0.0);
                }
                if media.ads.is_none() && load.media.ads.vmap_ads_request.is_some() {
                    media.ads = Some(load.media.ads.clone());
                }
                vast::schedule(media).await
            } else {
                Default::default()
            };
            let _ = self_tx
                .send(HubEvent::MediaResolved(MediaResolved {
                    deferred,
                    generation,
                    player_preload,
                    session_id,
                    request_id,
                    connection_id: conn_id,
                    sender_id,
                    result,
                }))
                .await;
        }));
    }

    async fn on_media_resolved(&mut self, resolved: MediaResolved) {
        let MediaResolved {
            deferred,
            player_preload,
            generation,
            session_id,
            request_id,
            connection_id,
            sender_id,
            result,
        } = resolved;
        if self
            .sessions
            .get(&session_id)
            .is_none_or(|s| s.coordinator.generation != generation)
        {
            tracing::debug!(session_id = %session_id, "media resolved for stopped session; dropping");
            return; // session stopped while resolving
        }

        self.sessions.get_mut(&session_id).unwrap().resolving = None;
        let media = match result {
            Ok(media) => media,
            Err(failure) => {
                self.fail_load(&session_id, connection_id, &sender_id, request_id, &failure)
                    .await;
                return;
            }
        };
        if media.streams.is_empty() {
            let failure = MediaResolveError::internal("INVALID_APP_MEDIA");
            self.fail_load(&session_id, connection_id, &sender_id, request_id, &failure)
                .await;
            return;
        }

        self.start_resolved_media(&session_id, request_id, media, player_preload, deferred)
            .await;
    }

    async fn on_app_playback(&mut self, event: AppPlaybackEvent) {
        let AppPlaybackEvent {
            session_id,
            command,
        } = event;
        let Some(session) = self.sessions.get_mut(&session_id) else {
            tracing::debug!(%session_id, "app playback command for stopped session; dropping");
            return;
        };

        match command {
            AppPlaybackCommand::Load(media, ..) | AppPlaybackCommand::Resume(media, _)
                if media.streams.is_empty() =>
            {
                tracing::warn!(%session_id, "app tried to load media without streams");
            }
            AppPlaybackCommand::Resume(mut media, generation) => {
                let Some(refill) = &session.refill else {
                    return;
                };
                if generation != session.coordinator.generation || session.playing {
                    return;
                }
                // Only replace the physical decoder input. Keep Cast item,
                // queue, metadata and timeline intact across the seek.
                media.autoplay = refill.autoplay;
                media.start_time = session.coordinator.current_time;
                media.session_id.clone_from(&session_id);
                let (_, mut payload, routes) =
                    self.attach_proxies(&session_id, &session_id, generation, media);
                let session = self.sessions.get_mut(&session_id).unwrap();
                session.routes = routes;
                session.playing = true;
                payload.load_id = Some(generation);
                payload.playback_rate = session.coordinator.playback_rate;
                if session.coordinator.track_control
                    && !session.coordinator.active_track_ids.is_empty()
                {
                    payload.active_track_ids = Some(session.coordinator.player_track_ids());
                }
                let origin = session.buffer().and_then(|b| b.first().map(|r| r.start));
                payload.start_time = session.clock.seek(payload.start_time, origin);
                session.refill.as_mut().unwrap().decoder_start = Some(payload.start_time);
                self.load_player(&session_id, payload).await;
            }
            AppPlaybackCommand::Load(media, deferred, queue) => {
                session.queue_epoch += 1;
                session.cancel_load().await;
                if let Some(queue) = queue {
                    session.coordinator.begin_app_queue(*queue);
                } else {
                    session.coordinator.begin_app_load();
                }
                self.start_resolved_media(&session_id, 0, media, None, deferred)
                    .await;
            }
            AppPlaybackCommand::Metadata(..) | AppPlaybackCommand::Information(..) => {
                let coordinator = &mut session.coordinator;
                let Some(info) = coordinator.current_media.as_mut() else {
                    return;
                };
                if coordinator.player_state == PlayerState::Idle {
                    return;
                }
                let previous = info.metadata.clone();
                let broadcast = match command {
                    AppPlaybackCommand::Metadata(id, update) if id == info.content_id => {
                        let current = info.metadata.get_or_insert_with(Default::default);
                        current.title = update.title.or(current.title.take());
                        current.subtitle = update.subtitle.or(current.subtitle.take());
                        if !update.images.is_empty() {
                            current.images = update.images;
                        }
                        if previous == info.metadata {
                            return;
                        }
                        true
                    }
                    AppPlaybackCommand::Information(update, broadcast)
                        if update.content_id == info.content_id =>
                    {
                        info.ads = update.ads;
                        info.metadata = update.metadata;
                        info.duration = update.duration.or(info.duration);
                        info.start_absolute_time =
                            update.start_absolute_time.or(info.start_absolute_time);
                        info.custom_data = update.custom_data;
                        info.entity = update.entity.or(info.entity.take());
                        broadcast
                    }
                    _ => return,
                };
                if previous != info.metadata {
                    let current = info.metadata.clone().unwrap_or_default();
                    self.player
                        .send(PlayerCommand::Metadata {
                            session_id: session_id.clone(),
                            title: current.title,
                            subtitle: current.subtitle,
                            images: current.images,
                        })
                        .await;
                }
                coordinator.sync_queue_metadata();
                if broadcast {
                    let status = coordinator.status_response(0);
                    self.broadcast(&session_id, ns::MEDIA, &status).await;
                }
            }
            AppPlaybackCommand::Queue(id, edit) => {
                if id != session.coordinator.media_session_id {
                    return;
                }
                use serde_json::json;
                let mut data = match edit {
                    QueueOperation::Insert {
                        items,
                        insert_before,
                    } => json!({"type":"QUEUE_INSERT","items":items,"insertBefore":insert_before}),
                    QueueOperation::Remove { item_ids } => {
                        json!({"type":"QUEUE_REMOVE","itemIds":item_ids})
                    }
                    QueueOperation::Update { items } => {
                        json!({"type":"QUEUE_UPDATE","items":items})
                    }
                    QueueOperation::Metadata { container_metadata } => {
                        session
                            .coordinator
                            .set_container_metadata(container_metadata);
                        let status = session.coordinator.status_response(0);
                        self.broadcast(&session_id, ns::MEDIA, &status).await;
                        return;
                    }
                    QueueOperation::Limit { enabled } => {
                        session.coordinator.limit_queue_status = enabled;
                        return;
                    }
                };
                data["mediaSessionId"] = json!(id);
                data["requestId"] = json!(0);
                self.handle_media(
                    &session_id,
                    Sender {
                        connection: 0,
                        id: String::new(),
                    },
                    data,
                    None,
                    None,
                )
                .await;
            }
            AppPlaybackCommand::Status(delivery) => {
                let status = session.coordinator.status_message(
                    delivery.request_id,
                    delivery.include_media,
                    delivery.include_queue_items,
                    delivery.custom_data,
                );
                if let Some(target) = delivery.sender_id {
                    if let Some((sender, _)) =
                        session.sender_ids.iter().find(|(_, id)| **id == target)
                    {
                        let _ = session.channel.reply(sender, ns::MEDIA, &status).await;
                    }
                } else {
                    let _ = session.channel.broadcast(ns::MEDIA, &status).await;
                }
            }
            AppPlaybackCommand::Tracks(update) => {
                let c = &mut session.coordinator;
                if c.media_session_id != update.media_session_id || !session.playing {
                    return;
                }
                let mut added_tracks = update.tracks.clone();
                for track in &mut added_tracks {
                    let Some(url) = track
                        .track_content_id
                        .as_deref()
                        .and_then(|raw| session.routes.as_ref()?.register_caption(raw))
                    else {
                        return;
                    };
                    track.track_content_id = Some(url);
                }
                if !c.update_tracks(
                    update.item_id,
                    &update.tracks,
                    update.active_track_ids,
                    update.text_track_style,
                ) {
                    return;
                }
                let text_track_style = c
                    .current_media
                    .as_ref()
                    .and_then(|m| m.text_track_style.clone());
                if let Some(stitched) = &mut session.stitched {
                    stitched.main.tracks.extend_from_slice(&added_tracks);
                    stitched.main.text_track_style.clone_from(&text_track_style);
                }
                let command = PlayerCommand::Tracks {
                    session_id: session_id.clone(),
                    added_tracks,
                    active_track_ids: c.player_track_ids(),
                    text_track_style,
                };
                let response = c.status_response(0);
                self.player.send(command).await;
                self.broadcast(&session_id, ns::MEDIA, &response).await;
            }
            AppPlaybackCommand::PlayWatchedBreak(enabled) => session.play_watched_break = enabled,
            AppPlaybackCommand::Play => self.set_playing(&session_id, 0, true).await,
            AppPlaybackCommand::Pause => self.set_playing(&session_id, 0, false).await,
            AppPlaybackCommand::Seek(position, breaks) => {
                let raw = session
                    .coordinator
                    .seek_with_breaks(position, breaks.as_deref());
                let autoplay = session.coordinator.player_state != PlayerState::Paused;
                if session.start_break(raw, stitched::Trigger::Seek, autoplay, breaks.as_deref()) {
                    self.resolve_break(&session_id, 0).await;
                } else {
                    self.seek(&session_id, 0, raw, None).await;
                }
            }
            AppPlaybackCommand::Stop => self.stop_playback(&session_id, 0).await,
        }
    }

    async fn start_resolved_media(
        &mut self,
        session_id: &str,
        request_id: i64,
        mut media: PlaybackMedia,
        mut prepared: Option<Box<PlayerPreload>>,
        deferred: vast::Deferred,
    ) {
        media.session_id = session_id.to_string();
        // Keep the attachment across seek refills, even while the proxy is unregistered.
        let session = self.sessions.get_mut(session_id).unwrap();
        session.ctx.presentation_id = match media.streams.as_slice() {
            [vibecast_sdk::PlaybackStream {
                source: vibecast_sdk::StreamSource::Files(files),
                ..
            }] => files.0.presentation_id().map(Arc::from),
            _ => None,
        };
        let coordinator = &session.coordinator;
        let load_id = coordinator.generation;
        if let Some(original) = &coordinator.current_media {
            inherit_track_info(&mut media, original);
        }
        let gapless = self.player.supports_gapless_audio()
            && coordinator.allows_gapless()
            && coordinator.playback_rate == 1.0
            && is_progressive_audio(&media);
        let preload_id = prepared
            .as_ref()
            .and_then(|p| std::num::NonZeroU64::new(p.id));
        self.unregister_proxies(session_id);
        let (media, mut payload, routes) =
            if let Some(payload) = prepared.as_mut().and_then(|p| p.payload.take()) {
                let routes = prepared.as_mut().and_then(|p| p.routes.take());
                self.sessions.get_mut(session_id).unwrap().active_route = prepared;
                (media, payload, routes)
            } else {
                self.attach_proxies(session_id, session_id, load_id, media)
            };
        payload.gapless = gapless;
        let session = self.sessions.get_mut(session_id).unwrap();
        session.routes = routes;
        session.clock = Default::default();
        payload.preload_id = preload_id;
        payload.load_id = Some(load_id);

        tracing::info!(
            session_id = %session_id,
            request_id,
            streams = media.streams.len(),
            stream_type = ?media.stream_type,
            "media resolved"
        );

        // Phase 3 + 4: broadcast resolved LOADING, then BUFFERING, then load.
        let (loading, buffering) = match self.sessions.get_mut(session_id) {
            Some(session) => {
                let coordinator = &mut session.coordinator;
                let mut info = media_info(&media);
                if let Some(original) = &coordinator.current_media {
                    if media.ads.is_none() {
                        info.ads.clone_from(&original.ads);
                    }
                    info.entity.clone_from(&original.entity);
                    info.start_absolute_time =
                        info.start_absolute_time.or(original.start_absolute_time);
                    if let Some(metadata) = &original.metadata {
                        let mut merged = metadata.clone();
                        if let Some(resolved) = info.metadata.take() {
                            merged.title = resolved.title.or(merged.title);
                            merged.subtitle = resolved.subtitle.or(merged.subtitle);
                            if !resolved.images.is_empty() {
                                merged.images = resolved.images;
                            }
                        }
                        info.metadata = Some(merged);
                    }
                }
                coordinator.playback_rate_range = self.capabilities.playback_rate_range;
                if coordinator.playback_rate_range.is_none() {
                    coordinator.playback_rate = 1.0;
                }
                payload.playback_rate = coordinator.playback_rate;
                if coordinator.track_control {
                    payload.active_track_ids = coordinator.initial_tracks();
                }
                coordinator.resolved();
                session.playing = true;
                payload.start_time = cast_media::stream_time(&info.ads, media.start_time);
                session.prepare_stitched(&mut payload, &mut info.ads, deferred);
                let coordinator = &mut session.coordinator;
                coordinator.current_media = Some(info.clone());
                coordinator.sync_queue_metadata();
                coordinator.current_time = payload.start_time;
                let loading = coordinator.loading_response(request_id, &info);
                coordinator.player_state = PlayerState::Buffering;
                coordinator.idle_reason = None;
                let buffering = coordinator.status_response(request_id);
                (loading, buffering)
            }
            None => return,
        };
        self.broadcast(session_id, ns::MEDIA, &loading).await;
        self.broadcast(session_id, ns::MEDIA, &buffering).await;
        if let Some(session) = self.sessions.get_mut(session_id) {
            if session.start_break(
                payload.start_time,
                stitched::Trigger::Load,
                payload.autoplay,
                None,
            ) {
                self.resolve_break(session_id, 0).await;
                return;
            }
        }

        self.load_player(session_id, payload).await;
        self.notify_app(session_id).await;
    }

    fn prepare_player(
        &self,
        session_id: &str,
        id: u64,
        media: &PlaybackMedia,
    ) -> Option<Box<PlayerPreload>> {
        let first = media.streams.first()?;
        let coordinator = &self.sessions[session_id].coordinator;
        let gapless = self.player.supports_gapless_audio()
            && coordinator.allows_gapless()
            && coordinator.playback_rate == 1.0
            && media.autoplay
            && media.start_time == 0.0
            && is_progressive_audio(media);
        if !gapless
            && (!self.player.supports_preload()
                || first.drm.is_some()
                || crate::proxy::manifest_kind_for(first).is_none())
        {
            return None;
        }
        let route = format!("{session_id}-preload-{id}");
        let generation = self.sessions[session_id].coordinator.generation + 1;
        let (_, mut payload, routes) =
            self.attach_proxies(session_id, &route, generation, media.clone());
        if let Some(ads) = &media.ads {
            payload.start_time = cast_media::stream_time(ads, media.start_time);
        } else if let Some(next) = coordinator.preload_request() {
            payload.start_time = cast_media::stream_time(&next.media.ads, media.start_time);
        }
        // Direct segment retries would waste the prefetch on CORS-restricted origins.
        let first = payload.streams.first_mut()?;
        payload.gapless = gapless;
        if !gapless {
            if let Some(url) = first.relay_url.take() {
                first.url = url;
            }
        }
        self.player.try_preload(PlayerCommand::Preload {
            session_id: session_id.into(),
            preload_id: id,
            media: Some(Box::new(payload.clone())),
        });
        Some(Box::new(PlayerPreload {
            routes,
            session_id: session_id.into(),
            id,
            route,
            player: self.player.clone(),
            proxy: self.proxy.clone(),
            payload: Some(payload),
        }))
    }

    fn attach_proxies(
        &self,
        session_id: &str,
        route: &str,
        media_session_id: i64,
        mut media: PlaybackMedia,
    ) -> (
        PlaybackMedia,
        vibecast_player_api::PlaybackMediaPayload,
        Option<PlaybackRoutes>,
    ) {
        let (manifest_routes, license_routes) = collect_routes(&media);
        let has_manifest = !manifest_routes.is_empty();
        let has_license = !license_routes.is_empty();
        if !has_manifest && !has_license {
            return (media.clone(), to_payload(&media), None);
        }
        let Some(session) = self.sessions.get(session_id) else {
            return (media.clone(), to_payload(&media), None);
        };
        let mut proxy = SessionProxy::new(
            session.app.clone(),
            Self::callback_context(session, None),
            manifest_routes,
            license_routes,
        );
        proxy.network = media.network;
        let proxy = Arc::new(proxy);
        let manifest_base =
            has_manifest.then(|| self.proxy.register_manifest(route, proxy.clone()));
        let license_base = has_license.then(|| self.proxy.register_license(route, proxy.clone()));
        rewrite_streams(
            &mut media,
            manifest_base.as_deref(),
            license_base.as_deref(),
            media_session_id,
        );
        let mut payload = to_payload(&media);
        let routes = manifest_base.map(|base| PlaybackRoutes {
            base,
            proxy: proxy.clone(),
        });
        if let Some(relay) = &routes {
            let base = &relay.base;
            // Sidecar captions are a separate origin and must never inherit the
            // stream's authentication headers.
            for track in &mut payload.tracks {
                if track.kind == cast_messages::TrackType::Text {
                    track.track_content_id = track
                        .track_content_id
                        .as_deref()
                        .and_then(|raw| relay.register_caption(raw));
                }
            }
            for (index, stream) in payload.streams.iter_mut().enumerate() {
                use vibecast_player_api::{manifest_route_suffix, ManifestKind, RouteId};
                let id = RouteId::manifest(index);
                let route = &proxy.manifest_routes[&id];
                if let crate::proxy::ManifestSource::Files { prefix, files } = &route.source {
                    stream.eme = files
                        .0
                        .eme_attachment()
                        .map(|(document, element_id, keys_id)| {
                            vibecast_player_api::eme::backend::Attachment {
                                document_id: document.to_owned(),
                                element_id,
                                keys_id,
                            }
                        });
                    stream.url = format!("{base}/media/{prefix}{}", files.0.entry());
                    stream.headers.clear();
                    continue;
                }
                if let crate::proxy::ManifestSource::Media { key, .. } = &route.source {
                    stream.url = format!("{base}/media/{key}");
                    stream.headers.clear();
                    continue;
                }
                let relay = if route.kind == ManifestKind::Unknown {
                    format!("{base}/{}", proxy.relay.register(&stream.url, route))
                } else {
                    format!(
                        "{base}/{id}.relay{}?v={media_session_id}",
                        manifest_route_suffix(route.kind)
                    )
                };
                if !stream.headers.is_empty()
                    || media
                        .network
                        .is_some_and(|h| h.segment_request || h.segment_response)
                {
                    stream.url = relay;
                    stream.headers.clear();
                } else {
                    stream.relay_url = Some(relay);
                }
            }
        }
        (media, payload, routes)
    }

    async fn fail_load(
        &mut self,
        session_id: &str,
        conn_id: u64,
        sender_id: &str,
        request_id: i64,
        failure: &MediaResolveError,
    ) {
        tracing::warn!(
            session = %session_id,
            reason = %failure.reason(),
            detail = ?failure.detail_code,
            retryable = failure.retryable,
            "load failed"
        );
        let (failed, status) = match self.sessions.get_mut(session_id) {
            Some(session) => {
                let coordinator = &mut session.coordinator;
                coordinator.set_idle(Some(IdleReason::Error));
                session.refill = None;
                session.playing = false;
                coordinator.clear_media();
                (
                    receiver_error(failure, request_id).unwrap_or_else(|| {
                        serde_json::json!(LoadFailedResponse::new(request_id, failure.reason()))
                    }),
                    coordinator.status_response(0),
                )
            }
            None => return,
        };
        self.unregister_proxies(session_id);
        if sender_id.is_empty() {
            self.broadcast(session_id, ns::MEDIA, &failed).await;
        } else {
            self.send_to(conn_id, session_id, sender_id, ns::MEDIA, &failed)
                .await;
        }
        self.broadcast(session_id, ns::MEDIA, &status).await;
        self.notify_app(session_id).await;
    }

    // -- player reports ---------------------------------------------------

    async fn on_report(&mut self, mut report: PlayerReport) {
        let session_id = report.session_id().to_string();
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return;
        };
        if !session.playing
            || session.coordinator.loading
            || report
                .load_id()
                .is_some_and(|id| id != session.coordinator.generation)
        {
            return;
        }
        if let PlayerReport::State {
            load_id: Some(id),
            metrics,
            ..
        } = &mut report
        {
            if let Some(mut sample) = metrics.take() {
                if let Some(choices) = &mut sample.switch_history {
                    choices.drain(..choices.len().saturating_sub(128));
                    for choice in choices {
                        if choice.kind == cast_messages::media::TrackChoiceType::Text {
                            choice.bandwidth = None;
                        }
                    }
                } else if let Some((previous_id, previous)) = &mut session.metrics {
                    if *previous_id == *id {
                        sample.switch_history = Arc::make_mut(previous).switch_history.take();
                    }
                }
                session.metrics = Some((*id, Arc::from(sample)));
            }
        }
        if let PlayerReport::State {
            load_id: Some(id),
            video_quality: Some(q),
            ..
        } = &report
        {
            if q.dropped_video_frames <= q.total_video_frames
                && q.corrupted_video_frames
                    .is_none_or(|n| n <= q.total_video_frames)
            {
                session.video_quality = Some(vibecast_sdk::VideoPlaybackQuality {
                    load_id: *id,
                    total_video_frames: q.total_video_frames,
                    dropped_video_frames: q.dropped_video_frames,
                    corrupted_video_frames: q.corrupted_video_frames,
                });
            }
        }
        if session.coordinator.client_break.is_some() {
            self.clip_report(&session_id, report).await;
            return;
        }
        match report {
            PlayerReport::State {
                player_state,
                current_time,
                window_relative,
                duration,
                idle_reason,
                live_seekable_range,
                video_info,
                buffered_until,
                playback_rate_range,
                ..
            } => {
                if let Some(refill) = &mut session.refill {
                    if player_state == PlayerState::Buffering {
                        return;
                    }
                    // A load can apply the position before the stream is seekable.
                    // Retry at most once on readiness. Ignore queued startup samples
                    // until within one reporting interval of the requested position.
                    if let Some(position) = refill.decoder_start.filter(|t| {
                        player_state != PlayerState::Idle && (current_time - t).abs() > 1.0
                    }) {
                        if !refill.retried {
                            refill.retried = true;
                            self.player
                                .send(PlayerCommand::Seek {
                                    session_id,
                                    position,
                                })
                                .await;
                        }
                        return;
                    }
                    session.refill = None;
                    if let Some(timer) = session.resolving.take() {
                        timer.abort();
                    }
                }
                // An expanding playlist can look live to the decoder even for VOD.
                let buffer = session.buffer();
                let reported = live_seekable_range
                    .filter(|r| r.start >= 0.0 && r.start <= r.end && r.end.is_finite());
                let c = &mut session.coordinator;
                c.live_seekable_range = if buffer.is_some() {
                    None
                } else {
                    reported.or_else(|| {
                        if c.current_media.as_ref()?.stream_type != vibecast_sdk::StreamType::Live {
                            return None;
                        }
                        session.routes.as_ref()?.proxy.hls_range()
                    })
                };
                let start = buffer
                    .as_ref()
                    .and_then(|b| b.first())
                    .map(|r| r.start)
                    .or_else(|| c.live_seekable_range.map(|r| r.start));
                let offset = session.clock.offset(
                    window_relative,
                    current_time,
                    c.current_time,
                    start,
                    reported.map(|r| r.start),
                );
                let current_time = current_time + offset;
                // Resolve once against the destination's first ready window.
                if matches!(player_state, PlayerState::Playing | PlayerState::Paused) {
                    let target = session
                        .live_resume
                        .take()
                        .filter(|(generation, _)| *generation == c.generation)
                        .and_then(|(_, offset)| c.live_resume_position(offset));
                    if let Some(target) = target.filter(|&t| t != current_time) {
                        let position = session.clock.seek(target, start);
                        self.player
                            .send(PlayerCommand::Seek {
                                session_id,
                                position,
                            })
                            .await;
                        return;
                    }
                }
                let duration =
                    duration.filter(|_| buffer.is_none() && c.live_seekable_range.is_none());
                if let (Some(stitched), Some(info)) = (&mut session.stitched, &mut c.current_media)
                {
                    if info.stream_type != vibecast_sdk::StreamType::Live
                        && stitched.deferred.expand(&mut info.ads, duration)
                    {
                        c.sync_queue_metadata();
                    }
                }
                let finished =
                    player_state == PlayerState::Idle && idle_reason == Some(IdleReason::Finished);
                if (player_state == PlayerState::Playing || finished)
                    && session.start_break(
                        current_time,
                        if finished {
                            stitched::Trigger::End
                        } else {
                            stitched::Trigger::Progress
                        },
                        true,
                        None,
                    )
                {
                    self.resolve_break(&session_id, 0).await;
                    return;
                }
                session.coordinator.buffered_until = buffered_until
                    .map(|t| t + offset)
                    .filter(|t| t.is_finite() && *t >= current_time);
                let coordinator = &mut session.coordinator;
                coordinator.set_video_info(video_info);
                if let Some([min, max]) = playback_rate_range {
                    coordinator.playback_rate_range =
                        (min > 0 && min <= 100 && max >= 100).then_some([min, max]);
                }
                tracing::debug!(
                    session_id = %session_id,
                    state = ?player_state,
                    current_time,
                    ?duration,
                    ?idle_reason,
                    "player report"
                );
                self.apply_state(
                    &session_id,
                    player_state,
                    current_time,
                    duration,
                    idle_reason,
                    true,
                )
                .await;
            }
            PlayerReport::Tracks {
                tracks,
                active_track_ids,
                ..
            } => {
                let c = &mut session.coordinator;
                if c.report_tracks(tracks, active_track_ids.clone()) {
                    let selected = c.player_track_ids();
                    if selected.len() != active_track_ids.len()
                        || selected.iter().any(|id| !active_track_ids.contains(id))
                    {
                        self.player
                            .send(PlayerCommand::Tracks {
                                session_id: session_id.clone(),
                                added_tracks: vec![],
                                active_track_ids: selected,
                                text_track_style: c
                                    .current_media
                                    .as_ref()
                                    .and_then(|m| m.text_track_style.clone()),
                            })
                            .await;
                    }
                    let status = c.status_response(0);
                    self.broadcast(&session_id, ns::MEDIA, &status).await;
                }
            }
            PlayerReport::Error { code, .. } => {
                tracing::warn!(session = %session_id, %code, "player error");
                let current_time = session.coordinator.current_time;
                self.apply_state(
                    &session_id,
                    PlayerState::Idle,
                    current_time,
                    None,
                    Some(IdleReason::Error),
                    false,
                )
                .await;
            }
        }
    }

    async fn on_queue_page(
        &mut self,
        boundary: QueueBoundary,
        result: Result<Vec<cast_messages::QueueItem>, MediaResolveError>,
    ) {
        let id = &boundary.session_id;
        let Some(session) = self.sessions.get(id) else {
            return;
        };
        let coordinator = &session.coordinator;
        if coordinator.generation != boundary.generation {
            return;
        }
        let mut reason = IdleReason::Finished;
        if session.queue_epoch == boundary.epoch && coordinator.queue_tail() == Some(boundary.tail)
        {
            match result {
                Ok(items) if !items.is_empty() => {
                    let data = serde_json::json!({"type":"QUEUE_INSERT","requestId":0,
                        "mediaSessionId":coordinator.media_session_id,"sequenceNumber":boundary.tail.1,
                        "currentItemIndex":0,"items":items});
                    self.handle_media(
                        id,
                        Sender {
                            connection: 0,
                            id: String::new(),
                        },
                        data,
                        None,
                        None,
                    )
                    .await;
                    if self
                        .sessions
                        .get(id)
                        .is_none_or(|s| s.coordinator.generation != boundary.generation)
                    {
                        return;
                    }
                    reason = IdleReason::Error;
                }
                Ok(_) => {}
                Err(_) => reason = IdleReason::Error,
            }
        }
        if boundary.clipped {
            self.player
                .send(PlayerCommand::Stop {
                    session_id: id.clone(),
                })
                .await;
        }
        self.apply_state(
            id,
            PlayerState::Idle,
            boundary.current_time,
            boundary.duration,
            Some(reason),
            false,
        )
        .await;
    }

    async fn apply_state(
        &mut self,
        session_id: &str,
        player_state: PlayerState,
        current_time: f64,
        duration: Option<f64>,
        idle_reason: Option<IdleReason>,
        allow_page: bool,
    ) {
        let Some(session) = self.sessions.get_mut(session_id) else {
            return;
        };
        let coordinator = &mut session.coordinator;
        if player_state == PlayerState::Idle && idle_reason == Some(IdleReason::Error) {
            coordinator.fail_pending(&session.channel).await;
        }
        if player_state == PlayerState::Playing {
            if let Some(target) = coordinator.break_transition(current_time) {
                self.seek(session_id, 0, target, None).await;
                return;
            }
        }
        let clipped = player_state == PlayerState::Playing
            && coordinator
                .clip_end()
                .is_some_and(|end| current_time >= coordinator.stream_time(end));
        let finished = clipped
            || (player_state == PlayerState::Idle && idle_reason == Some(IdleReason::Finished));
        if finished {
            if let Some(load) = coordinator.advance() {
                if clipped {
                    self.player
                        .send(PlayerCommand::Pause {
                            session_id: session_id.into(),
                        })
                        .await;
                }
                let status = coordinator.status_response(0);
                self.broadcast(session_id, ns::MEDIA, &status).await;
                self.media_load(0, session_id, "", load, None).await;
                return;
            }
            if let Some(tail) = coordinator.queue_tail().filter(|_| allow_page) {
                let boundary = QueueBoundary {
                    session_id: session_id.into(),
                    generation: coordinator.generation,
                    epoch: session.queue_epoch,
                    tail,
                    current_time,
                    duration,
                    clipped,
                };
                if session.jobs.try_send(AppJob::NextPage(boundary)).is_ok() {
                    // Ignore duplicate end reports while the ordered worker fetches the page.
                    session.playing = false;
                    if clipped {
                        self.player
                            .send(PlayerCommand::Pause {
                                session_id: session_id.into(),
                            })
                            .await;
                    }
                    let status =
                        coordinator.report(PlayerState::Buffering, current_time, duration, None, 0);
                    self.broadcast(session_id, ns::MEDIA, &status).await;
                    return;
                }
            }
        }
        let response = if player_state == PlayerState::Idle || clipped {
            if clipped {
                self.player
                    .send(PlayerCommand::Stop {
                        session_id: session_id.into(),
                    })
                    .await;
            }
            session.playing = false;
            session.refill = None;
            coordinator.report(
                PlayerState::Idle,
                current_time,
                duration,
                if clipped {
                    Some(IdleReason::Finished)
                } else {
                    idle_reason
                },
                0,
            );
            coordinator.clear_media();
            let status = coordinator.status_response(0);
            session.discard_preload();
            self.unregister_proxies(session_id);
            status
        } else {
            let status = coordinator.report(player_state, current_time, duration, idle_reason, 0);
            session.update_preload();
            status
        };
        self.broadcast(session_id, ns::MEDIA, &response).await;
        self.notify_app(session_id).await;
    }

    // -- helpers ------------------------------------------------------------

    fn callback_context(session: &Session, bound: Option<Sender>) -> AppContext {
        session.ctx.clone().with_sender(Arc::new(HubSender {
            channel: session.channel.clone(),
            user_agent: bound
                .as_ref()
                .and_then(|s| session.channel.sender_user_agent(s)),
            alias: bound
                .as_ref()
                .and_then(|s| session.sender_ids.get(s))
                .cloned(),
            bound,
        }))
    }

    async fn notify_app(&self, session_id: &str) {
        let (jobs, ctx, state, raw_time) = match self.sessions.get(session_id) {
            Some(session) => {
                let coordinator = &session.coordinator;
                let state = PlaybackState {
                    player_state: coordinator.player_state,
                    current_time: coordinator.content_time(coordinator.current_time),
                    duration: coordinator.current_media.as_ref().and_then(|m| m.duration),
                    idle_reason: coordinator.idle_reason,
                };
                let mut ctx = Self::callback_context(session, None);
                ctx.video_info = coordinator.video_info();
                // EOF can advance the generation before this callback. Keep the
                // final observation tagged with the physical load it came from.
                ctx.video_quality = session.video_quality;
                ctx.metrics = session
                    .metrics
                    .as_ref()
                    .filter(|(id, _)| *id == coordinator.generation)
                    .map(|(_, metrics)| metrics.clone());
                (session.jobs.clone(), ctx, state, coordinator.current_time)
            }
            None => return,
        };
        let _ = jobs
            .send(AppJob::PlaybackUpdate {
                ctx,
                state,
                raw_time,
            })
            .await;
    }

    fn unregister_proxies(&mut self, session_id: &str) {
        if let Some(session) = self.sessions.get_mut(session_id) {
            session.routes = None;
            session.active_route = None;
            session.stitched = None;
        }
        self.proxy.unregister_manifest(&format!("{session_id}-ad"));
        self.proxy.unregister_manifest(session_id);
        self.proxy.unregister_license(session_id);
    }

    async fn send_to<T: Serialize>(
        &self,
        conn_id: u64,
        id: &str,
        dest: &str,
        namespace: &str,
        data: &T,
    ) {
        if let Some(s) = self.sessions.get(id) {
            let _ = s
                .channel
                .reply(
                    &Sender {
                        connection: conn_id,
                        id: dest.into(),
                    },
                    namespace,
                    data,
                )
                .await;
        }
    }
    async fn broadcast<T: Serialize>(&self, id: &str, namespace: &str, data: &T) {
        if let Some(s) = self.sessions.get(id) {
            let _ = s.channel.broadcast(namespace, data).await;
        }
    }
}
