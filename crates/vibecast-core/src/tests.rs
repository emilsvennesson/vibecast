//! End-to-end tests: a real Cast connection + hub driving a fake app,
//! fake player, and fake proxy registrar over an in-memory duplex stream.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::io::DuplexStream;
use tokio::sync::mpsc;
use tokio_util::codec::Framed;

use cast_messages::{PlayerState, Volume};
use cast_proto::CastCodec;
use cast_security::CertificateBundle;
use cast_transport::{message, namespace as ns, run_connection, AuthMaterial, ServerEvent};
use vibecast_player_api::{LicenseHandler, ManifestHandler, Player, PlayerCommand, PlayerReport};
use vibecast_sdk::{
    AppContext, AppManifest, AppProvider, AppSession, AppSettingsSchema, LaunchCredentials,
    LaunchError, LoadRequest, MediaResolveError, PlaybackMedia, PlaybackStream, PlayerCapabilities,
    ReceiverContext, SettingDescriptor, SettingKey, SettingScope, StreamType,
};
use vibecast_settings::{
    MemorySettingsPersistence, PlayerSettings, SettingsCatalog, SettingsService,
};

use crate::{AppRegistry, DeviceHub, DeviceIdentity, HubConfig, ProxyRegistrar};

// -- fakes -----------------------------------------------------------------

#[derive(Default)]
struct FakePlayer {
    commands: Mutex<Vec<PlayerCommand>>,
}

#[async_trait]
impl Player for FakePlayer {
    fn supports_preload(&self) -> bool {
        true
    }

    fn try_preload(&self, command: PlayerCommand) {
        self.commands.lock().unwrap().push(command);
    }

    async fn send(&self, command: PlayerCommand) {
        self.commands.lock().unwrap().push(command);
    }
}

impl FakePlayer {
    fn commands(&self) -> Vec<PlayerCommand> {
        self.commands.lock().unwrap().clone()
    }
}

#[derive(Default)]
struct FakeProxy {
    events: Mutex<Vec<String>>,
}

impl ProxyRegistrar for FakeProxy {
    fn register_license(&self, session_id: &str, _handler: Arc<dyn LicenseHandler>) -> String {
        self.events
            .lock()
            .unwrap()
            .push(format!("+license:{session_id}"));
        format!("http://proxy/license/{session_id}")
    }
    fn unregister_license(&self, session_id: &str) {
        self.events
            .lock()
            .unwrap()
            .push(format!("-license:{session_id}"));
    }
    fn register_manifest(&self, session_id: &str, _handler: Arc<dyn ManifestHandler>) -> String {
        self.events
            .lock()
            .unwrap()
            .push(format!("+manifest:{session_id}"));
        format!("http://proxy/manifest/{session_id}")
    }
    fn unregister_manifest(&self, session_id: &str) {
        self.events
            .lock()
            .unwrap()
            .push(format!("-manifest:{session_id}"));
    }
}

const FAKE_SETTING: SettingKey<String> = SettingKey::new("playerValue");

struct FakeApp {
    launched_setting: Arc<Mutex<Option<String>>>,
}

fn fake_manifest() -> AppManifest {
    let settings = AppSettingsSchema::with_display_name(
        "fake",
        "Fake App",
        vec![SettingDescriptor::String {
            key: FAKE_SETTING.as_str().to_string(),
            label: "Player value".to_string(),
            description: None,
            scope: SettingScope::AppPlayer,
            default: "default".to_string(),
            min_length: None,
            max_length: None,
        }],
    )
    .expect("fake settings schema");
    AppManifest::new("fake", &["APP1", "APP2"], "Fake App", settings)
        .with_icon_url("https://example.test/fake.png")
        .with_namespaces(&[FAKE_NS])
}

#[async_trait]
impl AppProvider for FakeApp {
    fn manifest(&self) -> AppManifest {
        fake_manifest()
    }

    async fn launch(
        &self,
        ctx: &AppContext,
        _credentials: LaunchCredentials,
    ) -> Result<Arc<dyn AppSession>, LaunchError> {
        *self.launched_setting.lock().unwrap() = ctx
            .settings
            .snapshot()
            .get(FAKE_SETTING)
            .expect("fake setting has string type");
        Ok(Arc::new(FakeSession))
    }
}

const FAKE_NS: &str = "urn:x-cast:test.fake";

struct FakeSession;

#[async_trait]
impl AppSession for FakeSession {
    async fn prepare_preload(
        &self,
        ctx: &AppContext,
        _id: u64,
        request: &LoadRequest,
    ) -> Option<PlaybackMedia> {
        self.resolve_media(ctx, request).await.ok()
    }

    async fn resolve_media(
        &self,
        ctx: &AppContext,
        request: &LoadRequest,
    ) -> Result<PlaybackMedia, MediaResolveError> {
        if request.media.content_id == "pending" {
            return std::future::pending().await;
        }
        if request.media.content_id == "fail" {
            return Err(MediaResolveError::content_unavailable("NO_CONTENT"));
        }
        let mut media = PlaybackMedia::new(
            ctx.session_id.clone(),
            vec![PlaybackStream::url(
                "https://cdn.example/manifest.mpd",
                "application/dash+xml",
            )],
            StreamType::Buffered,
        );
        media.title = Some("Fake Title".into());
        media.duration = Some(120.0);
        media.start_time = request.current_time.unwrap_or_default();
        Ok(media)
    }

