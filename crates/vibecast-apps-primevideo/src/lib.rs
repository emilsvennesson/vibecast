//! Bundled Amazon Prime Video app.
//!
//! The launched `PrimeSession` owns all mutable auth/playback state behind a
//! `tokio::Mutex`. Content classification mirrors Amazon's current
//! `ATVGCastReceiver`: titles resolve through one of three pipelines
//! (VOD, live, live-linear) selected from the sender's envelope and
//! `videoMaterialType`, retried once when Prime's `WrongApi` errors demand a
//! different pipeline. Prime's custom Widevine flow runs through the SDK
//! license hook, refreshing playback envelopes and actor tokens before they
//! expire. A per-player `stream_quality` setting can force Prime's full
//! ladder regardless of what the player reports.

#![forbid(unsafe_code)]

mod api;
mod models;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Map, Value};
use tokio::sync::Mutex;
use url::Url;
use vibecast_sdk::{
    normalize_stream_type, AppContext, AppManifest, AppProvider, AppSession, AppSettingsSchema,
    ChoiceOption, DrmInfo, DrmSystem, LaunchCredentials, LaunchError, LicenseForwarder,
    LicenseRequest, LicenseResponse, LicenseRoute, LoadRequest, MediaMetadata, MediaResolveCode,
    MediaResolveError, MessageDisposition, PlaybackMedia, PlaybackStream, PlayerCapabilities,
    SettingDescriptor, SettingKey, SettingScope, StreamType,
};

use crate::api::{
    now_ms, ContentKind, PlaybackResourcesParams, PrimeApiConfig, PrimeError,
    PrimePlaybackResources, PrimeVideoApi, WidevineLicenseParams,
};
use crate::models::{
    ApplySettingsMessage, PreloadMessage, PrimeMessage, PrimeResponse, RegisterMessage,
    XpErrorPayload,
};

const NS_PRIME: &str = "urn:x-cast:com.amazon.primevideo.cast";
const APP_IDS: &[&str] = &["17608BC8"];
const ICON_URL: &str = "https://lh3.googleusercontent.com/QYGuZRR5YakSPcLFA65pr9BSwrvCpOjcsWiRaMN58t8374iv1HxlRs1mNQm3o0MEq5jmwMtEarN2CLI";
/// Marketplace default when the sender does not announce one (rest-of-EU).
const DEFAULT_MARKETPLACE_ID: &str = "A3K6Y4MI8GDYMT";
const DEFAULT_LOCALE: &str = "en_US";
/// Refresh the actor token when it expires within this many milliseconds.
const TOKEN_REFRESH_MARGIN_MS: i64 = 300_000;
/// Refresh a playback envelope when it expires within this many milliseconds.
const ENVELOPE_REFRESH_MARGIN_MS: i64 = 60_000;

const STREAM_QUALITY_KEY: SettingKey<String> = SettingKey::new("stream_quality");

/// How Prime's device profile is derived from the bound player.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum StreamQuality {
    /// Follow what the player reports it supports.
    #[default]
    Auto,
    /// Always request Prime's full ladder (UHD, HEVC, HDR, high frame
    /// rates); the player's ABR still picks what it can decode.
    Highest,
}

impl StreamQuality {
    fn from_snapshot(snapshot: &vibecast_sdk::SettingsSnapshot) -> Self {
        snapshot
            .get(STREAM_QUALITY_KEY)
            .ok()
            .flatten()
            .as_deref()
            .map(Self::parse)
            .unwrap_or_default()
    }

    fn parse(value: &str) -> Self {
        match value {
            "highest" => Self::Highest,
            _ => Self::Auto,
        }
    }
}

/// Build the Prime API config from a player's neutral capabilities.
fn api_config(caps: &PlayerCapabilities) -> PrimeApiConfig {
    PrimeApiConfig {
        display_width: caps.max_resolution.width,
        display_height: caps.max_resolution.height,
        hdcp_level: caps.hdcp_level.clone().unwrap_or_else(|| "1.4".to_string()),
        max_video_resolution: amazon_max_resolution(caps.max_resolution.height),
        supported_codecs: amazon_codecs(&caps.video_codecs),
        dynamic_range_formats: amazon_dynamic_range(&caps.hdr_formats),
        supported_frame_rates: amazon_frame_rates(&caps.frame_rates),
        ..PrimeApiConfig::default()
    }
}

/// Override the capability fields with Prime's full ladder (the
/// `stream_quality = highest` setting). HDCP and endpoint fields stay
/// truthful: lying about the link only locks UHD or breaks output.
fn with_highest_ladder(mut config: PrimeApiConfig) -> PrimeApiConfig {
    config.display_width = 3840;
    config.display_height = 2160;
    config.max_video_resolution = "2160p".to_string();
    config.supported_codecs = vec!["H265".to_string(), "H264".to_string()];
    config.dynamic_range_formats = vec!["HDR10".to_string(), "DolbyVision".to_string()];
    config.supported_frame_rates = vec!["Standard".to_string(), "High".to_string()];
    config
}

/// Map a max output height to Prime's `maxVideoResolution` tier.
fn amazon_max_resolution(height: u32) -> String {
    match height {
        0..=1079 => "576p",
        1080..=2159 => "1080p",
        _ => "2160p",
    }
    .to_string()
}

/// Map neutral video-codec tokens to Prime's V2 codec vocabulary, preserving
/// order.
fn amazon_codecs(video_codecs: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for codec in video_codecs {
        let mapped = match codec.as_str() {
            "hevc" | "h265" => "H265",
            "h264" | "avc" => "H264",
            "av1" => "AV1",
            _ => continue,
        };
        let mapped = mapped.to_string();
        if !out.contains(&mapped) {
            out.push(mapped);
        }
    }
    if out.is_empty() {
        out.push("H264".to_string());
    }
    out
}

/// Map neutral HDR tokens to Prime's V2 `dynamicRangeFormats`; players with
/// no mappable format report SDR (`None`).
fn amazon_dynamic_range(hdr_formats: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for format in hdr_formats {
        let mapped = match format.as_str() {
            "hdr10" => "HDR10",
            "dolbyvision" => "DolbyVision",
            _ => continue,
        };
        let mapped = mapped.to_string();
        if !out.contains(&mapped) {
            out.push(mapped);
        }
    }
    if out.is_empty() {
        out.push("None".to_string());
    }
    out
}

/// Map available frame rates to Prime's `frameRates` tiers.
fn amazon_frame_rates(frame_rates: &[u32]) -> Vec<String> {
    if frame_rates.iter().any(|fps| *fps > 30) {
        vec!["Standard".to_string(), "High".to_string()]
    } else {
        vec!["Standard".to_string()]
    }
}

/// Prime Video app provider.
#[derive(Debug, Clone, Default)]
pub struct PrimeVideo;

impl PrimeVideo {
    /// Construct the provider.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl AppProvider for PrimeVideo {
    fn manifest(&self) -> AppManifest {
        let settings = AppSettingsSchema::with_display_name(
            "primevideo",
            "Prime Video",
            vec![SettingDescriptor::Choice {
                key: STREAM_QUALITY_KEY.as_str().to_owned(),
                label: "Stream quality".to_owned(),
                description: Some(
                    "Automatic requests what this player reports it supports. Highest always \
                     requests Prime's top ladder (UHD, HEVC, HDR10/Dolby Vision, high frame \
                     rates); playback may fail if this player cannot decode it."
                        .to_owned(),
                ),
                scope: SettingScope::AppPlayer,
                default: "auto".to_owned(),
                choices: vec![
                    ChoiceOption::new("auto", "Automatic"),
                    ChoiceOption::new("highest", "Highest available"),
                ],
            }],
        )
        .expect("static Prime Video settings must be valid");
        AppManifest::new("primevideo", APP_IDS, "Prime Video", settings)
            .with_icon_url(ICON_URL)
            .with_namespaces(&[NS_PRIME])
    }

    async fn launch(
        &self,
        ctx: &AppContext,
        credentials: LaunchCredentials,
    ) -> Result<Arc<dyn AppSession>, LaunchError> {
        Ok(Arc::new(PrimeSession {
            http: ctx.http.clone(),
            base_config: api_config(&ctx.receiver.capabilities),
            state: Mutex::new(PrimeState {
                marketplace_id: DEFAULT_MARKETPLACE_ID.to_string(),
                locale: DEFAULT_LOCALE.to_string(),
                device_id: Some(ctx.receiver.device_id.clone()),
                actor_access_token: credentials.credentials,
                ..PrimeState::default()
            }),
        }))
    }
}

/// Envelope + classification state for one title.
#[derive(Debug, Clone, Default)]
struct TitlePlaybackState {
    playback_envelope: String,
    correlation_id: Option<String>,
    /// Epoch milliseconds when the envelope expires, when known.
    envelope_expires_at: Option<i64>,
    session_handoff_token: Option<String>,
    /// The sender-minted envelope classification (`VOD`/`LIVE`/`LINEAR`).
    playback_resource_type: Option<String>,
    /// The pipeline that served the last successful load.
    content_kind: ContentKind,
    /// Stable per-playback session id, sent with live/linear requests.
    user_watch_session_id: String,
}

#[derive(Debug, Default)]
struct PrimeState {
    marketplace_id: String,
    locale: String,
    actor_id: Option<String>,
    device_id: Option<String>,
    actor_access_token: Option<String>,
    actor_refresh_token: Option<String>,
    account_refresh_token: Option<String>,
    /// Epoch milliseconds when the actor token expires, when known.
    actor_token_expires_at: Option<i64>,
    title_state: HashMap<String, TitlePlaybackState>,
    current_title_id: Option<String>,
}

