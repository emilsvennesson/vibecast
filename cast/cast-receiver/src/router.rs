//! Serialized Cast session routing. The host owns all application state.
use crate::DeviceIdentity;
use async_trait::async_trait;
use cast_messages::*;
use cast_proto::CastMessage;
use cast_transport::{namespace as ns, ConnectionHandle, DisconnectCause, ServerEvent};
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};
use uuid::Uuid;

const RECEIVER_0: &str = "receiver-0";

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("session or sender disconnected")]
    Closed,
    #[error("expected a string for this namespace")]
    ExpectedString,
    #[error("invalid JSON")]
    Json(#[from] serde_json::Error),
    #[error("connection closed")]
    Transport(#[from] cast_transport::CastError),
    #[error("application rejected launch")]
    Rejected,
    #[error("host event queue is full")]
    Busy,
}

#[derive(Clone, Debug, Hash, Eq, PartialEq)]
pub struct Sender {
    pub connection: u64,
    pub id: String,
}

#[derive(Clone)]
struct Peer {
    handle: ConnectionHandle,
    user_agent: Option<Arc<str>>,
}

type Peers = HashMap<Sender, Peer>;

type Outbox =
    std::sync::Arc<dyn Fn(Option<Sender>, Value) -> Result<(), SessionError> + Send + Sync>;

#[derive(Default)]
struct ApplicationState {
    string_namespaces: HashSet<String>,
    text: Option<String>,
    stopping: bool,
    inactivity: Option<Duration>,
}

impl ApplicationState {
    fn decode(&self, message: &mut CastMessage) -> Option<Value> {
        if self.string_namespaces.contains(&message.namespace) {
            message.payload_utf8.take().map(Value::String)
        } else {
            parse_payload(message)
        }
    }
}

/// Cloneable address for a live session. Subscriptions are looked up at send time.
#[derive(Clone)]
pub struct Channel {
    pub id: String,
    peers: watch::Receiver<Peers>,
    state: watch::Sender<ApplicationState>,
    outbox: Option<(&'static str, Outbox)>,
}

// Include the real sender IDs and protobuf fields in the budget. A status may
// grow again in an app interceptor, so check both sides of the outbox.
fn outbound(
    source: &str,
    dest: &str,
    namespace: &str,
    data: &mut Value,
) -> Result<CastMessage, SessionError> {
    let build = |value: &Value| -> Result<CastMessage, SessionError> {
        Ok(cast_transport::message::build_string(
            source,
            dest,
            namespace,
            serde_json::to_string(value)?,
        ))
    };
    let mut message = build(data)?;
    if cast_proto::checked_size(&message).is_ok() {
        return Ok(message);
    }
    if namespace == ns::RECEIVER && data["type"] == "RECEIVER_STATUS" {
        if let Some(apps) = data["status"]["applications"].as_array_mut() {
            for app in apps {
                app["statusText"] = app["displayName"].clone();
            }
        }
        return build(data);
    }
    if namespace != ns::MEDIA {
        return Ok(message);
    }
    if data["type"] == "MEDIA_STATUS" {
        // LOADING often repeats the current media. Keep the loading state and
        // session ID even if only one copy of the metadata fits.
        if let Some(statuses) = data.get_mut("status").and_then(Value::as_array_mut) {
            let mut changed = false;
            for status in statuses {
                if status["media"].is_object()
                    && status["media"] == status["extendedStatus"]["media"]
                {
                    if let Some(extended) = status["extendedStatus"].as_object_mut() {
                        extended.remove("media");
                        changed = true;
                    }
                }
            }
            if changed {
                message = build(data)?;
                if cast_proto::checked_size(&message).is_ok() {
                    return Ok(message);
                }
            }
        }
        // Keep playback controls usable. Queue IDs and items are independently pageable.
        for keys in [
            &["items"][..],
            &["customData", "queueData"],
            &["media", "extendedStatus"],
        ] {
            let Some(statuses) = data.get_mut("status").and_then(Value::as_array_mut) else {
                break;
            };
            for status in statuses.iter_mut().filter_map(Value::as_object_mut) {
                for key in keys {
                    status.remove(*key);
                }
            }
            message = build(data)?;
            if cast_proto::checked_size(&message).is_ok() {
                return Ok(message);
            }
        }
    }
    // Never return a truncated queue page or an incomplete transfer snapshot.
    if dest != "*" && (data["type"] == "QUEUE_ITEMS" || data["type"] == "SESSION_STATE") {
        *data = serde_json::to_value(MediaInvalidRequestResponse::new(
            extract_request_id(data),
            "INVALID_PARAMS",
        ))?;
        message = build(data)?;
    }
    Ok(message)
}

impl Channel {
    /// Configure free-form UTF-8 namespaces during launch. Platform messages stay JSON.
    pub fn set_string_namespaces(&self, names: &[String]) {
        self.state.send_modify(|state| {
            state.string_namespaces = names
                .iter()
                .filter(|n| {
                    n.starts_with("urn:x-cast:") && !n.starts_with("urn:x-cast:com.google.cast.")
                })
                .cloned()
                .collect();
        });
    }

    fn encode(
        &self,
        dest: &str,
        namespace: &str,
        data: &mut Value,
    ) -> Result<CastMessage, SessionError> {
        if !self.state.borrow().string_namespaces.contains(namespace) {
            return outbound(&self.id, dest, namespace, data);
        }
        let text = data.as_str().ok_or(SessionError::ExpectedString)?;
        Ok(cast_transport::message::build_string(
            &self.id,
            dest,
            namespace,
            text.to_owned(),
        ))
    }

    /// Update the running application's public status. Empty text restores its name.
    pub fn set_application_state(&self, text: Option<String>) {
        let text = text.filter(|s| !s.is_empty() && s.len() <= cast_proto::MAX_MESSAGE_SIZE);
        self.state.send_if_modified(|state| {
            if state.stopping || state.text == text {
                return false;
            }
            state.text = text;
            true
        });
    }

    /// Enable transport heartbeats for current and future senders of this app.
    pub fn set_inactivity_timeout(&self, timeout: Duration) {
        self.state.send_if_modified(|state| {
            if state.stopping || state.inactivity == Some(timeout) {
                return false;
            }
            state.inactivity = Some(timeout);
            true
        });
    }

    /// Request termination of this application, including any active playback.
    pub fn stop_application(&self) {
        self.state
            .send_if_modified(|state| !std::mem::replace(&mut state.stopping, true));
    }

    /// Route one namespace through an ordered session outbox. Retain the
    /// original channel for delivery after the application transforms a message.
    #[must_use]
    pub fn with_outbox(
        mut self,
        namespace: &'static str,
        send: impl Fn(Option<Sender>, Value) -> Result<(), SessionError> + Send + Sync + 'static,
    ) -> Self {
        self.outbox = Some((namespace, std::sync::Arc::new(send)));
        self
    }

    fn outbox(&self, namespace: &str) -> Option<&Outbox> {
        self.outbox
            .as_ref()
            .filter(|(ns, _)| *ns == namespace)
            .map(|(_, send)| send)
    }

    fn peers(&self) -> Result<Peers, SessionError> {
        self.peers.has_changed().map_err(|_| SessionError::Closed)?;
        Ok(self.peers.borrow().clone())
    }
    /// User agent advertised on this virtual connection. Treat as untrusted input.
    pub fn sender_user_agent(&self, sender: &Sender) -> Option<Arc<str>> {
        self.peers.borrow().get(sender)?.user_agent.clone()
    }

    pub async fn reply<T: Serialize>(
        &self,
        to: &Sender,
        namespace: &str,
        data: &T,
    ) -> Result<(), SessionError> {
        let mut data = serde_json::to_value(data)?;
        let message = self.encode(&to.id, namespace, &mut data)?;
        if let Some(send) = self.outbox(namespace) {
            return send(Some(to.clone()), data);
        }
        let peers = self.peers()?;
        let handle = &peers.get(to).ok_or(SessionError::Closed)?.handle;
        handle.send(message).await?;
        Ok(())
    }
    pub async fn broadcast<T: Serialize>(
        &self,
        namespace: &str,
        data: &T,
    ) -> Result<(), SessionError> {
        let mut data = serde_json::to_value(data)?;
        let message = self.encode("*", namespace, &mut data)?;
        if let Some(send) = self.outbox(namespace) {
            return send(None, data);
        }
        let mut sent = HashSet::new();
        for Peer { handle, .. } in self.peers()?.into_values() {
            if sent.insert(handle.id()) {
                handle.send(message.clone()).await?;
            }
        }
        Ok(())
    }
}

pub struct Application {
    pub display_name: String,
    pub icon_url: Option<String>,
    pub namespaces: Vec<String>,
}

pub enum Event {
    Connected(Sender),
    Disconnected(Sender),
    Message {
        sender: Sender,
        namespace: String,
        data: Value,
    },
    Stopped,
}

/// Complete an asynchronous preparation on the router task only if the
/// requesting sender is still connected and the launch is still current.
pub type Activation<H> = Box<dyn FnOnce(&mut H) + Send>;
pub type Preparation<H> = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<Activation<H>, SessionError>> + Send>,
>;

/// Identity reserved for a launch, before the current application is replaced.
#[derive(Clone, Default)]
pub struct LaunchIdentity {
    pub session_id: String,
    pub sender_id: String,
    pub device_id: String,
    /// Name advertised for the player receiving this launch.
    pub friendly_name: String,
    /// Snapshot at preparation time. The launch callback receives the latest value.
    pub volume: Option<Volume>,
    pub display: DisplayState,
}

/// Calls are ordered per receiver. Delegate slow work to a task and return its
/// result through next_input, which must be safe to cancel while waiting.
#[async_trait]
pub trait Handler: Send + Sync + 'static {
    type Input: Send;
    fn supports(&self, app_id: &str) -> bool;
    fn available(&self, app_id: &str) -> bool {
        self.supports(app_id)
    }
    /// Optional work to complete before replacing the current application.
    fn prepare(&self, _app_id: &str) -> Option<Preparation<Self>>
    where
        Self: Sized,
    {
        None
    }
    /// Prepare an application that needs the launch identity during startup.
    fn prepare_launch(&self, app_id: &str, _identity: &LaunchIdentity) -> Option<Preparation<Self>>
    where
        Self: Sized,
    {
        self.prepare(app_id)
    }
    async fn launch(
        &mut self,
        request: &LaunchRequest,
        channel: Channel,
        volume: Volume,
    ) -> Result<Application, SessionError>;
    async fn event(&mut self, session: &str, event: Event);
    /// Current observations from this receiver's display.
    fn display_state(&self) -> DisplayState {
        DisplayState::default()
    }
    /// Receiver volume is independent of each media session's stream gain.
    async fn system_volume_changed(&mut self, _volume: &Volume) {}
    /// Override to observe the reason. Existing handlers still receive Disconnected.
    async fn disconnected(&mut self, session: &str, sender: Sender, _reason: DisconnectReason) {
        self.event(session, Event::Disconnected(sender)).await;
    }
    async fn next_input(&mut self) -> Self::Input {
        std::future::pending().await
    }
    async fn input(&mut self, _input: Self::Input) {}
}

struct Session {
    app_id: String,
    app: Application,
    state: watch::Receiver<ApplicationState>,
    peers: watch::Sender<Peers>,
}

impl Session {
    async fn changed(&mut self) -> Option<bool> {
        self.state.changed().await.ok()?;
        let state = self.state.borrow_and_update();
        if let Some(timeout) = state.inactivity {
            let mut configured = HashSet::new();
            for (sender, peer) in self.peers.borrow().iter() {
                if configured.insert(sender.connection) {
                    peer.handle.set_heartbeat(Some((&sender.id, timeout)));
                }
            }
        }
        Some(state.stopping)
    }

    // A socket can carry multiple virtual sender IDs. A CLOSE only disarms
    // monitoring when that socket has no remaining app subscriptions.
    fn monitor(&self, handle: &ConnectionHandle) {
        let peers = self.peers.borrow();
        let sender = peers.keys().find(|s| s.connection == handle.id());
        handle.set_heartbeat(
            sender.and_then(|s| self.state.borrow().inactivity.map(|t| (s.id.as_str(), t))),
        );
    }
}

struct Pending<H> {
    session_id: String,
    connection: u64,
    source: String,
    request: LaunchRequest,
    task: tokio_util::task::AbortOnDropHandle<Result<Activation<H>, SessionError>>,
}

struct Router<H> {
    pending: Option<Pending<H>>,
    identity: DeviceIdentity,
    volume: Volume,
    host: H,
    connections: HashMap<u64, ConnectionHandle>,
    subscriptions: HashMap<(u64, String), String>,
    sessions: HashMap<String, Session>,
}

/// Drive a receiver using an existing Cast transport.
pub async fn run<H: Handler>(
    identity: DeviceIdentity,
    volume: Volume,
    host: H,
    mut events: mpsc::Receiver<ServerEvent>,
    mut stop: oneshot::Receiver<()>,
) {
    let mut router = Router {
        pending: None,
        identity,
        volume,
        host,
        connections: HashMap::new(),
        subscriptions: HashMap::new(),
        sessions: HashMap::new(),
    };
    loop {
        tokio::select! {
            _ = &mut stop => break,
            prepared = async { (&mut router.pending.as_mut().unwrap().task).await }, if router.pending.is_some() => {
                let pending = router.pending.take().unwrap();
                if let Ok(Ok(activate))=prepared {
                    activate(&mut router.host);
                    router.activate(pending.connection,&pending.source,pending.request,pending.session_id).await;
                } else {
                    router.reject(&pending).await;
                }
            }
            // A launch replaces the previous session. Each launch has its own watch
            // channel so a late callback cannot change the replacement's status.
            Some((id, stopping)) = async {
                let (id, session) = router.sessions.iter_mut().next()?;
                Some((id.clone(), session.changed().await?))
            } => {
                if stopping {
                    router.stop_session(&id).await;
                }
                let response = router.receiver_status(0);
                router.broadcast(RECEIVER_0, ns::RECEIVER, &response).await;
            }
            input = router.host.next_input() => {
                let previous = router.host.display_state();
                router.host.input(input).await;
                if previous != router.host.display_state() {
                    let response = router.receiver_status(0);
                    router.broadcast(RECEIVER_0, ns::RECEIVER, &response).await;
                }
            }
            event = events.recv() => match event {
                None => break,
                Some(ServerEvent::Connected(handle)) => {
                    router.connections.insert(handle.id(), handle);
                }
                Some(ServerEvent::Disconnected { id, .. }) => router.disconnect(id).await,
                Some(ServerEvent::Message { handle, message }) => {
                    router.on_message(&handle, message).await;
                }
            }
        }
    }
    for id in router.sessions.keys().cloned().collect::<Vec<_>>() {
        router.stop_session(&id).await;
    }
}

impl<H: Handler> Router<H> {
    async fn disconnect(&mut self, id: u64) {
        if self.pending.as_ref().is_some_and(|p| p.connection == id) {
            self.pending = None;
        }
        let reason = match self
            .connections
            .remove(&id)
            .and_then(|h| h.disconnect_cause())
        {
            Some(DisconnectCause::Eof) => DisconnectReason::TransportClosed,
            Some(DisconnectCause::Reset) => DisconnectReason::TransportAborted,
            Some(DisconnectCause::Inactive) => DisconnectReason::TransportTooLongInactive,
            Some(DisconnectCause::Framing) => DisconnectReason::Error,
            _ => DisconnectReason::Unknown,
        };
        self.subscriptions.retain(|(conn, _), _| *conn != id);
        for (sid, session) in &self.sessions {
            let mut gone = Vec::new();
            session.peers.send_modify(|peers| {
                peers.retain(|sender, _| {
                    if sender.connection == id {
                        gone.push(sender.clone());
                        false
                    } else {
                        true
                    }
                })
            });
            for sender in gone {
                self.host.disconnected(sid, sender, reason).await;
            }
        }
    }

    async fn on_message(&mut self, handle: &ConnectionHandle, message: CastMessage) {
        let destination = message.destination_id.clone();
        if destination == RECEIVER_0 {
            self.handle_platform(handle, message).await;
        } else if self.sessions.contains_key(&destination) {
            self.handle_session_message(handle, message).await;
        } else {
            tracing::debug!(dest = %destination, "message for unknown transport");
        }
    }

    // -- receiver-0 platform ------------------------------------------------

    async fn handle_platform(&mut self, handle: &ConnectionHandle, message: CastMessage) {
        let Some(payload) = parse_payload(&message) else {
            return;
        };
        let conn_id = handle.id();
        let source = message.source_id.clone();
        match message.namespace.as_str() {
            ns::CONNECTION => match serde_json::from_value::<ConnectionMessage>(payload) {
                Ok(ConnectionMessage::Connect(_)) => {
                    self.subscriptions
                        .insert((conn_id, source), RECEIVER_0.to_string());
                }
                Ok(ConnectionMessage::Close(_)) => {
                    self.subscriptions.remove(&(conn_id, source));
                }
                Err(_) => (),
            },
            ns::RECEIVER => self.handle_receiver(conn_id, &source, payload).await,
            ns::DISCOVERY => {
                if let Ok(request) = serde_json::from_value::<GetDeviceInfoRequest>(payload) {
                    let response = DeviceInfoResponse::new(
                        request.request_id,
                        self.identity.device_id.clone(),
                        self.identity.device_model.clone(),
                        self.identity.friendly_name.clone(),
                    );
                    self.send_to(conn_id, RECEIVER_0, &source, ns::DISCOVERY, &response)
                        .await;
                }
            }
            ns::MULTIZONE => {
                if let Ok(request) = serde_json::from_value::<MultizoneGetStatusRequest>(payload) {
                    let response = MultizoneStatusResponse::empty(request.request_id);
                    self.send_to(conn_id, RECEIVER_0, &source, ns::MULTIZONE, &response)
                        .await;
                }
            }
            ns::SETUP => {
                if let Ok(request) = serde_json::from_value::<SetupRequest>(payload) {
                    let response = SetupResponse::ok(
                        request.request_id,
                        self.identity.friendly_name.clone(),
                        self.identity.ssdp_udn.clone(),
                    );
                    self.send_to(conn_id, RECEIVER_0, &source, ns::SETUP, &response)
                        .await;
                }
            }
            other => tracing::warn!(namespace = %other, "unhandled platform namespace"),
        }
    }

    async fn handle_receiver(&mut self, conn_id: u64, source: &str, payload: serde_json::Value) {
        let request = match serde_json::from_value::<ReceiverRequest>(payload.clone()) {
            Ok(request) => request,
            Err(_) => {
                let response = InvalidRequestResponse::new(
                    extract_request_id(&payload),
                    "Invalid receiver request",
                );
                self.send_to(conn_id, RECEIVER_0, source, ns::RECEIVER, &response)
                    .await;
                return;
            }
        };

        match request {
            ReceiverRequest::GetStatus(r) => {
                let response = self.receiver_status(r.request_id);
                self.send_to(conn_id, RECEIVER_0, source, ns::RECEIVER, &response)
                    .await;
            }
            ReceiverRequest::GetAppAvailability(r) => {
                let mut response =
                    cast_messages::AppAvailabilityResponse::available(r.request_id, &r.app_id);
                for (id, value) in &mut response.availability {
                    if !self.host.available(id) {
                        *value = "APP_UNAVAILABLE".into();
                    }
                }
                self.send_to(conn_id, RECEIVER_0, source, ns::RECEIVER, &response)
                    .await;
            }
            ReceiverRequest::Launch(r) => self.handle_launch(conn_id, source, r).await,
            ReceiverRequest::Stop(r) => {
                if let Some(p) = self.pending.take() {
                    self.reject(&p).await;
                }
                self.stop_session(&r.session_id).await;
                let response = self.receiver_status(r.request_id);
                self.broadcast(RECEIVER_0, ns::RECEIVER, &response).await;
            }
            ReceiverRequest::SetVolume(r) => {
                if r.volume
                    .level
                    .set()
                    .is_some_and(|v| !(0.0..=1.0).contains(v))
                {
                    let response =
                        InvalidRequestResponse::new(r.request_id, "Invalid volume level");
                    self.send_to(conn_id, RECEIVER_0, source, ns::RECEIVER, &response)
                        .await;
                    return;
                }
                let previous = (self.volume.level, self.volume.muted);
                self.volume.apply_update(&r.volume);
                if previous != (self.volume.level, self.volume.muted) {
                    self.host.system_volume_changed(&self.volume).await;
                }
                let response = self.receiver_status(r.request_id);
                self.broadcast(RECEIVER_0, ns::RECEIVER, &response).await;
            }
        }
    }

    async fn handle_launch(&mut self, conn_id: u64, source: &str, request: LaunchRequest) {
        tracing::info!(
            app_id = %request.app_id,
            request_id = request.request_id,
            "LAUNCH request"
        );

        if !self.host.supports(&request.app_id) {
            let response =
                LaunchErrorResponse::new(request.request_id, "Application not available");
            self.send_to(conn_id, RECEIVER_0, source, ns::RECEIVER, &response)
                .await;
            return;
        }
        if let Some(p) = self.pending.take() {
            self.reject(&p).await;
        }
        // Like a Chromecast, re-launching the running app joins it instead of
        // restarting it, so a reconnecting sender resumes the same session.
        if self
            .sessions
            .values()
            .any(|session| session.app_id == request.app_id)
        {
            tracing::info!(app_id = %request.app_id, "app already running; joining session");
            let response = self.receiver_status(request.request_id);
            self.broadcast(RECEIVER_0, ns::RECEIVER, &response).await;
            return;
        }

        let identity = LaunchIdentity {
            session_id: Uuid::new_v4().to_string(),
            sender_id: source.into(),
            device_id: self.identity.device_id.clone(),
            friendly_name: self.identity.friendly_name.clone(),
            volume: Some(self.volume.clone()),
            display: self.host.display_state(),
        };
        if let Some(work) = self.host.prepare_launch(&request.app_id, &identity) {
            self.pending = Some(Pending {
                session_id: identity.session_id,
                connection: conn_id,
                source: source.into(),
                request,
                task: tokio_util::task::AbortOnDropHandle::new(tokio::spawn(work)),
            });
            return;
        }
        self.activate(conn_id, source, request, identity.session_id)
            .await;
    }

    async fn reject(&self, p: &Pending<H>) {
        let response = LaunchErrorResponse::new(p.request.request_id, "Application launch failed");
        self.send_to(p.connection, RECEIVER_0, &p.source, ns::RECEIVER, &response)
            .await;
    }

    async fn activate(
        &mut self,
        conn_id: u64,
        source: &str,
        request: LaunchRequest,
        session_id: String,
    ) {
        // LAUNCH replaces the current app: stop existing sessions first.
        for session_id in self.sessions.keys().cloned().collect::<Vec<_>>() {
            self.stop_session(&session_id).await;
        }

        let (peers, rx) = watch::channel(Peers::new());
        let (state_tx, mut state) = watch::channel(ApplicationState::default());
        let channel = Channel {
            id: session_id.clone(),
            state: state_tx,
            peers: rx,
            outbox: None,
        };
        let Ok(app) = self
            .host
            .launch(&request, channel, self.volume.clone())
            .await
        else {
            let response =
                LaunchErrorResponse::new(request.request_id, "Application launch failed");
            self.send_to(conn_id, RECEIVER_0, source, ns::RECEIVER, &response)
                .await;
            return;
        };
        let stopping = state.borrow_and_update().stopping;
        self.sessions.insert(
            session_id.clone(),
            Session {
                app_id: request.app_id,
                app,
                state,
                peers,
            },
        );
        if stopping {
            self.stop_session(&session_id).await;
        }
        let response = self.receiver_status(request.request_id);
        self.broadcast(RECEIVER_0, ns::RECEIVER, &response).await;
    }

    async fn stop_session(&mut self, id: &str) {
        if let Some(session) = self.sessions.remove(id) {
            for peer in session.peers.borrow().values() {
                peer.handle.set_heartbeat(None);
            }
            self.host.event(id, Event::Stopped).await;
            drop(session);
        }
    }
    fn receiver_status(&self, request_id: i64) -> ReceiverStatusResponse {
        let display = self.host.display_state();
        let applications: Vec<ApplicationStatus> = self
            .sessions
            .iter()
            .map(|(session_id, session)| {
                let sender_connected = !session.peers.borrow().is_empty();
                ApplicationStatus {
                    app_id: session.app_id.clone(),
                    display_name: session.app.display_name.clone(),
                    session_id: session_id.clone(),
                    transport_id: session_id.clone(),
                    status_text: session
                        .state
                        .borrow()
                        .text
                        .clone()
                        .unwrap_or_else(|| session.app.display_name.clone()),
                    namespaces: session
                        .app
                        .namespaces
                        .iter()
                        .map(|name| CastNamespace { name: name.clone() })
                        .collect(),
                    is_idle_screen: false,
                    app_type: Some("WEB".to_string()),
                    icon_url: session.app.icon_url.clone(),
                    launched_from_cloud: Some(false),
                    sender_connected: Some(sender_connected),
                    universal_app_id: Some(session.app_id.clone()),
                }
            })
            .collect();
        ReceiverStatusResponse::new(
            request_id,
            ReceiverStatus {
                applications,
                volume: self.volume.clone(),
                // Keep the virtual receiver's defaults for unreported TV properties.
                is_active_input: display.visible().or(Some(true)),
                is_stand_by: display.standby.or(Some(false)),
            },
        )
    }

    async fn handle_session_message(
        &mut self,
        handle: &ConnectionHandle,
        mut message: CastMessage,
    ) {
        let session = &self.sessions[&message.destination_id];
        let Some(data) = session.state.borrow().decode(&mut message) else {
            return;
        };
        let id = message.destination_id;
        let sender = Sender {
            connection: handle.id(),
            id: message.source_id,
        };
        let event = if message.namespace == ns::CONNECTION {
            match serde_json::from_value::<ConnectionMessage>(data) {
                Ok(ConnectionMessage::Connect(request)) => {
                    session.peers.send_modify(|p| {
                        p.entry(sender.clone()).or_insert_with(|| Peer {
                            handle: handle.clone(),
                            user_agent: request.user_agent.map(Arc::from),
                        });
                    });
                    session.monitor(handle);
                    Event::Connected(sender)
                }
                Ok(ConnectionMessage::Close(_)) => {
                    if session
                        .peers
                        .send_if_modified(|p| p.remove(&sender).is_some())
                    {
                        session.monitor(handle);
                        self.host
                            .disconnected(&id, sender, DisconnectReason::RequestedBySender)
                            .await;
                    }
                    return;
                }
                Err(_) => return,
            }
        } else if session.app.namespaces.contains(&message.namespace)
            && session.peers.borrow().contains_key(&sender)
        {
            Event::Message {
                sender,
                namespace: message.namespace,
                data,
            }
        } else {
            if message.namespace == ns::MEDIA && data["type"] == "LOAD" {
                tracing::warn!(
                    connected = session.peers.borrow().contains_key(&sender),
                    media_supported = session.app.namespaces.contains(&message.namespace),
                    "discarding unroutable media LOAD"
                );
            }
            return;
        };
        self.host.event(&id, event).await;
    }
    async fn send_to<T: Serialize>(
        &self,
        conn_id: u64,
        source: &str,
        dest: &str,
        namespace: &str,
        message: &T,
    ) {
        let Some(handle) = self.connections.get(&conn_id) else {
            return;
        };
        let Ok(mut value) = serde_json::to_value(message) else {
            return;
        };
        if let Ok(frame) = outbound(source, dest, namespace, &mut value) {
            let _ = handle.send(frame).await;
        }
    }

    async fn broadcast<T: Serialize>(&self, transport: &str, namespace: &str, message: &T) {
        let Ok(mut value) = serde_json::to_value(message) else {
            return;
        };
        let Ok(frame) = outbound(transport, "*", namespace, &mut value) else {
            return;
        };
        let connection_ids: HashSet<u64> = self
            .subscriptions
            .iter()
            .filter(|(_, target)| target.as_str() == transport)
            .map(|((conn, _), _)| *conn)
            .collect();
        for conn_id in connection_ids {
            if let Some(handle) = self.connections.get(&conn_id) {
                let _ = handle.send(frame.clone()).await;
            }
        }
    }
}

fn parse_payload(message: &CastMessage) -> Option<serde_json::Value> {
    let text = message.payload_utf8.as_deref()?;
    serde_json::from_str(text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn text_encoding_is_scoped_to_custom_namespaces() {
        let channel = Channel {
            id: "session".into(),
            peers: watch::channel(Peers::new()).1,
            state: watch::channel(ApplicationState::default()).0,
            outbox: None,
        };
        let ns = "urn:x-cast:test.text";
        channel.set_string_namespaces(&[ns.into(), ns::MEDIA.into(), ns::CONNECTION.into()]);
        for text in ["", "hello 🌍", "null", "  [1, 2] ", r#""quoted""#] {
            let mut frame = channel.encode("phone", ns, &mut json!(text)).unwrap();
            assert_eq!(frame.payload_utf8.as_deref(), Some(text));
            assert_eq!(channel.state.borrow().decode(&mut frame), Some(json!(text)));
            for standard in [ns::MEDIA, ns::CONNECTION] {
                frame.namespace = standard.into();
                frame.payload_utf8 = Some(text.into());
                assert_eq!(
                    channel.state.borrow().decode(&mut frame),
                    serde_json::from_str::<Value>(text).ok()
                );
            }
        }
        assert!(matches!(
            channel.encode("phone", ns, &mut json!({})),
            Err(SessionError::ExpectedString)
        ));
    }

    #[test]
    fn protobuf_envelope_controls_status_paging() {
        let mut data = json!({"type":"MEDIA_STATUS","requestId":7,
            "status":[{"mediaSessionId":1,"playerState":"PLAYING",
                       "media":{"contentId":"item"},"items":[{"itemId":1,"customData":"x".repeat(65000)}]}]});
        let full = outbound("app", "sender", ns::MEDIA, &mut data).unwrap();
        assert!(cast_proto::encode_frame(&full).is_ok());
        assert_eq!(data["status"][0]["items"][0]["itemId"], 1);
        let reduced = outbound("app", &"s".repeat(600), ns::MEDIA, &mut data).unwrap();
        let frame = cast_proto::encode_frame(&reduced).unwrap();
        let decoded = cast_proto::decode_frame(&frame).unwrap();
        let status = parse_payload(&decoded).unwrap();
        assert_eq!(status["requestId"], 7);
        assert!(status["status"][0].get("items").is_none());
        assert_eq!(status["status"][0]["media"]["contentId"], "item");
        assert_eq!(status["status"][0]["playerState"], "PLAYING");
    }
}