    async fn on_message(
        &self,
        ctx: &AppContext,
        namespace: &str,
        data: &Value,
    ) -> vibecast_sdk::MessageDisposition {
        if namespace == FAKE_NS {
            match data.get("type").and_then(Value::as_str) {
                Some("PUSH_MEDIA") => {
                    let mut media = PlaybackMedia::new(
                        ctx.session_id.clone(),
                        vec![PlaybackStream::url(
                            "https://cdn.example/video.mp4",
                            "video/mp4",
                        )],
                        StreamType::Buffered,
                    );
                    media.content_id = Some("current".into());
                    media.title = Some("App-driven media".into());
                    media.start_time = 7.0;
                    ctx.playback_controller().load(media).await;
                }
                Some("METADATA") => {
                    let controller = ctx.playback_controller();
                    for (id, subtitle) in [
                        ("previous", "Stale"),
                        ("current", "Series"),
                        ("current", "Series"),
                    ] {
                        controller
                            .update_metadata(
                                id.into(),
                                vibecast_sdk::MediaMetadata {
                                    subtitle: Some(subtitle.into()),
                                    ..Default::default()
                                },
                            )
                            .await;
                    }
                }
                Some("APP_PLAY") => ctx.playback_controller().play().await,
                Some("APP_PAUSE") => ctx.playback_controller().pause().await,
                Some("APP_SEEK") => ctx.playback_controller().seek(33.0).await,
                Some("APP_STOP") => ctx.playback_controller().stop().await,
                message_type => {
                    ctx.send_custom(
                        namespace,
                        serde_json::json!({"type": "PONG", "echo": message_type}),
                    )
                    .await;
                }
            }
            vibecast_sdk::MessageDisposition::Handled
        } else {
            vibecast_sdk::MessageDisposition::Unhandled
        }
    }
}

// -- harness ---------------------------------------------------------------

fn dummy_auth() -> AuthMaterial {
    AuthMaterial {
        bundle: CertificateBundle {
            peer_cert_pem: Vec::new(),
            peer_key_pem: Vec::new(),
            peer_cert_der: vec![1],
            device_cert_der: vec![1],
            intermediate_certs_der: Vec::new(),
            signature_sha1: Vec::new(),
            signature_sha256: Vec::new(),
            not_valid_before: 0,
            not_valid_after: i64::MAX,
            crl: None,
        },
        crl: None,
    }
}

struct Harness {
    client: Framed<DuplexStream, CastCodec>,
    hub: mpsc::Sender<PlayerReport>,
    _stop: tokio::sync::oneshot::Sender<()>,
    player: Arc<FakePlayer>,
    proxy: Arc<FakeProxy>,
    launched_setting: Arc<Mutex<Option<String>>>,
}

fn attenuation_volume() -> Volume {
    Volume {
        level: 1.0,
        muted: false,
        control_type: Some("attenuation".into()),
        step_interval: Some(0.05),
    }
}

async fn setup() -> Harness {
    let catalog = SettingsCatalog::new(vec![fake_manifest().settings]).expect("settings catalog");
    let service = SettingsService::new(catalog, Arc::new(MemorySettingsPersistence::default()))
        .await
        .expect("settings service");
    let player_settings = service.player("player-1").expect("player settings");
    let revision = player_settings
        .reader("fake")
        .await
        .expect("fake settings reader")
        .snapshot()
        .revision();
    player_settings
        .compare_and_set_value(
            "fake",
            revision,
            FAKE_SETTING,
            "player override".to_string(),
        )
        .await
        .expect("player setting update");
    setup_with_player_settings(player_settings).await
}

async fn setup_with_player_settings(player_settings: PlayerSettings) -> Harness {
    let (server_end, client_end) = tokio::io::duplex(64 * 1024);
    let (events_tx, events_rx) = mpsc::channel::<ServerEvent>(32);
    tokio::spawn(run_connection(
        server_end,
        1,
        Arc::from("peer"),
        Arc::new(dummy_auth()),
        events_tx,
    ));

    let player = Arc::new(FakePlayer::default());
    let proxy = Arc::new(FakeProxy::default());
    let launched_setting = Arc::new(Mutex::new(None));
    let (reports, rx) = mpsc::channel(16);
    let identity = DeviceIdentity::new("Living Room".into(), "Chromecast".into(), "dev-1".into());
    let hub = DeviceHub::new(
        HubConfig {
            identity: identity.clone(),
            registry: AppRegistry::new(vec![Arc::new(FakeApp {
                launched_setting: launched_setting.clone(),
            })])
            .expect("registry"),
            player: player.clone(),
            proxy: proxy.clone(),
            http: reqwest::Client::new(),
            data_dir: std::env::temp_dir().join("vibecast-core-tests"),
            user_agent: String::new(),
            cast_device_capabilities: String::new(),
            capabilities: PlayerCapabilities::default(),
            player_settings,
        },
        rx,
    );
    let (tx, stop) = tokio::sync::oneshot::channel();
    tokio::spawn(cast_receiver::run(
        identity,
        attenuation_volume(),
        hub,
        events_rx,
        stop,
    ));
    Harness {
        client: Framed::new(client_end, CastCodec),
        hub: reports,
        _stop: tx,
        player,
        proxy,
        launched_setting,
    }
}