#[derive(Debug)]
struct ResolveInputs {
    token: String,
    device_id: String,
    marketplace_id: String,
    locale: String,
    title: TitlePlaybackState,
}

/// A running Prime Video session owning its auth and title playback state.
struct PrimeSession {
    http: reqwest::Client,
    /// Auto-mode config derived from the bound player's capabilities; host
    /// fields double as test injection points.
    base_config: PrimeApiConfig,
    state: Mutex<PrimeState>,
}

impl PrimeSession {
    /// The API client for one resolve, adjusted for the player's quality
    /// setting.
    fn api(&self, quality: StreamQuality) -> PrimeVideoApi {
        let config = match quality {
            StreamQuality::Auto => self.base_config.clone(),
            StreamQuality::Highest => with_highest_ladder(self.base_config.clone()),
        };
        PrimeVideoApi::new(self.http.clone(), config)
    }

    /// The API client for calls that do not depend on the quality setting
    /// (auth, envelopes, licenses, metadata).
    fn base_api(&self) -> PrimeVideoApi {
        PrimeVideoApi::new(self.http.clone(), self.base_config.clone())
    }

    /// Refresh the actor access token when it is within its expiry margin,
    /// mirroring the receiver's hourly refresh.
    async fn refresh_actor_token_if_stale(&self, api: &PrimeVideoApi) {
        let refresh = {
            let state = self.state.lock().await;
            let Some(expires_at) = state.actor_token_expires_at else {
                return;
            };
            if expires_at - now_ms() > TOKEN_REFRESH_MARGIN_MS {
                return;
            }
            match (
                state.account_refresh_token.clone(),
                state.actor_refresh_token.clone(),
            ) {
                (Some(account), Some(actor)) => {
                    Some((account, actor, state.marketplace_id.clone()))
                }
                _ => return,
            }
        };
        let Some((account, actor, marketplace_id)) = refresh else {
            return;
        };
        match api
            .refresh_actor_token(&account, &actor, &marketplace_id)
            .await
        {
            Ok(tokens) => {
                let mut state = self.state.lock().await;
                state.actor_access_token = Some(tokens.actor_access_token);
                if let Some(refresh) = tokens.actor_refresh_token {
                    state.actor_refresh_token = Some(refresh);
                }
                state.actor_token_expires_at = tokens
                    .actor_access_token_expires_in
                    .map(|secs| now_ms() + i64::try_from(secs).unwrap_or(3600) * 1000);
            }
            Err(error) => {
                tracing::warn!(%error, "prime actor token refresh failed");
            }
        }
    }
}

#[async_trait]
impl AppSession for PrimeSession {
    async fn resolve_media(
        &self,
        ctx: &AppContext,
        request: &LoadRequest,
    ) -> Result<PlaybackMedia, MediaResolveError> {
        let title_id = request.media.content_id.trim();
        if title_id.is_empty() {
            return Err(MediaResolveError::invalid_request("INVALID_CONTENT_ID"));
        }

        let stream_type = normalize_stream_type(request.media.stream_type);
        let quality = StreamQuality::from_snapshot(&ctx.settings.snapshot());
        let mut inputs = {
            let state = self.state.lock().await;
            let token = state.actor_access_token.clone().ok_or_else(|| {
                MediaResolveError::new(MediaResolveCode::AuthRequired, "NOT_AUTHENTICATED")
            })?;
            let title = preload_for_title(request, &state, title_id);
            if title.playback_envelope.is_empty() {
                return Err(MediaResolveError::new(
                    MediaResolveCode::MissingContext,
                    "NO_PLAYBACK_ENVELOPE",
                ));
            }
            let device_id = device_id(request.custom_data.as_ref(), &state, ctx);
            let marketplace_id = marketplace_id(request.custom_data.as_ref(), &state);
            ResolveInputs {
                token,
                device_id,
                marketplace_id,
                locale: state.locale.clone(),
                title,
            }
        };
        self.refresh_actor_token_if_stale(&self.base_api()).await;
        // Re-read the token: the refresh above may have replaced it.
        inputs.token = self
            .state
            .lock()
            .await
            .actor_access_token
            .clone()
            .filter(|token| !token.is_empty())
            .ok_or_else(|| {
                MediaResolveError::new(MediaResolveCode::AuthRequired, "NOT_AUTHENTICATED")
            })?;

        let api = self.api(quality);
        if let Some(correlation_id) = inputs.title.correlation_id.clone() {
            match api
                .refresh_playback_envelope(
                    &inputs.token,
                    &inputs.device_id,
                    &inputs.marketplace_id,
                    title_id,
                    &correlation_id,
                )
                .await
            {
                Ok(refreshed) => {
                    inputs.title.playback_envelope = refreshed.playback_envelope;
                    inputs.title.correlation_id =
                        refreshed.correlation_id.or(inputs.title.correlation_id);
                    inputs.title.envelope_expires_at = refreshed.expires_at;
                }
                Err(error) => {
                    tracing::debug!(%error, title_id, "prime envelope refresh failed")
                }
            }
        }
        if inputs.title.user_watch_session_id.is_empty() {
            inputs.title.user_watch_session_id = uuid::Uuid::new_v4().to_string();
        }

        let mut kind = ContentKind::classify(
            video_material_type(request).as_deref(),
            inputs.title.playback_resource_type.as_deref(),
            stream_type,
        );
        let mut wrong_api_retried = false;
        let mut envelope_retried = false;
        let resources = loop {
            match api
                .get_playback_resources(PlaybackResourcesParams {
                    kind,
                    token: &inputs.token,
                    device_id: &inputs.device_id,
                    marketplace_id: &inputs.marketplace_id,
                    title_id,
                    playback_envelope: &inputs.title.playback_envelope,
                    locale: &inputs.locale,
                    user_watch_session_id: &inputs.title.user_watch_session_id,
                })
                .await
            {
                Ok(resources) => break resources,
                Err(PrimeError::Service { code, message }) => {
                    // Prime tells the receiver which pipeline serves the
                    // title when the receiver guessed wrong; retry once on
                    // the demanded pipeline.
                    if !wrong_api_retried {
                        if let Some(target) = ContentKind::from_wrong_api_code(&code) {
                            if target != kind {
                                tracing::info!(from = ?kind, to = ?target, title_id,
                                    "prime wrong-api retry");
                                kind = target;
                                wrong_api_retried = true;
                                continue;
                            }
                        }
                    }
                    // A stale envelope is refreshed once and the request
                    // retried, as the receiver's envelope controller does.
                    if !envelope_retried
                        && matches!(
                            code.as_str(),
                            "PlaybackEnvelope.Expired" | "PlaybackEnvelope.Invalid"
                        )
                    {
                        if let Some(correlation_id) = inputs.title.correlation_id.clone() {
                            match api
                                .refresh_playback_envelope(
                                    &inputs.token,
                                    &inputs.device_id,
                                    &inputs.marketplace_id,
                                    title_id,
                                    &correlation_id,
                                )
                                .await
                            {
                                Ok(refreshed) => {
                                    inputs.title.playback_envelope = refreshed.playback_envelope;
                                    inputs.title.correlation_id =
                                        refreshed.correlation_id.or(inputs.title.correlation_id);
                                    inputs.title.envelope_expires_at = refreshed.expires_at;
                                    envelope_retried = true;
                                    continue;
                                }
                                Err(error) => {
                                    tracing::warn!(%error, title_id,
                                        "prime envelope refresh before retry failed");
                                }
                            }
                        }
                    }
                    return Err(map_prime_error(
                        PrimeError::Service { code, message },
                        "PRIME_PLAYBACK_RESOURCES",
                    ));
                }
                Err(other) => {
                    return Err(map_prime_error(other, "PRIME_PLAYBACK_RESOURCES"));
                }
            }
        };

        let ordered_sets = ordered_url_sets(&resources);
        if ordered_sets.is_empty() {
            return Err(MediaResolveError::content_unavailable("NO_STREAM_URL"));
        }

        inputs.title.content_kind = kind;
        inputs.title.session_handoff_token = resources.session_handoff_token;
        {
            let mut state = self.state.lock().await;
            state
                .title_state
                .insert(title_id.to_string(), inputs.title.clone());
            state.current_title_id = Some(title_id.to_string());
            state.device_id = Some(inputs.device_id.clone());
            state.marketplace_id = inputs.marketplace_id.clone();
        }

        let base_api = self.base_api();
        let license_url = base_api.widevine_license_url(
            kind,
            &inputs.device_id,
            &inputs.marketplace_id,
            title_id,
            &inputs.locale,
        );
        let drm = DrmInfo::new(DrmSystem::Widevine, license_url);
        let segment_query = base_api.segment_query();
        let streams: Vec<PlaybackStream> = ordered_sets
            .into_iter()
            .map(|url| PlaybackStream {
                source: vibecast_sdk::StreamSource::Url(base_api.manifest_query(&url)),
                content_type: "application/dash+xml".to_string(),
                drm: Some(drm.clone()),
                segment_query: Some(segment_query.clone()),
                request_headers: Default::default(),
            })
            .collect();

        let metadata = request.media.metadata.as_ref();
        let mut title = metadata.and_then(metadata_title);
        let mut subtitle = metadata.and_then(metadata_subtitle);
        if title.is_none() || subtitle.is_none() {
            match base_api
                .get_catalog_metadata(
                    &inputs.token,
                    &inputs.device_id,
                    &inputs.marketplace_id,
                    title_id,
                    &inputs.locale,
                )
                .await
            {
                Ok(Some(catalog)) => {
                    if title.is_none() {
                        title = catalog.title;
                    }
                    if subtitle.is_none() {
                        subtitle = catalog.subtitle;
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::debug!(%error, title_id, "prime catalog metadata lookup failed")
                }
            }
        }

        Ok(PlaybackMedia {
            network: None,
            tracks: Vec::new(),
            ads: Default::default(),
            text_track_style: None,
            session_id: ctx.session_id.clone(),
            streams,
            // Both live pipelines are live streams to the player.
            stream_type: match kind {
                ContentKind::Vod => StreamType::Buffered,
                ContentKind::Live | ContentKind::Linear => StreamType::Live,
            },
            content_id: Some(title_id.to_string()),
            title,
            subtitle,
            images: metadata.map(|m| m.images.clone()).unwrap_or_default(),
            duration: positive_duration(request.media.duration),
            autoplay: request.autoplay,
            start_at_live_edge: None,
            start_absolute_time: None,
            start_time: request.current_time.unwrap_or_default(),
            custom_data: Some(merged_custom_data(&[
                request.media.custom_data.as_ref(),
                request.custom_data.as_ref(),
            ])),
        })
    }

    async fn on_message(
        &self,
        ctx: &AppContext,
        namespace: &str,
        data: &Value,
    ) -> MessageDisposition {
        if namespace != NS_PRIME {
            return MessageDisposition::Unhandled;
        }
        let Ok(message) = serde_json::from_value::<PrimeMessage>(data.clone()) else {
            return MessageDisposition::Unhandled;
        };

        match message {
            PrimeMessage::Register(message) => self.handle_register(ctx, message).await,
            PrimeMessage::AmIRegistered(message) => {
                let response = {
                    let mut state = self.state.lock().await;
                    match non_empty(message.device_id.clone()) {
                        None => PrimeResponse::AmIRegistered {
                            error: Some(XpErrorPayload::new(
                                "gcast.sender.invalid_request",
                                "InvalidRequest",
                                "Received an AmIRegistered message without deviceId",
                            )),
                        },
                        Some(device_id) => {
                            state.device_id = Some(device_id.clone());
                            if state.actor_access_token.is_some() {
                                PrimeResponse::AmIRegistered { error: None }
                            } else {
                                PrimeResponse::AmIRegistered {
                                    error: Some(XpErrorPayload::new(
                                        "NotRegistered",
                                        "NotRegistered",
                                        format!("deviceId {device_id} is not registered"),
                                    )),
                                }
                            }
                        }
                    }
                };
                ctx.send_custom(NS_PRIME, response).await;
            }
            PrimeMessage::ApplySettings(message) => self.handle_apply_settings(ctx, message).await,
            PrimeMessage::Preload(message) => self.handle_preload(ctx, message).await,
        }

        MessageDisposition::Handled
    }

    async fn resolve_license(
        &self,
        _ctx: &AppContext,
        request: LicenseRequest,
        route: LicenseRoute,
        _forward: &dyn LicenseForwarder,
    ) -> LicenseResponse {
        self.refresh_actor_token_if_stale(&self.base_api()).await;
        let (token, device_id, marketplace_id, locale, mut title, title_id) = {
            let state = self.state.lock().await;
            let Some(token) = state.actor_access_token.clone() else {
                return error_license(403, "not authenticated");
            };
            let Some(device_id) = state.device_id.clone() else {
                return error_license(500, "missing device id");
            };
            // Derive the title from the route's own license URL first: it is
            // scoped to the load that created this route, so a license request
            // from an older load never picks up a newer load's title. Fall
            // back to the session's last title only if the route lacks one.
            let title_id =
                title_id_from_url(&route.upstream_url).or_else(|| state.current_title_id.clone());
            let Some(title_id) = title_id else {
                return error_license(400, "missing title id");
            };
            let Some(title) = state.title_state.get(&title_id).cloned() else {
                return error_license(409, "missing playback envelope");
            };
            if title.playback_envelope.is_empty() {
                return error_license(409, "missing playback envelope");
            }
            (
                token,
                device_id,
                state.marketplace_id.clone(),
                state.locale.clone(),
                title,
                title_id,
            )
        };

        let api = self.base_api();
        // Keep the envelope fresh: license renewals on long live sessions
        // outlive the envelope minted at load time.
        if envelope_is_stale(&title) {
            if let Some(correlation_id) = title.correlation_id.clone() {
                match api
                    .refresh_playback_envelope(
                        &token,
                        &device_id,
                        &marketplace_id,
                        &title_id,
                        &correlation_id,
                    )
                    .await
                {
                    Ok(refreshed) => {
                        title.playback_envelope = refreshed.playback_envelope;
                        title.correlation_id = refreshed.correlation_id.or(title.correlation_id);
                        title.envelope_expires_at = refreshed.expires_at;
                        let mut state = self.state.lock().await;
                        if let Some(stored) = state.title_state.get_mut(&title_id) {
                            stored.playback_envelope = title.playback_envelope.clone();
                            stored.correlation_id = title.correlation_id.clone();
                            stored.envelope_expires_at = title.envelope_expires_at;
                        }
                    }
                    Err(error) => {
                        tracing::debug!(%error, %title_id, "prime envelope refresh failed")
                    }
                }
            }
        }

        for attempt in 0..2 {
            match api
                .get_widevine_license(WidevineLicenseParams {
                    token: &token,
                    device_id: &device_id,
                    marketplace_id: &marketplace_id,
                    title_id: &title_id,
                    playback_envelope: &title.playback_envelope,
                    session_handoff_token: title.session_handoff_token.as_deref(),
                    challenge: &request.body,
                    locale: &locale,
                    kind: title.content_kind,
                })
                .await
            {
                Ok(body) => return LicenseResponse::ok(body),
                Err(PrimeError::Service { code, message }) => {
                    // One refresh-and-retry when the service says the
                    // envelope we just used has expired.
                    if attempt == 0
                        && matches!(
                            code.as_str(),
                            "PlaybackEnvelope.Expired" | "PlaybackEnvelope.Invalid"
                        )
                    {
                        if let Some(correlation_id) = title.correlation_id.clone() {
                            match api
                                .refresh_playback_envelope(
                                    &token,
                                    &device_id,
                                    &marketplace_id,
                                    &title_id,
                                    &correlation_id,
                                )
                                .await
                            {
                                Ok(refreshed) => {
                                    title.playback_envelope = refreshed.playback_envelope;
                                    title.correlation_id =
                                        refreshed.correlation_id.or(title.correlation_id);
                                    title.envelope_expires_at = refreshed.expires_at;
                                    continue;
                                }
                                Err(error) => {
                                    tracing::warn!(%error, %title_id,
                                        "prime envelope refresh before license retry failed");
                                }
                            }
                        }
                    }
                    tracing::warn!(%code, %message, %title_id, "prime license request failed");
                    return error_license(502, "license request failed");
                }
                Err(error) => {
                    tracing::warn!(%error, %title_id, "prime license request failed");
                    return error_license(502, "license request failed");
                }
            }
        }
        error_license(502, "license request failed")
    }
}

impl PrimeSession {
    async fn handle_register(&self, ctx: &AppContext, message: RegisterMessage) {
        // The pre-authorized link flow needs both the sender's link code and
        // its actor id; an empty actor id means the sender is not signed in
        // and nothing is registered (the receiver allows trailer-only
        // playback in that state, which vibecast does not serve).
        let link_flow = {
            let mut state = self.state.lock().await;
            if let Some(marketplace_id) = non_empty(message.marketplace_id.clone()) {
                state.marketplace_id = marketplace_id;
            }
            if let Some(device_id) = non_empty(message.device_id.clone()) {
                state.device_id = Some(device_id);
            }
            let actor_id = non_empty(message.actor_id.clone());
            if actor_id.is_some() {
                state.actor_id = actor_id.clone();
            }

            match (
                non_empty(message.pre_authorized_link_code.clone()),
                actor_id,
            ) {
                (Some(link_code), Some(actor_id)) => {
                    let device_id = message
                        .device_id
                        .clone()
                        .or_else(|| state.device_id.clone())
                        .unwrap_or_else(|| ctx.receiver.device_id.clone());
                    Some((link_code, actor_id, device_id, state.marketplace_id.clone()))
                }
                _ => None,
            }
        };

        if let Some((link_code, actor_id, device_id, marketplace_id)) = link_flow {
            let api = self.base_api();
            let mut response = PrimeResponse::Register { error: None };
            match api
                .register_device(&link_code, &device_id, &marketplace_id)
                .await
            {
                Ok(registered) => match api
                    .exchange_actor_token(
                        &actor_id,
                        &registered.account_refresh_token,
                        &marketplace_id,
                    )
                    .await
                {
                    Ok(exchanged) => {
                        let mut state = self.state.lock().await;
                        state.account_refresh_token = Some(exchanged.account_refresh_token);
                        state.actor_access_token = Some(exchanged.actor_access_token);
                        state.actor_refresh_token = exchanged.actor_refresh_token;
                        state.actor_token_expires_at = exchanged
                            .actor_access_token_expires_in
                            .map(|secs| now_ms() + i64::try_from(secs).unwrap_or(3600) * 1000);
                    }
                    Err(error) => {
                        tracing::warn!(%error, "prime token exchange failed");
                        response = register_failure(&error);
                    }
                },
                Err(error) => {
                    tracing::warn!(%error, "prime register flow failed");
                    response = register_failure(&error);
                }
            }
            ctx.send_custom(NS_PRIME, response).await;
            return;
        }

        ctx.send_custom(NS_PRIME, PrimeResponse::Register { error: None })
            .await;
    }