async fn send(
    client: &mut Framed<DuplexStream, CastCodec>,
    namespace: &str,
    dest: &str,
    json: &str,
) {
    client
        .send(message::build_string(
            "sender-1",
            dest,
            namespace,
            json.to_string(),
        ))
        .await
        .unwrap();
}

async fn next_json(client: &mut Framed<DuplexStream, CastCodec>) -> Value {
    let message = client.next().await.unwrap().unwrap();
    serde_json::from_str(message.payload_utf8.as_deref().unwrap()).unwrap()
}

async fn launch(client: &mut Framed<DuplexStream, CastCodec>) -> String {
    send(
        client,
        ns::CONNECTION,
        "receiver-0",
        r#"{"type":"CONNECT"}"#,
    )
    .await;
    send(
        client,
        ns::RECEIVER,
        "receiver-0",
        r#"{"type":"LAUNCH","requestId":1,"appId":"APP1"}"#,
    )
    .await;
    let status = next_json(client).await;
    assert_eq!(status["type"], "RECEIVER_STATUS");
    let app = &status["status"]["applications"][0];
    assert_eq!(app["appId"], "APP1");
    assert_eq!(app["displayName"], "Fake App");
    assert_eq!(app["iconUrl"], "https://example.test/fake.png");
    assert_eq!(
        app["namespaces"],
        serde_json::json!([
            {"name": FAKE_NS},
            {"name": ns::MEDIA},
        ])
    );
    app["transportId"].as_str().unwrap().to_string()
}

// -- tests -----------------------------------------------------------------

#[tokio::test]
async fn launch_injects_player_scoped_settings() {
    let mut harness = setup().await;
    launch(&mut harness.client).await;

    assert_eq!(
        harness.launched_setting.lock().unwrap().as_deref(),
        Some("player override")
    );
}

#[tokio::test]
async fn unavailable_app_settings_return_launch_error() {
    let service = SettingsService::new(
        SettingsCatalog::default(),
        Arc::new(MemorySettingsPersistence::default()),
    )
    .await
    .expect("settings service");
    let player_settings = service.player("player-1").expect("player settings");
    let mut harness = setup_with_player_settings(player_settings).await;

    send(
        &mut harness.client,
        ns::CONNECTION,
        "receiver-0",
        r#"{"type":"CONNECT"}"#,
    )
    .await;
    send(
        &mut harness.client,
        ns::RECEIVER,
        "receiver-0",
        r#"{"type":"LAUNCH","requestId":7,"appId":"APP1"}"#,
    )
    .await;

    let response = next_json(&mut harness.client).await;
    assert_eq!(response["type"], "LAUNCH_ERROR");
    assert_eq!(response["requestId"], 7);
}