    async fn handle_apply_settings(&self, ctx: &AppContext, message: ApplySettingsMessage) {
        let error = {
            let mut state = self.state.lock().await;
            match non_empty(message.device_id.clone()) {
                None => Some(XpErrorPayload::new(
                    "gcast.sender.invalid_request",
                    "InvalidRequest",
                    "Received an ApplySettings message without deviceId",
                )),
                // Only a registered session (or the device the session is
                // bound to) may apply settings, mirroring the receiver's
                // sender-context check.
                Some(device_id)
                    if state.actor_access_token.is_none()
                        && state.device_id.as_deref() != Some(&device_id) =>
                {
                    Some(XpErrorPayload::new(
                        "gcast.sender.not_registered",
                        "NotRegistered",
                        format!("ApplySettings failed, deviceId {device_id} is not registered"),
                    ))
                }
                Some(_) => {
                    if let Some(locale) = extract_locale(message.settings.as_ref()) {
                        state.locale = locale;
                    }
                    None
                }
            }
        };
        ctx.send_custom(NS_PRIME, PrimeResponse::ApplySettings { error })
            .await;
    }

    async fn handle_preload(&self, ctx: &AppContext, message: PreloadMessage) {
        let response = match (non_empty(message.content_id), message.playback_envelope) {
            (Some(content_id), Some(envelope)) if !envelope.envelope.is_empty() => {
                self.state.lock().await.title_state.insert(
                    content_id,
                    TitlePlaybackState {
                        playback_envelope: envelope.envelope,
                        correlation_id: envelope.correlation_id,
                        playback_resource_type: envelope.playback_resource_type,
                        ..TitlePlaybackState::default()
                    },
                );
                PrimeResponse::Preload { error: None }
            }
            _ => PrimeResponse::Preload {
                error: Some(XpErrorPayload::new(
                    "gcast.preload.invalid_request",
                    "InvalidRequest",
                    "Received a Preload message without contentId or playbackEnvelope",
                )),
            },
        };
        ctx.send_custom(NS_PRIME, response).await;
    }
}

/// The error payload for a failed `RegisterResponse`.
fn register_failure(error: &PrimeError) -> PrimeResponse {
    PrimeResponse::Register {
        error: Some(XpErrorPayload::new(
            "gcast.register.failure",
            "RegistrationFailure",
            error.to_string(),
        )),
    }
}

/// The sender's material classification, carried in `media.customData` by
/// current Prime senders (`Feature`, `Trailer`, `LiveStreaming`, `External`).
fn video_material_type(request: &LoadRequest) -> Option<String> {
    get_string(request.media.custom_data.as_ref(), "videoMaterialType")
        .or_else(|| get_string(request.custom_data.as_ref(), "videoMaterialType"))
}

/// Envelope + classification for a title, from a previous `Preload` or the
/// load request's own custom data.
fn preload_for_title(
    request: &LoadRequest,
    state: &PrimeState,
    title_id: &str,
) -> TitlePlaybackState {
    if let Some(existing) = state.title_state.get(title_id) {
        return existing.clone();
    }
    envelope_from_custom_data(request.custom_data.as_ref())
}

/// Extract `playbackEnvelope.{envelope, correlationId, playbackResourceType}`
/// from a load request's top-level custom data.
fn envelope_from_custom_data(custom_data: Option<&Value>) -> TitlePlaybackState {
    let Some(Value::Object(custom_data)) = custom_data else {
        return TitlePlaybackState::default();
    };
    let Some(Value::Object(envelope)) = custom_data.get("playbackEnvelope") else {
        return TitlePlaybackState::default();
    };
    let Some(Value::String(playback_envelope)) = envelope.get("envelope") else {
        return TitlePlaybackState::default();
    };
    if playback_envelope.is_empty() {
        return TitlePlaybackState::default();
    }
    TitlePlaybackState {
        playback_envelope: playback_envelope.clone(),
        correlation_id: envelope
            .get("correlationId")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        playback_resource_type: envelope
            .get("playbackResourceType")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        ..TitlePlaybackState::default()
    }
}

fn envelope_is_stale(title: &TitlePlaybackState) -> bool {
    title
        .envelope_expires_at
        .map(|expires_at| expires_at - now_ms() < ENVELOPE_REFRESH_MARGIN_MS)
        .unwrap_or(true)
}

fn device_id(custom_data: Option<&Value>, state: &PrimeState, ctx: &AppContext) -> String {
    get_string(custom_data, "deviceId")
        .or_else(|| state.device_id.clone())
        .unwrap_or_else(|| ctx.receiver.device_id.clone())
}

fn marketplace_id(custom_data: Option<&Value>, state: &PrimeState) -> String {
    get_string(custom_data, "marketplaceId").unwrap_or_else(|| state.marketplace_id.clone())
}

fn get_string(value: Option<&Value>, key: &str) -> Option<String> {
    value
        .and_then(Value::as_object)
        .and_then(|object| object.get(key))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn ordered_url_sets(resources: &PrimePlaybackResources) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut urls: Vec<(String, String)> = resources
        .url_sets
        .iter()
        .filter(|url_set| seen.insert(url_set.url.clone()))
        .map(|url_set| (url_set.url_set_id.clone(), url_set.url.clone()))
        .collect();

    if let Some(default_id) = &resources.default_url_set_id {
        if let Some(index) = urls.iter().position(|(id, _)| id == default_id) {
            let default = urls.remove(index);
            urls.insert(0, default);
        }
    }
    urls.into_iter().map(|(_, url)| url).collect()
}

fn metadata_title(metadata: &MediaMetadata) -> Option<String> {
    non_empty(metadata.title.clone())
}

fn metadata_subtitle(metadata: &MediaMetadata) -> Option<String> {
    non_empty(metadata.subtitle.clone())
}

fn positive_duration(duration: Option<f64>) -> Option<f64> {
    duration.filter(|duration| *duration > 0.0)
}

fn merged_custom_data(items: &[Option<&Value>]) -> Value {
    let mut merged = Map::new();
    for item in items {
        if let Some(Value::Object(object)) = item {
            for (key, value) in object {
                merged.insert(key.clone(), value.clone());
            }
        }
    }
    Value::Object(merged)
}

fn extract_locale(settings: Option<&Value>) -> Option<String> {
    settings
        .and_then(Value::as_object)
        .and_then(|object| object.get("locale"))
        .and_then(Value::as_str)
        .filter(|locale| !locale.is_empty())
        .map(|locale| locale.replace('-', "_"))
}

fn title_id_from_url(url: &str) -> Option<String> {
    Url::parse(url)
        .ok()?
        .query_pairs()
        .find_map(|(key, value)| {
            (key == "titleId" && !value.is_empty()).then(|| value.into_owned())
        })
}

fn non_empty(value: Option<String>) -> Option<String> {
    let trimmed = value?.trim().to_string();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn map_prime_error(error: PrimeError, detail: &str) -> MediaResolveError {
    match error {
        PrimeError::NoPlaybackUrls => MediaResolveError::content_unavailable("NO_STREAM_URL"),
        PrimeError::Http(error) => {
            let mut mapped = MediaResolveError::from(error);
            mapped.detail_code = Some(detail.to_string());
            mapped
        }
        PrimeError::HttpStatus { status, message } => {
            MediaResolveError::from_http_status(status, Some(detail.to_string()))
                .with_message(message)
        }
        PrimeError::Service { code, message } => {
            MediaResolveError::new(MediaResolveCode::UpstreamFailure, detail)
                .with_message(format!("{code}: {message}"))
        }
        other => MediaResolveError::new(MediaResolveCode::UpstreamFailure, detail)
            .with_message(other.to_string()),
    }
}

fn error_license(status: u16, message: &str) -> LicenseResponse {
    LicenseResponse {
        body: message.as_bytes().to_vec(),
        content_type: "application/octet-stream".to_string(),
        status,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex as StdMutex};

    use base64::engine::general_purpose::STANDARD as BASE64;
    use base64::Engine;
    use serde_json::json;
    use vibecast_sdk::{MediaInfo, ReceiverContext, SenderChannel, SettingDescriptor};
    use wiremock::matchers::{body_partial_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::api::{
        auth_base_url_for, gasc_enabled, API_DEVICE_TYPE_ID, MARKETPLACE_ROE_EU, MARKETPLACE_US,
    };

    #[derive(Default, Clone)]
    struct RecordingSender {
        messages: Arc<StdMutex<Vec<(String, Value)>>>,
    }

    #[async_trait]
    impl SenderChannel for RecordingSender {
        async fn send_custom(&self, namespace: &str, data: Value) {
            self.messages
                .lock()
                .unwrap()
                .push((namespace.to_string(), data));
        }

        async fn broadcast_custom(&self, namespace: &str, data: Value) {
            self.messages
                .lock()
                .unwrap()
                .push((namespace.to_string(), data));
        }
    }

    fn context(sender: Arc<dyn SenderChannel>, http: reqwest::Client) -> AppContext {
        AppContext::new(
            "sess-1",
            "pid-1",
            "17608BC8",
            http,
            ReceiverContext::new(
                "Living Room",
                "Chromecast",
                "receiver-device-id",
                PathBuf::from("/tmp/vibecast-tests/apps/primevideo"),
            ),
            sender,
        )
    }

    /// A 1080p SDR player with hardware Widevine L1.
    fn test_caps() -> PlayerCapabilities {
        use vibecast_sdk::{DrmCapability, DrmSecurityLevel, Platform, Resolution};
        PlayerCapabilities {
            playback_rate_range: None,
            track_control: false,
            platform: Platform::Android,
            drm: vec![DrmCapability::new(
                DrmSystem::Widevine,
                Some(DrmSecurityLevel::L1),
            )],
            video_codecs: vec!["hevc".to_string(), "h264".to_string()],
            audio_codecs: vec!["aac".to_string(), "eac3".to_string()],
            max_resolution: Resolution::new(1920, 1080),
            hdr_formats: Vec::new(),
            frame_rates: vec![24, 30, 60],
            subtitle_formats: vec!["ttml".to_string()],
            hdcp_level: Some("2.2".to_string()),
            ..Default::default()
        }
    }

    fn media(
        content_id: &str,
        stream_type: StreamType,
        metadata: Option<MediaMetadata>,
    ) -> MediaInfo {
        MediaInfo {
            content_id: content_id.to_string(),
            content_type: "video/mp4".to_string(),
            stream_type,
            metadata,
            duration: None,
            custom_data: None,
            entity: None,
            tracks: Vec::new(),
            ads: Default::default(),
            text_track_style: None,
            content_url: None,
            media_category: None,
            start_absolute_time: None,
            is_live_media: None,
        }
    }

    /// A registered session whose auth and playback endpoints point at the
    /// mock server.
    fn session(server: &MockServer) -> PrimeSession {
        let config = PrimeApiConfig {
            auth_base_url: Some(server.uri()),
            playback_base_url: server.uri(),
            ..api_config(&test_caps())
        };
        PrimeSession {
            http: reqwest::Client::new(),
            base_config: config,
            state: Mutex::new(PrimeState {
                marketplace_id: MARKETPLACE_ROE_EU.to_string(),
                locale: "en_US".to_string(),
                device_id: Some("receiver-device-id".to_string()),
                actor_access_token: Some("actor-token".to_string()),
                ..PrimeState::default()
            }),
        }
    }

    fn vod_url_sets() -> Value {
        json!({
            "sessionization": {"sessionHandoffToken": "handoff-1"},
            "vodPlaybackUrls": {"result": {"playbackUrls": {
                "defaultUrlSetId": "dash-main",
                "urlSets": [
                    {"urlSetId": "dash-main", "url": "https://cdn.example.com/main.mpd"},
                    {"urlSetId": "dash-alt", "url": "https://cdn.example.com/alt.mpd"}
                ]
            }}}
        })
    }

    fn live_url_sets(section: &str) -> Value {
        json!({
            "sessionization": {"sessionHandoffToken": "live-handoff-1"},
            section: {"result": {
                "defaultUrlSetId": "live-main",
                "urlSets": [
                    {"urlSetId": "live-alt", "urls": {"manifest": {"url": "https://cdn.example.com/live-alt.mpd"}}},
                    {"urlSetId": "live-main", "urls": {"manifest": {"url": "https://cdn.example.com/live-main.mpd"}}}
                ]
            }}
        })
    }

    /// A TAGS envelope-refresh response for one title.
    fn tags_response(title_id: &str, envelope: &str, correlation_id: &str) -> Value {
        json!({
            "response": {title_id: {"playbackExperience": {
                "playbackEnvelope": envelope,
                "correlationId": correlation_id,
                "expiryTime": 1_000_000_000.0,
            }}}
        })
    }

    fn global_error(code: &str) -> Value {
        json!({"globalError": {"code": code, "message": "service says no"}})
    }

    async fn title_state(session: &PrimeSession, title_id: &str) -> TitlePlaybackState {
        session
            .state
            .lock()
            .await
            .title_state
            .get(title_id)
            .cloned()
            .unwrap_or_default()
    }

    // -- capability + classification units ---------------------------------

    #[test]
    fn api_config_auto_follows_player_capabilities() {
        let config = api_config(&test_caps());
        assert_eq!(config.display_width, 1920);
        assert_eq!(config.display_height, 1080);
        assert_eq!(config.hdcp_level, "2.2");
        assert_eq!(config.max_video_resolution, "1080p");
        assert_eq!(config.supported_codecs, vec!["H265", "H264"]);
        assert_eq!(config.dynamic_range_formats, vec!["None"]); // SDR
        assert_eq!(config.supported_frame_rates, vec!["Standard", "High"]); // 60fps
        assert_eq!(config.auth_base_url, None);
    }

    #[test]
    fn highest_quality_requests_the_full_ladder_but_stays_truthful() {
        let config = with_highest_ladder(api_config(&test_caps()));
        assert_eq!(config.display_width, 3840);
        assert_eq!(config.display_height, 2160);
        assert_eq!(config.max_video_resolution, "2160p");
        assert_eq!(
            config.supported_codecs,
            vec!["H265".to_string(), "H264".to_string()]
        );
        assert_eq!(
            config.dynamic_range_formats,
            vec!["HDR10".to_string(), "DolbyVision".to_string()]
        );
        assert_eq!(
            config.supported_frame_rates,
            vec!["Standard".to_string(), "High".to_string()]
        );
        // HDCP stays player-reported: lying about the link breaks output.
        assert_eq!(config.hdcp_level, "2.2");
    }

    #[test]
    fn stream_quality_parses_setting_values() {
        assert_eq!(StreamQuality::parse("highest"), StreamQuality::Highest);
        assert_eq!(StreamQuality::parse("auto"), StreamQuality::Auto);
        assert_eq!(StreamQuality::parse("nonsense"), StreamQuality::Auto);
    }

    #[test]
    fn capability_mappings_cover_prime_vocabulary() {
        assert_eq!(amazon_max_resolution(480), "576p");
        assert_eq!(amazon_max_resolution(720), "576p");
        assert_eq!(amazon_max_resolution(1080), "1080p");
        assert_eq!(amazon_max_resolution(2160), "2160p");

        assert_eq!(
            amazon_codecs(&["hevc".to_string(), "h264".to_string(), "av1".to_string()]),
            vec!["H265", "H264", "AV1"]
        );
        assert_eq!(amazon_codecs(&["vp9".to_string()]), vec!["H264"]);

        assert_eq!(
            amazon_dynamic_range(&["hdr10".to_string(), "dolbyvision".to_string()]),
            vec!["HDR10", "DolbyVision"]
        );
        // HLG and HDR10+ have no V2 wire label; unmapped players report SDR.
        assert_eq!(amazon_dynamic_range(&["hlg".to_string()]), vec!["None"]);
        assert_eq!(amazon_dynamic_range(&[]), vec!["None"]);

        assert_eq!(amazon_frame_rates(&[24, 30]), vec!["Standard"]);
        assert_eq!(amazon_frame_rates(&[24, 50]), vec!["Standard", "High"]);
    }

    #[test]
    fn content_kind_mirrors_receiver_selection() {
        use vibecast_sdk::StreamType as ST;
        // A LINEAR envelope forces the linear pipeline.
        assert_eq!(
            ContentKind::classify(Some("Feature"), Some("LINEAR"), ST::Buffered),
            ContentKind::Linear
        );
        // Only LINEAR is honored from the envelope; a VOD resource type
        // falls through to the sender's material type, as the receiver does.
        assert_eq!(
            ContentKind::classify(Some("LiveStreaming"), Some("VOD"), ST::Live),
            ContentKind::Live
        );
        // Then the sender's material type.
        assert_eq!(
            ContentKind::classify(Some("LiveStreaming"), None, ST::Buffered),
            ContentKind::Live
        );
        assert_eq!(
            ContentKind::classify(Some("Feature"), None, ST::Buffered),
            ContentKind::Vod
        );
        // Older senders only set the Cast stream type.
        assert_eq!(
            ContentKind::classify(None, None, ST::Live),
            ContentKind::Live
        );
        assert_eq!(
            ContentKind::classify(None, None, ST::Buffered),
            ContentKind::Vod
        );
    }

    #[test]
    fn wrong_api_codes_select_the_retry_pipeline() {
        assert_eq!(
            ContentKind::from_wrong_api_code("PlaybackEnvelope.WrongApi.UseVod"),
            Some(ContentKind::Vod)
        );
        assert_eq!(
            ContentKind::from_wrong_api_code("PlaybackEnvelope.WrongApi.UseLive"),
            Some(ContentKind::Live)
        );
        assert_eq!(
            ContentKind::from_wrong_api_code("PlaybackEnvelope.WrongApi.UseLiveLinear"),
            Some(ContentKind::Linear)
        );
        assert_eq!(
            ContentKind::from_wrong_api_code("PlaybackEnvelope.Expired"),
            None
        );
    }

    #[test]
    fn marketplaces_map_to_auth_hosts_and_gasc_flavors() {
        assert_eq!(auth_base_url_for("ATVPDKIKX0DER"), "https://api.amazon.com");
        assert_eq!(auth_base_url_for(MARKETPLACE_US), "https://api.amazon.com");
        assert_eq!(
            auth_base_url_for("A1F83G8C2ARO7P"),
            "https://api.amazon.co.uk"
        );
        assert_eq!(auth_base_url_for("A1PA6795UKMFR9"), "https://api.amazon.de");
        assert_eq!(
            auth_base_url_for("A1VC38T7YXB528"),
            "https://api.amazon.co.jp"
        );
        // Unknown marketplaces default to the UK/ROW endpoint.
        assert_eq!(
            auth_base_url_for("A9TF976KXB8M2M8"),
            "https://api.amazon.co.uk"
        );

        // Classic marketplaces use the non-GACS API flavor.
        assert!(!gasc_enabled(MARKETPLACE_US));
        assert!(!gasc_enabled("A1F83G8C2ARO7P"));
        assert!(gasc_enabled(MARKETPLACE_ROE_EU));
        assert!(gasc_enabled("ART4WZ8MWBX2Y"));
    }

    // -- provider manifest --------------------------------------------------

    #[test]
    fn provider_manifest_declares_stream_quality_setting() {
        let manifest = PrimeVideo::new().manifest();
        assert_eq!(manifest.app_key, "primevideo");
        assert_eq!(manifest.app_ids, APP_IDS);
        assert_eq!(manifest.display_name, "Prime Video");
        assert_eq!(manifest.icon_url, Some(ICON_URL));
        assert_eq!(manifest.namespaces, &[NS_PRIME]);

        let settings = manifest.settings.settings();
        assert_eq!(settings.len(), 1);
        assert_eq!(settings[0].key(), STREAM_QUALITY_KEY.as_str());
        let SettingDescriptor::Choice { choices, .. } = &settings[0] else {
            panic!("stream quality must be a choice setting");
        };
        assert_eq!(choices.len(), 2);
    }

    // -- namespace messages -------------------------------------------------

    #[tokio::test]
    async fn am_i_registered_returns_not_registered_without_token() {
        let sender = RecordingSender::default();
        let ctx = context(Arc::new(sender.clone()), reqwest::Client::new());
        let session = PrimeSession {
            http: reqwest::Client::new(),
            base_config: PrimeApiConfig::default(),
            state: Mutex::new(PrimeState {
                marketplace_id: MARKETPLACE_ROE_EU.to_string(),
                locale: "en_US".to_string(),
                device_id: Some("receiver-device-id".to_string()),
                ..PrimeState::default()
            }),
        };

        let disposition = session
            .on_message(
                &ctx,
                NS_PRIME,
                &json!({"type": "AmIRegistered", "deviceId": "cast-device-1"}),
            )
            .await;

        assert_eq!(disposition, MessageDisposition::Handled);
        let messages = sender.messages.lock().unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].0, NS_PRIME);
        assert_eq!(messages[0].1["type"], "AmIRegisteredResponse");
        assert_eq!(messages[0].1["error"]["code"], "NotRegistered");
        assert_eq!(messages[0].1["error"]["internalName"], "NotRegistered");
        assert_eq!(
            messages[0].1["error"]["message"],
            "deviceId cast-device-1 is not registered"
        );
        assert_eq!(messages[0].1["error"]["isFatal"], false);
    }

    #[tokio::test]
    async fn am_i_registered_requires_a_device_id() {
        let sender = RecordingSender::default();
        let ctx = context(Arc::new(sender.clone()), reqwest::Client::new());
        let session = PrimeSession {
            http: reqwest::Client::new(),
            base_config: PrimeApiConfig::default(),
            state: Mutex::new(PrimeState {
                marketplace_id: MARKETPLACE_ROE_EU.to_string(),
                ..PrimeState::default()
            }),
        };

        let _ = session
            .on_message(&ctx, NS_PRIME, &json!({"type": "AmIRegistered"}))
            .await;

        let messages = sender.messages.lock().unwrap();
        assert_eq!(
            messages[0].1["error"]["code"],
            "gcast.sender.invalid_request"
        );
    }

    #[tokio::test]
    async fn am_i_registered_returns_success_with_token() {
        let sender = RecordingSender::default();
        let ctx = context(Arc::new(sender.clone()), reqwest::Client::new());
        let session = PrimeSession {
            http: reqwest::Client::new(),
            base_config: PrimeApiConfig::default(),
            state: Mutex::new(PrimeState {
                marketplace_id: MARKETPLACE_ROE_EU.to_string(),
                locale: "en_US".to_string(),
                actor_access_token: Some("actor-token".to_string()),
                ..PrimeState::default()
            }),
        };

        let _ = session
            .on_message(
                &ctx,
                NS_PRIME,
                &json!({"type": "AmIRegistered", "deviceId": "cast-device-1"}),
            )
            .await;

        let messages = sender.messages.lock().unwrap();
        assert_eq!(messages[0].1, json!({"type": "AmIRegisteredResponse"}));
    }

    #[tokio::test]
    async fn apply_settings_updates_locale_for_a_known_device() {
        let sender = RecordingSender::default();
        let ctx = context(Arc::new(sender.clone()), reqwest::Client::new());
        let session = PrimeSession {
            http: reqwest::Client::new(),
            base_config: PrimeApiConfig::default(),
            state: Mutex::new(PrimeState {
                marketplace_id: MARKETPLACE_ROE_EU.to_string(),
                locale: "en_US".to_string(),
                device_id: Some("cast-device-1".to_string()),
                actor_access_token: Some("actor-token".to_string()),
                ..PrimeState::default()
            }),
        };

        let _ = session
            .on_message(
                &ctx,
                NS_PRIME,
                &json!({
                    "type": "ApplySettings",
                    "deviceId": "cast-device-1",
                    "settings": {"locale": "sv-SE"},
                }),
            )
            .await;

        assert_eq!(session.state.lock().await.locale, "sv_SE");
        let messages = sender.messages.lock().unwrap();
        assert_eq!(messages[0].1, json!({"type": "ApplySettingsResponse"}));
    }

    #[tokio::test]
    async fn apply_settings_rejects_an_unknown_device_when_unregistered() {
        let sender = RecordingSender::default();
        let ctx = context(Arc::new(sender.clone()), reqwest::Client::new());
        let session = PrimeSession {
            http: reqwest::Client::new(),
            base_config: PrimeApiConfig::default(),
            state: Mutex::new(PrimeState {
                marketplace_id: MARKETPLACE_ROE_EU.to_string(),
                locale: "en_US".to_string(),
                device_id: Some("cast-device-1".to_string()),
                ..PrimeState::default()
            }),
        };

        let _ = session
            .on_message(
                &ctx,
                NS_PRIME,
                &json!({
                    "type": "ApplySettings",
                    "deviceId": "someone-else",
                    "settings": {"locale": "sv-SE"},
                }),
            )
            .await;

        // The locale is untouched and the sender sees the failure.
        assert_eq!(session.state.lock().await.locale, "en_US");
        let messages = sender.messages.lock().unwrap();
        assert_eq!(
            messages[0].1["error"]["code"],
            "gcast.sender.not_registered"
        );
    }

    #[tokio::test]
    async fn preload_without_an_envelope_is_rejected_with_an_error() {
        let sender = RecordingSender::default();
        let ctx = context(Arc::new(sender.clone()), reqwest::Client::new());
        let session = PrimeSession {
            http: reqwest::Client::new(),
            base_config: PrimeApiConfig::default(),
            state: Mutex::new(PrimeState::default()),
        };

        let _ = session
            .on_message(
                &ctx,
                NS_PRIME,
                &json!({"type": "Preload", "deviceId": "cast-device-1"}),
            )
            .await;

        let messages = sender.messages.lock().unwrap();
        assert_eq!(messages[0].1["type"], "PreloadResponse");
        assert_eq!(
            messages[0].1["error"]["code"],
            "gcast.preload.invalid_request"
        );
    }

    #[tokio::test]
    async fn register_flow_stores_tokens_and_reports_failures() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/auth/register"))
            .and(body_partial_json(json!({
                "registration_data": {"app_name": "ATVWeb", "device_type": API_DEVICE_TYPE_ID},
                "auth_data": {"code": "link-1"},
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "response": {"success": {"tokens": {"bearer": {
                    "refresh_token": "account-refresh-1",
                }}}}
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/auth/token"))
            .and(body_partial_json(json!({
                "actor_id": "actor-1",
                "requested_token_type": "actor_access_token",
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "device_tokens": [{
                    "actor_access_token": {"token": "actor-access-1", "expires_in": 3600},
                    "actor_refresh_token": {"token": "actor-refresh-1"},
                }]
            })))
            .mount(&server)
            .await;

        let sender = RecordingSender::default();
        let ctx = context(Arc::new(sender.clone()), reqwest::Client::new());
        let session = session(&server);
        let _ = session
            .on_message(
                &ctx,
                NS_PRIME,
                &json!({
                    "type": "Register",
                    "deviceId": "cast-device-1",
                    "actorId": "actor-1",
                    "marketplaceId": MARKETPLACE_ROE_EU,
                    "preAuthorizedLinkCode": "link-1",
                }),
            )
            .await;

        let state = session.state.lock().await;
        assert_eq!(
            state.account_refresh_token.as_deref(),
            Some("account-refresh-1")
        );
        assert_eq!(state.actor_access_token.as_deref(), Some("actor-access-1"));
        assert_eq!(
            state.actor_refresh_token.as_deref(),
            Some("actor-refresh-1")
        );
        assert!(state.actor_token_expires_at.unwrap() > now_ms());
        drop(state);
        let messages = sender.messages.lock().unwrap();
        assert_eq!(messages[0].1, json!({"type": "RegisterResponse"}));
    }

    // -- resolve_media ------------------------------------------------------

    #[tokio::test]
    async fn resolve_media_uses_preload_stream_data() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/playback/tags/getRefreshedPlaybackEnvelope"))
            .respond_with(ResponseTemplate::new(500).set_body_string("skip refresh"))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/playback/prs/GetVodPlaybackResources"))
            .and(body_partial_json(json!({
                "globalParameters": {
                    "deviceCapabilityFamily": "WebPlayer",
                    "playbackEnvelope": "envelope-v1",
                },
                "playbackDataRequest": {},
                "vodPlaybackUrlsRequest": {
                    "device": {
                        "hdcpLevel": "2.2",
                        "maxVideoResolution": "1080p",
                        "streamingTechnologies": {"DASH": {
                            "drmType": "Widevine",
                            "stitchType": "MultiPeriod",
                        }},
                    },
                    "ads": {
                        "mainContentResumeOffsetHintMillis": 0,
                        "playerContractVersion": 1,
                    },
                    "playbackSettingsRequest": {
                        "operatingSystemName": "Android",
                        "titleId": "amzn1.dv.gti.example",
                    },
                },
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(vod_url_sets()))
            .mount(&server)
            .await;

        let session = session(&server);
        let ctx = context(Arc::new(RecordingSender::default()), reqwest::Client::new());
        session
            .handle_preload_test("amzn1.dv.gti.example", "envelope-v1", Some("corr-1"), None)
            .await;

        let request = LoadRequest {
            active_track_ids: None,
            playback_rate: None,
            request_id: 1,
            media: MediaInfo {
                duration: Some(120.0),
                metadata: Some(MediaMetadata {
                    title: Some("Episode 1".to_string()),
                    subtitle: Some("Pilot".to_string()),
                    ..MediaMetadata::default()
                }),
                ..media("amzn1.dv.gti.example", StreamType::Buffered, None)
            },
            autoplay: true,
            current_time: Some(0.0),
            custom_data: Some(json!({"deviceId": "cast-device-1"})),
        };

        let resolved = session.resolve_media(&ctx, &request).await.unwrap();
        assert_eq!(resolved.stream_type, StreamType::Buffered);
        assert_eq!(resolved.streams.len(), 2);
        let stream_url = resolved.streams[0].source.as_url().unwrap();
        assert!(stream_url.starts_with("https://cdn.example.com/main.mpd"));
        assert!(stream_url.contains("amznDtid="));
        assert!(stream_url.contains("amznPN=xp"));
        assert!(stream_url.contains("amznPV=ATVGCastReceiver-1.0.7440.0"));
        let segment_query = resolved.streams[0].segment_query.as_deref().unwrap();
        assert!(segment_query.contains("amznDtid="));
        assert!(segment_query.contains("amznPN=xp"));
        let drm = resolved.streams[0].drm.as_ref().unwrap();
        assert_eq!(drm.system, DrmSystem::Widevine);
        assert!(drm
            .license_url
            .contains("/playback/drm-vod/GetWidevineLicense"));
        assert!(drm.license_url.contains("titleId=amzn1.dv.gti.example"));
        assert_eq!(resolved.title.as_deref(), Some("Episode 1"));
        assert_eq!(resolved.subtitle.as_deref(), Some("Pilot"));
        assert_eq!(resolved.duration, Some(120.0));
    }

    #[tokio::test]
    async fn live_titles_use_the_live_pipeline_with_no_dai() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/playback/tags/getRefreshedPlaybackEnvelope"))
            .respond_with(ResponseTemplate::new(500).set_body_string("skip refresh"))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/playback/prs/GetLivePlaybackResources"))
            .and(body_partial_json(json!({
                "globalParameters": {
                    "sessionTrackingMode": "WITH_SESSION_HANDOFF",
                    "playbackEnvelope": "live-envelope-v1",
                },
                "livePlaybackUrlsRequest": {
                    "device": {
                        "hdcpLevel": "2.2",
                        "liveManifestTypes": ["Live"],
                        "maxVideoResolution": "2160p",
                        "playableLiveManifestTypes": {"Live": {
                            "daiSettings": {"supportsDai": "notSupported"},
                        }},
                    },
                    "ads": {"playerContractVersion": 1},
                },
            })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(live_url_sets("livePlaybackUrls")),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/cdp/lumina/playerChromeResources/v1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "resources": {"catalogMetadataV2": {"catalog": {
                    "eventTitle": "Newcastle v Manchester United",
                    "seriesTitle": "Premier League",
                }}}
            })))
            .mount(&server)
            .await;

        let session = session(&server);
        let ctx = context(Arc::new(RecordingSender::default()), reqwest::Client::new());
        let title_id = "amzn1.dv.gti.live-example";
        let request = LoadRequest {
            active_track_ids: None,
            playback_rate: None,
            request_id: 1,
            media: media(
                title_id,
                StreamType::Live,
                Some(MediaMetadata {
                    title: Some(String::new()),
                    subtitle: Some(String::new()),
                    ..MediaMetadata::default()
                }),
            ),
            autoplay: true,
            current_time: Some(64092211200.0),
            custom_data: Some(json!({
                "deviceId": "cast-device-live",
                "playbackEnvelope": {"envelope": "live-envelope-v1", "correlationId": "live-corr-1"},
            })),
        };

        let resolved = session.resolve_media(&ctx, &request).await.unwrap();
        assert_eq!(resolved.stream_type, StreamType::Live);
        assert_eq!(resolved.start_time, 64092211200.0);
        assert!(resolved.streams[0]
            .source
            .as_url()
            .unwrap()
            .starts_with("https://cdn.example.com/live-main.mpd"));
        assert!(resolved.streams[0]
            .drm
            .as_ref()
            .unwrap()
            .license_url
            .contains("/playback/drm/GetWidevineLicense"));
        assert_eq!(
            resolved.title.as_deref(),
            Some("Newcastle v Manchester United")
        );
        assert_eq!(resolved.subtitle.as_deref(), Some("Premier League"));

        // The live session id is stable across loads of the same title.
        let first_session_id = title_state(&session, title_id).await.user_watch_session_id;
        assert!(!first_session_id.is_empty());
        let _ = session.resolve_media(&ctx, &request).await.unwrap();
        assert_eq!(
            title_state(&session, title_id).await.user_watch_session_id,
            first_session_id
        );
    }

    #[tokio::test]
    async fn linear_envelopes_use_the_live_linear_pipeline() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/playback/tags/getRefreshedPlaybackEnvelope"))
            .respond_with(ResponseTemplate::new(500).set_body_string("skip refresh"))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/playback/prs/GetLiveLinearPlaybackResources"))
            .and(body_partial_json(json!({
                "globalParameters": {
                    "sessionTrackingMode": "WITH_SESSION_HANDOFF",
                    "playbackEnvelope": "linear-envelope-v1",
                },
                "liveLinearPlaybackUrlsRequest": {
                    "device": {
                        "maxVideoResolution": "2160p",
                        "playableLiveManifestTypes": {"Live": {
                            "daiSettings": {"supportsDai": "notSupported"},
                        }},
                    },
                },
            })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(live_url_sets("liveLinearPlaybackUrls")),
            )
            .mount(&server)
            .await;

        let session = session(&server);
        let ctx = context(Arc::new(RecordingSender::default()), reqwest::Client::new());
        let request = LoadRequest {
            active_track_ids: None,
            playback_rate: None,
            request_id: 1,
            media: media("amzn1.dv.gti.linear-example", StreamType::Buffered, None),
            autoplay: true,
            current_time: Some(0.0),
            custom_data: Some(json!({
                "deviceId": "cast-device-live",
                "playbackEnvelope": {
                    "envelope": "linear-envelope-v1",
                    "playbackResourceType": "LINEAR",
                },
            })),
        };

        let resolved = session.resolve_media(&ctx, &request).await.unwrap();
        // A linear channel is a live stream to the player.
        assert_eq!(resolved.stream_type, StreamType::Live);
        assert!(resolved.streams[0]
            .source
            .as_url()
            .unwrap()
            .starts_with("https://cdn.example.com/live-main.mpd"));
        assert!(resolved.streams[0]
            .drm
            .as_ref()
            .unwrap()
            .license_url
            .contains("/playback/drm-linear/GetWidevineLicense"));
    }

    #[tokio::test]
    async fn wrong_api_errors_retry_on_the_demanded_pipeline() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/playback/tags/getRefreshedPlaybackEnvelope"))
            .respond_with(ResponseTemplate::new(500).set_body_string("skip refresh"))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/playback/prs/GetLivePlaybackResources"))
            .and(body_partial_json(json!({
                "globalParameters": {"playbackEnvelope": "sports-envelope-v1"},
            })))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(global_error("PlaybackEnvelope.WrongApi.UseLiveLinear")),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/playback/prs/GetLiveLinearPlaybackResources"))
            .and(body_partial_json(json!({
                "globalParameters": {
                    "playbackEnvelope": "sports-envelope-v1",
                    "sessionTrackingMode": "WITH_SESSION_HANDOFF",
                },
            })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(live_url_sets("liveLinearPlaybackUrls")),
            )
            .mount(&server)
            .await;

        let session = session(&server);
        let ctx = context(Arc::new(RecordingSender::default()), reqwest::Client::new());
        let request = LoadRequest {
            active_track_ids: None,
            playback_rate: None,
            request_id: 1,
            media: media("amzn1.dv.gti.sports", StreamType::Live, None),
            autoplay: true,
            current_time: Some(0.0),
            custom_data: Some(json!({
                "deviceId": "cast-device-live",
                "playbackEnvelope": {"envelope": "sports-envelope-v1"},
            })),
        };

        let resolved = session.resolve_media(&ctx, &request).await.unwrap();
        assert_eq!(resolved.stream_type, StreamType::Live);
        // The retry flipped the title onto the linear pipeline, which also
        // drives the license endpoint.
        assert!(resolved.streams[0]
            .drm
            .as_ref()
            .unwrap()
            .license_url
            .contains("/playback/drm-linear/GetWidevineLicense"));
        assert_eq!(
            title_state(&session, "amzn1.dv.gti.sports")
                .await
                .content_kind,
            ContentKind::Linear
        );
    }

    #[tokio::test]
    async fn expired_envelopes_are_refreshed_and_the_request_retried() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/playback/tags/getRefreshedPlaybackEnvelope"))
            .and(body_partial_json(json!({
                "identifiers": {"amzn1.dv.gti.example": "corr-1"},
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(tags_response(
                "amzn1.dv.gti.example",
                "envelope-v2",
                "corr-2",
            )))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/playback/tags/getRefreshedPlaybackEnvelope"))
            .and(body_partial_json(json!({
                "identifiers": {"amzn1.dv.gti.example": "corr-2"},
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(tags_response(
                "amzn1.dv.gti.example",
                "envelope-v3",
                "corr-2",
            )))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/playback/prs/GetVodPlaybackResources"))
            .and(body_partial_json(json!({
                "globalParameters": {"playbackEnvelope": "envelope-v2"},
            })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(global_error("PlaybackEnvelope.Expired")),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/playback/prs/GetVodPlaybackResources"))
            .and(body_partial_json(json!({
                "globalParameters": {"playbackEnvelope": "envelope-v3"},
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(vod_url_sets()))
            .mount(&server)
            .await;

        let session = session(&server);
        let ctx = context(Arc::new(RecordingSender::default()), reqwest::Client::new());
        session
            .handle_preload_test("amzn1.dv.gti.example", "envelope-v1", Some("corr-1"), None)
            .await;
        let request = LoadRequest {
            active_track_ids: None,
            playback_rate: None,
            request_id: 1,
            media: media("amzn1.dv.gti.example", StreamType::Buffered, None),
            autoplay: true,
            current_time: Some(0.0),
            custom_data: None,
        };

        let resolved = session.resolve_media(&ctx, &request).await.unwrap();
        assert_eq!(resolved.streams.len(), 2);
        // The refreshed envelope (and its rotated correlation id) stuck.
        let title = title_state(&session, "amzn1.dv.gti.example").await;
        assert_eq!(title.playback_envelope, "envelope-v3");
        assert_eq!(title.correlation_id.as_deref(), Some("corr-2"));
    }

    #[tokio::test]
    async fn stale_actor_tokens_are_refreshed_before_resolving() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/auth/token"))
            .and(body_partial_json(json!({
                "requested_token_type": "actor_access_token",
                "source_token": "actor-refresh-1",
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "device_tokens": [{
                    "actor_access_token": {"token": "fresh-token", "expires_in": 3600},
                }]
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/playback/prs/GetVodPlaybackResources"))
            .and(header("authorization", "Bearer fresh-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(vod_url_sets()))
            .mount(&server)
            .await;

        let prime_session = session(&server);
        {
            let mut state = prime_session.state.lock().await;
            state.actor_access_token = Some("stale-token".to_string());
            state.account_refresh_token = Some("account-refresh-1".to_string());
            state.actor_refresh_token = Some("actor-refresh-1".to_string());
            state.actor_token_expires_at = Some(now_ms() - 1000);
        }

        let ctx = context(Arc::new(RecordingSender::default()), reqwest::Client::new());
        let request = LoadRequest {
            active_track_ids: None,
            playback_rate: None,
            request_id: 1,
            media: media("amzn1.dv.gti.example", StreamType::Buffered, None),
            autoplay: true,
            current_time: Some(0.0),
            custom_data: Some(json!({
                "playbackEnvelope": {"envelope": "envelope-v1"},
            })),
        };

        prime_session.resolve_media(&ctx, &request).await.unwrap();
        assert_eq!(
            prime_session
                .state
                .lock()
                .await
                .actor_access_token
                .as_deref(),
            Some("fresh-token")
        );
    }

    // -- resolve_license ----------------------------------------------------

    async fn licensed_session(server: &MockServer, kind: ContentKind) -> (PrimeSession, String) {
        let title_id = match kind {
            ContentKind::Vod => "amzn1.dv.gti.example".to_string(),
            ContentKind::Live => "amzn1.dv.gti.live-example".to_string(),
            ContentKind::Linear => "amzn1.dv.gti.linear-example".to_string(),
        };
        let prime_session = session(server);
        {
            let mut state = prime_session.state.lock().await;
            state.device_id = Some("cast-device-1".to_string());
            state.current_title_id = Some(title_id.clone());
            state.title_state.insert(
                title_id.clone(),
                TitlePlaybackState {
                    playback_envelope: format!("envelope-{kind:?}"),
                    session_handoff_token: Some("handoff-1".to_string()),
                    content_kind: kind,
                    correlation_id: None,
                    envelope_expires_at: Some(now_ms() + 3_600_000),
                    playback_resource_type: None,
                    user_watch_session_id: String::new(),
                },
            );
        }
        (prime_session, title_id)
    }

    async fn resolve_license_for(session: &PrimeSession, title_id: &str) -> LicenseResponse {
        session
            .resolve_license(
                &context(Arc::new(RecordingSender::default()), reqwest::Client::new()),
                LicenseRequest {
                    session_id: "sess-1".to_string(),
                    body: b"abc".to_vec(),
                    content_type: "application/octet-stream".to_string(),
                    route_id: Some("r0".to_string()),
                    headers: vibecast_sdk::HeaderMap::new(),
                },
                LicenseRoute {
                    route_id: "r0".to_string(),
                    system: DrmSystem::Widevine,
                    upstream_url: format!("https://example.com/license?titleId={title_id}"),
                    headers: vibecast_sdk::HeaderMap::new(),
                },
                &NoopForwarder,
            )
            .await
    }

    #[tokio::test]
    async fn resolve_license_uses_prime_api() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/playback/drm-vod/GetWidevineLicense"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "widevineLicense": {"license": BASE64.encode(b"license-bytes")}
            })))
            .mount(&server)
            .await;

        let (session, title_id) = licensed_session(&server, ContentKind::Vod).await;
        let response = resolve_license_for(&session, &title_id).await;
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"license-bytes");
    }

    #[tokio::test]
    async fn resolve_license_live_uses_live_license_mode() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/playback/drm/GetWidevineLicense"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "widevineLicense": {"license": BASE64.encode(b"live-license-bytes")}
            })))
            .mount(&server)
            .await;

        let (session, title_id) = licensed_session(&server, ContentKind::Live).await;
        let response = resolve_license_for(&session, &title_id).await;
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"live-license-bytes");
    }

    #[tokio::test]
    async fn resolve_license_linear_uses_linear_license_mode() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/playback/drm-linear/GetWidevineLicense"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "widevineLicense": {"license": BASE64.encode(b"linear-license-bytes")}
            })))
            .mount(&server)
            .await;

        let (session, title_id) = licensed_session(&server, ContentKind::Linear).await;
        let response = resolve_license_for(&session, &title_id).await;
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"linear-license-bytes");
    }