#[tokio::test]
async fn launch_load_and_play_end_to_end() {
    let mut harness = setup().await;
    let client = &mut harness.client;
    let transport = launch(client).await;

    // Subscribe to the app transport; the hub replies with the current (empty) status.
    send(client, ns::CONNECTION, &transport, r#"{"type":"CONNECT"}"#).await;
    let connect_status = next_json(client).await;
    assert_eq!(connect_status["type"], "MEDIA_STATUS");
    assert_eq!(connect_status["status"], serde_json::json!([]));

    // LOAD -> IDLE/LOADING, then resolved LOADING, then BUFFERING.
    send(
        client,
        ns::MEDIA,
        &transport,
        r#"{"type":"LOAD","requestId":2,"media":{"contentId":"abc","contentType":"video/mp4"}}"#,
    )
    .await;

    let loading = next_json(client).await;
    assert_eq!(loading["status"][0]["playerState"], "IDLE");
    assert_eq!(
        loading["status"][0]["extendedStatus"]["playerState"],
        "LOADING"
    );

    let resolved_loading = next_json(client).await;
    assert_eq!(
        resolved_loading["status"][0]["extendedStatus"]["playerState"],
        "LOADING"
    );

    let buffering = next_json(client).await;
    assert_eq!(buffering["status"][0]["playerState"], "BUFFERING");
    // The DASH stream URL was rewritten to the manifest proxy.
    let content_url = buffering["status"][0]["media"]["contentUrl"]
        .as_str()
        .unwrap();
    assert!(content_url.contains("/manifest/"), "url = {content_url}");
    assert_eq!(
        buffering["status"][0]["media"]["metadata"]["title"],
        "Fake Title"
    );

    // PLAY -> PLAYING.
    send(
        client,
        ns::MEDIA,
        &transport,
        r#"{"type":"PLAY","requestId":3,"mediaSessionId":2}"#,
    )
    .await;
    let playing = next_json(client).await;
    assert_eq!(playing["status"][0]["playerState"], "PLAYING");
    assert_eq!(
        playing["status"][0]["supportedMediaCommands"]
            .as_i64()
            .unwrap()
            & 15,
        15
    );

    // The player received Load then Play; the manifest proxy was registered.
    let commands = harness.player.commands();
    assert!(matches!(commands.first(), Some(PlayerCommand::Load { .. })));
    assert!(matches!(commands.last(), Some(PlayerCommand::Play { .. })));
    if let Some(PlayerCommand::Load { media, .. }) = commands.first() {
        assert!(media.streams[0].url.contains("/manifest/"));
    }
    assert!(harness
        .proxy
        .events
        .lock()
        .unwrap()
        .iter()
        .any(|event| event.starts_with("+manifest:")));
}

#[tokio::test]
async fn load_failure_sends_load_failed() {
    let mut harness = setup().await;
    let client = &mut harness.client;
    let transport = launch(client).await;
    send(client, ns::CONNECTION, &transport, r#"{"type":"CONNECT"}"#).await;
    let _ = next_json(client).await; // connect status

    send(
        client,
        ns::MEDIA,
        &transport,
        r#"{"type":"LOAD","requestId":9,"media":{"contentId":"fail","contentType":"video/mp4"}}"#,
    )
    .await;

    // IDLE/LOADING broadcast, then LOAD_FAILED to the sender, then an ERROR status.
    let loading = next_json(client).await;
    assert_eq!(
        loading["status"][0]["extendedStatus"]["playerState"],
        "LOADING"
    );

    let failed = next_json(client).await;
    assert_eq!(failed["type"], "LOAD_FAILED");
    assert_eq!(failed["requestId"], 9);
    assert_eq!(failed["reason"], "CONTENT_UNAVAILABLE");

    let idle = next_json(client).await;
    assert_eq!(idle["type"], "MEDIA_STATUS");
    assert_eq!(idle["status"][0]["idleReason"], "ERROR");
    assert_eq!(idle["requestId"], 0);
}

#[tokio::test]
async fn primary_player_report_broadcasts_status() {
    let mut harness = setup().await;
    let transport = {
        let client = &mut harness.client;
        let transport = launch(client).await;
        send(client, ns::CONNECTION, &transport, r#"{"type":"CONNECT"}"#).await;
        let _ = next_json(client).await; // connect status
                                         // LOAD so there is media to report against, then drain its 3 statuses.
        send(
            client,
            ns::MEDIA,
            &transport,
            r#"{"type":"LOAD","requestId":2,"media":{"contentId":"abc"}}"#,
        )
        .await;
        for _ in 0..3 {
            let _ = next_json(client).await;
        }
        transport
    };

    // A player state report from the player bridge.
    harness
        .hub
        .send(PlayerReport::State {
            buffered_until: None,
            live_seekable_range: None,
            playback_rate_range: None,
            video_quality: None,
            metrics: None,
            video_info: None,
            load_id: None,
            session_id: transport.clone(),
            player_state: PlayerState::Playing,
            window_relative: false,
            current_time: 33.5,
            duration: Some(120.0),
            idle_reason: None,
        })
        .await
        .unwrap();

    let status = next_json(&mut harness.client).await;
    assert_eq!(status["type"], "MEDIA_STATUS");
    assert_eq!(status["status"][0]["playerState"], "PLAYING");
    assert_eq!(status["status"][0]["currentTime"], 33.5);
}

#[tokio::test]
async fn receiver_status_lists_running_app() {
    let mut harness = setup().await;
    let client = &mut harness.client;
    let transport = launch(client).await;
    // A sender subscribing to the app transport marks the app sender-connected.
    send(client, ns::CONNECTION, &transport, r#"{"type":"CONNECT"}"#).await;
    let _ = next_json(client).await; // connect status

    send(
        client,
        ns::RECEIVER,
        "receiver-0",
        r#"{"type":"GET_STATUS","requestId":5}"#,
    )
    .await;
    let status = next_json(client).await;
    assert_eq!(status["type"], "RECEIVER_STATUS");
    assert_eq!(status["requestId"], 5);
    assert_eq!(status["status"]["applications"][0]["appId"], "APP1");
    assert_eq!(status["status"]["applications"][0]["senderConnected"], true);
}

#[tokio::test]
async fn relaunching_running_app_joins_existing_session() {
    let mut harness = setup().await;
    let client = &mut harness.client;
    let transport = launch(client).await;

    // A restarted sender re-sends LAUNCH for the running app: it must rejoin
    // the same session rather than tear it down.
    send(
        client,
        ns::RECEIVER,
        "receiver-0",
        r#"{"type":"LAUNCH","requestId":2,"appId":"APP1"}"#,
    )
    .await;
    let status = next_json(client).await;
    assert_eq!(status["type"], "RECEIVER_STATUS");
    assert_eq!(status["requestId"], 2);
    let apps = status["status"]["applications"].as_array().unwrap();
    assert_eq!(apps.len(), 1);
    assert_eq!(apps[0]["transportId"], transport.as_str());

    send(client, ns::CONNECTION, &transport, r#"{"type":"CONNECT"}"#).await;
    let _ = next_json(client).await; // connect status
    send(client, FAKE_NS, &transport, r#"{"type":"PING"}"#).await;
    assert_eq!(next_json(client).await["type"], "PONG");
}

#[tokio::test]
async fn custom_namespace_message_is_handled_and_replies() {
    let mut harness = setup().await;
    let client = &mut harness.client;
    let transport = launch(client).await;
    send(client, ns::CONNECTION, &transport, r#"{"type":"CONNECT"}"#).await;
    let _ = next_json(client).await; // connect status

    // A message on the app's custom namespace reaches on_message, which replies
    // to the sender via ctx.send_custom.
    send(client, FAKE_NS, &transport, r#"{"type":"PING"}"#).await;
    let reply = next_json(client).await;
    assert_eq!(reply["type"], "PONG");
    assert_eq!(reply["echo"], "PING");
}

#[tokio::test]
async fn app_driven_playback_uses_canonical_media_path() {
    let mut harness = setup().await;
    let client = &mut harness.client;
    let transport = launch(client).await;
    send(client, ns::CONNECTION, &transport, r#"{"type":"CONNECT"}"#).await;
    let _ = next_json(client).await;

    send(client, FAKE_NS, &transport, r#"{"type":"PUSH_MEDIA"}"#).await;
    let loading = next_json(client).await;
    let buffering = next_json(client).await;
    assert_eq!(
        loading["status"][0]["extendedStatus"]["playerState"],
        "LOADING"
    );
    assert_eq!(loading["status"][0]["mediaSessionId"], 2);
    assert_eq!(buffering["status"][0]["playerState"], "BUFFERING");
    assert_eq!(buffering["status"][0]["currentTime"], 7.0);

    send(client, FAKE_NS, &transport, r#"{"type":"APP_PAUSE"}"#).await;
    assert_eq!(
        next_json(client).await["status"][0]["playerState"],
        "PAUSED"
    );
    send(client, FAKE_NS, &transport, r#"{"type":"APP_SEEK"}"#).await;
    assert_eq!(next_json(client).await["status"][0]["currentTime"], 33.0);
    send(client, FAKE_NS, &transport, r#"{"type":"APP_PLAY"}"#).await;
    assert_eq!(
        next_json(client).await["status"][0]["playerState"],
        "PLAYING"
    );
    send(client, FAKE_NS, &transport, r#"{"type":"APP_STOP"}"#).await;
    let stopped = next_json(client).await;
    assert_eq!(stopped["status"][0]["playerState"], "IDLE");
    assert_eq!(stopped["status"][0]["idleReason"], "CANCELLED");

    let commands = harness.player.commands();
    assert!(matches!(commands[0], PlayerCommand::Load { .. }));
    assert!(matches!(commands[1], PlayerCommand::Pause { .. }));
    assert!(matches!(
        commands[2],
        PlayerCommand::Seek { position: 33.0, .. }
    ));
    assert!(matches!(commands[3], PlayerCommand::Play { .. }));
    assert!(matches!(commands[4], PlayerCommand::Stop { .. }));
}

#[tokio::test]
async fn metadata_only_updates_the_current_load_once() {
    let mut harness = setup().await;
    let client = &mut harness.client;
    let transport = launch(client).await;
    send(client, ns::CONNECTION, &transport, r#"{"type":"CONNECT"}"#).await;
    let _ = next_json(client).await;
    send(client, FAKE_NS, &transport, r#"{"type":"PUSH_MEDIA"}"#).await;
    let _ = next_json(client).await;
    let buffering = next_json(client).await;
    send(client, FAKE_NS, &transport, r#"{"type":"METADATA"}"#).await;
    let update = next_json(client).await;
    let status = &update["status"][0];
    assert_eq!(
        status["mediaSessionId"],
        buffering["status"][0]["mediaSessionId"]
    );
    assert_eq!(status["currentTime"], 7.0);
    assert_eq!(status["media"]["metadata"]["title"], "App-driven media");
    assert_eq!(status["media"]["metadata"]["subtitle"], "Series");
    send(client, FAKE_NS, &transport, r#"{"type":"APP_PAUSE"}"#).await;
    assert_eq!(
        next_json(client).await["status"][0]["playerState"],
        "PAUSED"
    );
    let commands = harness.player.commands();
    assert_eq!(commands.len(), 3);
    assert!(matches!(commands[0], PlayerCommand::Load { .. }));
    assert!(matches!(&commands[1],
        PlayerCommand::Metadata { title: Some(title), subtitle: Some(subtitle), .. }
        if title == "App-driven media" && subtitle == "Series"));
    assert!(matches!(commands[2], PlayerCommand::Pause { .. }));
}

/// An app session whose `resolve_license` reverses the challenge instead of
/// forwarding (proving the override is used, no network involved).
struct LicenseSession;

#[async_trait]
impl AppSession for LicenseSession {
    async fn resolve_media(
        &self,
        _ctx: &AppContext,
        _request: &LoadRequest,
    ) -> Result<PlaybackMedia, MediaResolveError> {
        Err(MediaResolveError::internal("UNUSED"))
    }

    async fn resolve_license(
        &self,
        _ctx: &AppContext,
        request: vibecast_sdk::LicenseRequest,
        _route: vibecast_sdk::LicenseRoute,
        _forward: &dyn vibecast_sdk::LicenseForwarder,
    ) -> vibecast_sdk::LicenseResponse {
        let mut body = request.body;
        body.reverse();
        vibecast_sdk::LicenseResponse {
            body,
            content_type: "application/xprotobuf".into(),
            status: 200,
        }
    }
}

#[tokio::test]
async fn app_resolve_license_override_is_used() {
    use std::collections::HashMap;
    use std::path::PathBuf;

    use vibecast_player_api::{LicenseHandler, LicenseRequest as WireLicenseRequest, RouteId};

    use crate::proxy::{LicenseRoute, SessionProxy};

    let app: Arc<dyn AppSession> = Arc::new(LicenseSession);
    let ctx = AppContext::new(
        "s",
        "s",
        "APP1",
        reqwest::Client::new(),
        ReceiverContext::new("Living Room", "Chromecast", "dev-1", PathBuf::from("/tmp")),
        Arc::new(vibecast_sdk::NoopSenderChannel),
    );
    let license_routes = HashMap::from([(
        RouteId::license(0),
        LicenseRoute {
            system: vibecast_sdk::DrmSystem::ClearKey,
            upstream_url: "https://unused.example/license".into(),
            headers: http::HeaderMap::new(),
        },
    )]);
    let proxy = SessionProxy::new(app, ctx, HashMap::new(), license_routes);

    let request = WireLicenseRequest {
        session_id: "s".into(),
        body: b"abc".to_vec(),
        content_type: "application/octet-stream".into(),
        route_id: Some(RouteId::license(0)),
        headers: http::HeaderMap::new(),
    };
    let response = proxy.handle_license(request).await.unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"cba");
    assert_eq!(response.content_type, "application/xprotobuf");
}

#[tokio::test]
async fn platform_get_device_info() {
    let mut harness = setup().await;
    let client = &mut harness.client;
    send(
        client,
        ns::CONNECTION,
        "receiver-0",
        r#"{"type":"CONNECT"}"#,
    )
    .await;
    send(
        client,
        ns::DISCOVERY,
        "receiver-0",
        r#"{"type":"GET_DEVICE_INFO","requestId":3}"#,
    )
    .await;
    let reply = next_json(client).await;
    assert_eq!(reply["type"], "DEVICE_INFO");
    assert_eq!(reply["friendlyName"], "Living Room");
    assert_eq!(reply["deviceId"], "dev-1");
}

#[tokio::test]
async fn platform_setup_returns_eureka_info() {
    let mut harness = setup().await;
    let client = &mut harness.client;
    send(
        client,
        ns::CONNECTION,
        "receiver-0",
        r#"{"type":"CONNECT"}"#,
    )
    .await;
    send(
        client,
        ns::SETUP,
        "receiver-0",
        r#"{"type":"eureka_info","requestId":8}"#,
    )
    .await;
    let reply = next_json(client).await;
    assert_eq!(reply["type"], "eureka_info");
    assert_eq!(reply["response_code"], 200);
    assert_eq!(reply["data"]["device_info"]["ssdp_udn"], "dev-1");
}

#[tokio::test]
async fn platform_app_availability_marks_registered_app() {
    let mut harness = setup().await;
    let client = &mut harness.client;
    send(
        client,
        ns::CONNECTION,
        "receiver-0",
        r#"{"type":"CONNECT"}"#,
    )
    .await;
    send(
        client,
        ns::RECEIVER,
        "receiver-0",
        r#"{"type":"GET_APP_AVAILABILITY","requestId":4,"appId":["APP1","UNKNOWN"]}"#,
    )
    .await;
    let reply = next_json(client).await;
    assert_eq!(reply["type"], "GET_APP_AVAILABILITY");
    assert_eq!(reply["availability"]["APP1"], "APP_AVAILABLE");
    assert_eq!(reply["availability"]["UNKNOWN"], "APP_AVAILABLE");
}

#[tokio::test]
async fn platform_set_volume_broadcasts_receiver_status() {
    let mut harness = setup().await;
    let client = &mut harness.client;
    send(
        client,
        ns::CONNECTION,
        "receiver-0",
        r#"{"type":"CONNECT"}"#,
    )
    .await;
    send(
        client,
        ns::RECEIVER,
        "receiver-0",
        r#"{"type":"SET_VOLUME","requestId":6,"volume":{"level":0.5}}"#,
    )
    .await;
    let reply = next_json(client).await;
    assert_eq!(reply["type"], "RECEIVER_STATUS");
    assert_eq!(reply["status"]["volume"]["level"], 0.5);
    // muted was omitted, so it stays at its prior value.
    assert_eq!(reply["status"]["volume"]["muted"], false);
    send(
        client,
        ns::RECEIVER,
        "receiver-0",
        r#"{"type":"SET_VOLUME","requestId":7,"volume":{"level":2,"muted":true}}"#,
    )
    .await;
    assert_eq!(next_json(client).await["type"], "INVALID_REQUEST");
    send(
        client,
        ns::RECEIVER,
        "receiver-0",
        r#"{"type":"GET_STATUS","requestId":8}"#,
    )
    .await;
    assert_eq!(
        next_json(client).await["status"]["volume"],
        reply["status"]["volume"]
    );
}

#[tokio::test]
async fn output_combines_receiver_and_stream_volume_without_changing_their_status() {
    let mut harness = setup().await;
    let client = &mut harness.client;
    let transport = launch(client).await;
    send(client, ns::CONNECTION, &transport, r#"{"type":"CONNECT"}"#).await;
    let _ = next_json(client).await;
    send(
        client,
        ns::MEDIA,
        &transport,
        r#"{"type":"LOAD","requestId":2,"media":{"contentId":"abc"}}"#,
    )
    .await;
    for _ in 0..3 {
        let _ = next_json(client).await;
    }
    send(
        client,
        ns::RECEIVER,
        "receiver-0",
        r#"{"type":"SET_VOLUME","requestId":3,"volume":{"level":0.5,"muted":true}}"#,
    )
    .await;
    assert_eq!(next_json(client).await["status"]["volume"]["level"], 0.5);
    send(
        client,
        ns::MEDIA,
        &transport,
        r#"{"type":"SET_VOLUME","requestId":4,"mediaSessionId":2,"volume":{"level":0.4,"muted":false}}"#,
    )
    .await;
    let status = next_json(client).await;
    assert_eq!(status["status"][0]["volume"]["level"], 0.4);
    assert_eq!(status["status"][0]["volume"]["muted"], false);
    send(
        client,
        ns::RECEIVER,
        "receiver-0",
        r#"{"type":"SET_VOLUME","requestId":5,"volume":{"muted":false}}"#,
    )
    .await;
    assert_eq!(next_json(client).await["status"]["volume"]["level"], 0.5);
    let output: Vec<_> = harness
        .player
        .commands()
        .into_iter()
        .filter_map(|command| match command {
            PlayerCommand::Volume { level, muted, .. } => Some((level, muted)),
            _ => None,
        })
        .collect();
    assert_eq!(output, [(0.5, true), (0.2, true), (0.2, false)]);
}

#[tokio::test]
async fn replacing_a_playing_app_stops_its_player_and_unregisters_its_routes() {
    let mut harness = setup().await;
    let client = &mut harness.client;
    let first = launch(client).await;
    send(client, ns::CONNECTION, &first, r#"{"type":"CONNECT"}"#).await;
    let _ = next_json(client).await;
    send(
        client,
        ns::MEDIA,
        &first,
        r#"{"type":"LOAD","requestId":2,"media":{"contentId":"abc","contentType":"video/mp4"}}"#,
    )
    .await;
    for _ in 0..3 {
        let _ = next_json(client).await;
    }
    // Complete startup before switching applications. A switch during
    // buffering would cancel the pending LOAD instead.
    harness
        .hub
        .send(PlayerReport::State {
            session_id: first.clone(),
            load_id: Some(1),
            player_state: PlayerState::Playing,
            window_relative: false,
            current_time: 1.0,
            duration: None,
            idle_reason: None,
            playback_rate_range: None,
            video_quality: None,
            metrics: None,
            video_info: None,
            buffered_until: None,
            live_seekable_range: None,
        })
        .await
        .unwrap();
    assert_eq!(
        next_json(client).await["status"][0]["playerState"],
        "PLAYING"
    );
    send(
        client,
        ns::RECEIVER,
        "receiver-0",
        r#"{"type":"LAUNCH","requestId":3,"appId":"APP2"}"#,
    )
    .await;
    let status = next_json(client).await;
    let apps = status["status"]["applications"].as_array().unwrap();
    assert_eq!(apps.len(), 1);
    assert_eq!(apps[0]["appId"], "APP2");
    assert_ne!(apps[0]["transportId"], first);
    assert!(
        matches!(harness.player.commands().last(),Some(PlayerCommand::Stop{session_id}) if session_id==&first)
    );
    let routes = harness.proxy.events.lock().unwrap();
    assert!(routes.contains(&format!("-manifest:{first}")));
    assert!(routes.contains(&format!("-license:{first}")));
}

#[tokio::test]
async fn superseding_unresolved_load_cancels_the_original_request() {
    let mut harness = setup().await;
    let client = &mut harness.client;
    let transport = launch(client).await;
    send(client, ns::CONNECTION, &transport, r#"{"type":"CONNECT"}"#).await;
    next_json(client).await;
    send(
        client,
        ns::MEDIA,
        &transport,
        r#"{"type":"LOAD","requestId":41,"media":{"contentId":"pending"}}"#,
    )
    .await;
    assert_eq!(
        next_json(client).await["status"][0]["extendedStatus"]["playerState"],
        "LOADING"
    );
    for duplicate in [
        r#"{"type":"GET_STATUS","requestId":41}"#,
        r#"{"type":"LOAD","requestId":41,"media":{"contentId":"duplicate"}}"#,
    ] {
        send(client, ns::MEDIA, &transport, duplicate).await;
        let reply = next_json(client).await;
        assert_eq!(reply["type"], "INVALID_REQUEST");
        assert_eq!(reply["reason"], "DUPLICATE_REQUESTID");
        assert_eq!(reply["requestId"], 41);
    }
    send(
        client,
        ns::MEDIA,
        &transport,
        r#"{"type":"LOAD","requestId":42,"media":{"contentId":"replacement"}}"#,
    )
    .await;
    let mut cancelled = false;
    loop {
        let reply = next_json(client).await;
        if reply["type"] == "LOAD_CANCELLED" {
            assert_eq!(reply["requestId"], 41);
            cancelled = true;
        } else if reply["status"][0]["playerState"] == "BUFFERING" {
            assert_eq!(reply["requestId"], 42);
            break;
        }
    }
    assert!(cancelled);
}

#[tokio::test]
async fn live_window_limits_relative_seeks_and_stale_reports_cannot_advance_a_queue() {
    let mut harness = setup().await;
    let client = &mut harness.client;
    let transport = launch(client).await;
    send(client, ns::CONNECTION, &transport, r#"{"type":"CONNECT"}"#).await;
    next_json(client).await;
    send(client, ns::MEDIA, &transport, r#"{"type":"QUEUE_LOAD","requestId":7,"items":[{"media":{"contentId":"first"}},{"media":{"contentId":"second","streamType":"LIVE"}}]}"#).await;
    for _ in 0..3 {
        next_json(client).await;
    }
    let report = |id, ended| PlayerReport::State {
        load_id: Some(id),
        session_id: transport.clone(),
        player_state: if ended {
            PlayerState::Idle
        } else {
            PlayerState::Playing
        },
        idle_reason: ended.then_some(cast_messages::IdleReason::Finished),
        duration: None,
        window_relative: false,
        current_time: 108.0,
        playback_rate_range: Some([80, 150]),
        video_quality: None,
        metrics: None,
        video_info: Some(cast_messages::VideoInformation {
            width: if id == 1 { 640 } else { 1920 },
            height: if id == 1 { 360 } else { 1080 },
            hdr_type: cast_messages::HdrType::Sdr,
        }),
        buffered_until: None,
        live_seekable_range: Some(cast_messages::LiveSeekableRange {
            start: 100.0,
            end: 120.0,
            is_moving_window: true,
            is_live_done: false,
        }),
    };
    harness.hub.send(report(1, true)).await.unwrap();
    for _ in 0..3 {
        let status = next_json(client).await;
        assert_eq!(status["status"][0]["currentItemId"], 2);
    }
    harness.hub.send(report(1, true)).await.unwrap();
    harness.hub.send(report(1, false)).await.unwrap();
    harness.hub.send(report(2, false)).await.unwrap();
    let status = next_json(client).await;
    assert_eq!(
        status["status"][0]["videoInfo"],
        serde_json::json!({"width":1920,"height":1080,"hdrType":"sdr"})
    );
    assert_eq!(status["status"][0]["liveSeekableRange"]["start"], 100.0);
    assert_eq!(status["status"][0]["mediaSessionId"], 2);
    send(
        client,
        ns::MEDIA,
        &transport,
        r#"{"type":"SEEK","requestId":8,"relativeTime":-40,"mediaSessionId":2}"#,
    )
    .await;
    assert_eq!(next_json(client).await["status"][0]["currentTime"], 100.0);
    send(
        client,
        ns::MEDIA,
        &transport,
        r#"{"type":"SET_PLAYBACK_RATE","requestId":9,"playbackRate":1.5,"mediaSessionId":2}"#,
    )
    .await;
    assert_eq!(next_json(client).await["status"][0]["playbackRate"], 1.5);
}

#[tokio::test]
async fn player_rejecting_initial_load_returns_correlated_failure() {
    let mut harness = setup().await;
    let client = &mut harness.client;
    let transport = launch(client).await;
    send(client, ns::CONNECTION, &transport, r#"{"type":"CONNECT"}"#).await;
    next_json(client).await;
    send(
        client,
        ns::MEDIA,
        &transport,
        r#"{"type":"LOAD","requestId":13,"media":{"contentId":"abc"}}"#,
    )
    .await;
    for _ in 0..3 {
        next_json(client).await;
    }
    harness
        .hub
        .send(PlayerReport::Error {
            session_id: transport,
            load_id: Some(1),
            code: "PLAYBACK_LOAD_FAILED".into(),
            message: "player rejected media".into(),
        })
        .await
        .unwrap();
    let failure = next_json(client).await;
    assert_eq!(failure["type"], "LOAD_FAILED");
    assert_eq!(failure["requestId"], 13);
    assert_eq!(next_json(client).await["status"][0]["idleReason"], "ERROR");
}

#[tokio::test]
async fn cancelling_preload_releases_only_the_speculative_route() {
    let mut harness = setup().await;
    let client = &mut harness.client;
    let transport = launch(client).await;
    send(client, ns::CONNECTION, &transport, r#"{"type":"CONNECT"}"#).await;
    next_json(client).await;
    send(client, ns::MEDIA, &transport, r#"{"type":"QUEUE_LOAD","requestId":7,"items":[{"media":{"contentId":"first"}},{"media":{"contentId":"second"},"preloadTime":10}]}"#).await;
    for _ in 0..3 {
        next_json(client).await;
    }
    harness.proxy.events.lock().unwrap().clear();
    harness
        .hub
        .send(PlayerReport::State {
            session_id: transport.clone(),
            load_id: Some(1),
            player_state: PlayerState::Playing,
            window_relative: false,
            current_time: 112.0,
            duration: Some(120.0),
            idle_reason: None,
            live_seekable_range: None,
            buffered_until: None,
            playback_rate_range: None,
            video_quality: None,
            metrics: None,
            video_info: None,
        })
        .await
        .unwrap();
    next_json(client).await;
    let ready = tokio::time::timeout(std::time::Duration::from_secs(3), next_json(client))
        .await
        .unwrap();
    assert_eq!(ready["status"][0]["preloadedItemId"], 2);
    let commands = harness.player.commands();
    let Some(PlayerCommand::Preload {
        media: Some(media),
        preload_id,
        ..
    }) = commands.last()
    else {
        panic!("missing player preparation")
    };
    let route = format!("{transport}-preload-{preload_id}");
    assert!(media.streams[0].url.contains(&route));
    send(
        client,
        ns::MEDIA,
        &transport,
        r#"{"type":"SEEK","requestId":8,"currentTime":5,"mediaSessionId":2}"#,
    )
    .await;
    let status = next_json(client).await;
    assert!(status["status"][0].get("preloadedItemId").is_none());
    assert!(harness.player.commands().iter().any(
        |cmd| matches!(cmd,PlayerCommand::Preload{media:None,preload_id:id,..} if id==preload_id)
    ));
    let events = harness.proxy.events.lock().unwrap();
    assert!(events.contains(&format!("-manifest:{route}")));
    assert!(!events.contains(&format!("-manifest:{transport}")));
}