    #[tokio::test]
    async fn stale_envelopes_are_refreshed_before_licensing() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/playback/tags/getRefreshedPlaybackEnvelope"))
            .respond_with(ResponseTemplate::new(200).set_body_json(tags_response(
                "amzn1.dv.gti.example",
                "envelope-fresh",
                "corr-1",
            )))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/playback/drm-vod/GetWidevineLicense"))
            .and(body_partial_json(json!({
                "playbackEnvelope": "envelope-fresh",
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "widevineLicense": {"license": BASE64.encode(b"license-bytes")}
            })))
            .mount(&server)
            .await;

        let (session, title_id) = licensed_session(&server, ContentKind::Vod).await;
        {
            let mut state = session.state.lock().await;
            let title = state
                .title_state
                .get_mut(&title_id)
                .expect("seeded title state");
            title.correlation_id = Some("corr-1".to_string());
            title.envelope_expires_at = Some(now_ms() - 1000);
        }

        let response = resolve_license_for(&session, &title_id).await;
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"license-bytes");
        // The refreshed envelope is persisted for later renewals.
        assert_eq!(
            title_state(&session, &title_id).await.playback_envelope,
            "envelope-fresh"
        );
    }

    struct NoopForwarder;

    #[async_trait]
    impl LicenseForwarder for NoopForwarder {
        async fn forward(&self, _request: LicenseRequest, _route: LicenseRoute) -> LicenseResponse {
            LicenseResponse {
                body: Vec::new(),
                content_type: "application/octet-stream".to_string(),
                status: 500,
            }
        }
    }

    // -- helpers ------------------------------------------------------------

    impl PrimeSession {
        /// Seed a preload envelope directly (the wire path is covered by the
        /// namespace tests).
        async fn handle_preload_test(
            &self,
            content_id: &str,
            envelope: &str,
            correlation_id: Option<&str>,
            playback_resource_type: Option<&str>,
        ) {
            self.state.lock().await.title_state.insert(
                content_id.to_string(),
                TitlePlaybackState {
                    playback_envelope: envelope.to_string(),
                    correlation_id: correlation_id.map(str::to_string),
                    playback_resource_type: playback_resource_type.map(str::to_string),
                    ..TitlePlaybackState::default()
                },
            );
        }
    }

    #[test]
    fn helper_extracts_title_id_from_license_url() {
        assert_eq!(
            title_id_from_url("https://example.com/license?titleId=amzn1.dv.gti.example"),
            Some("amzn1.dv.gti.example".to_string())
        );
    }

    #[test]
    fn helper_normalizes_locale() {
        assert_eq!(
            extract_locale(Some(&json!({"locale": "sv-SE"}))).as_deref(),
            Some("sv_SE")
        );
    }
}
