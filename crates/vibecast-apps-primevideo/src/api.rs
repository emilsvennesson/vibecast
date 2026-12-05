//! Async HTTP client for Amazon Prime Video Cast APIs.
//!
//! Request and response shapes mirror Amazon's `ATVGCastReceiver` web
//! receiver. PRS requests post `globalParameters` next to the one URLs
//! section this receiver consumes; business errors travel inside the JSON
//! body (`globalError` or a section-level `error`); license endpoints split
//! per content kind (`drm-vod`, `drm`, `drm-linear`).

use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use url::{form_urlencoded, Url};
use uuid::Uuid;
use vibecast_sdk::StreamType;

use crate::models::{
    AuthRegisterResponse, AuthTokenResponse, LiveLinearPlaybackResourcesResponse,
    LivePlaybackResourcesResponse, LivePlaybackUrlsSection, PlayerChromeResourcesResponse,
    PrimeServiceError, RefreshedEnvelopeResponse, SessionizationPayload,
    VodPlaybackResourcesResponse, WidevineLicenseResponse,
};

pub const API_DEVICE_TYPE_ID: &str = "A2Y2Z7THWOTN8I";

/// Device profile mirrored from the GCast receiver's fixed identity strings.
const APP_NAME: &str = "ATVWeb";
const DEVICE_MODEL: &str = "SHIELD Android TV";
const FIRMWARE_VERSION: &str = "1.56.500000";
const PLAYER_BUNDLE_VERSION: &str = "ATVGCastReceiver-1.0.7440.0";
const API_FIRMWARE_VERSION: &str = "1";
const API_VERSION: &str = "1";
const ORIGIN: &str = "https://cloudfront.xp-assets.aiv-cdn.net";
const REFERER: &str = "https://cloudfront.xp-assets.aiv-cdn.net/";

/// Amazon's default "terminator" affinity route for Chrome-class receivers;
/// the web receiver resolves this from its startup config.
const DEFAULT_PLAYBACK_BASE_URL: &str = "https://aby4wfamebrp.api.amazonvideo.com";

// Marketplace ids and their auth endpoints, as selected by the receiver.
pub const MARKETPLACE_DE: &str = "A1PA6795UKMFR9";
pub const MARKETPLACE_JP: &str = "A1VC38T7YXB528";
pub const MARKETPLACE_UK: &str = "A1F83G8C2ARO7P";
pub const MARKETPLACE_US: &str = "ATVPDKIKX0DER";
pub const MARKETPLACE_ROE_EU: &str = "A3K6Y4MI8GDYMT";
pub const MARKETPLACE_ROW_EU: &str = "A2MFUE2XK8ZSSY";
pub const MARKETPLACE_ROW_FE: &str = "A15PK738MTQHSO";
pub const MARKETPLACE_ROW_NA: &str = "ART4WZ8MWBX2Y";
const AUTH_US: &str = "https://api.amazon.com";
const AUTH_UK: &str = "https://api.amazon.co.uk";
const AUTH_DE: &str = "https://api.amazon.de";
const AUTH_JP: &str = "https://api.amazon.co.jp";

/// Auth endpoint for a marketplace, mirroring the receiver's
/// `Endpoint.getEndpointForMarketplace` (unknown marketplaces default to the
/// UK/ROW endpoint).
#[must_use]
pub fn auth_base_url_for(marketplace_id: &str) -> &'static str {
    match marketplace_id {
        MARKETPLACE_US | MARKETPLACE_ROW_NA => AUTH_US,
        MARKETPLACE_DE => AUTH_DE,
        MARKETPLACE_JP | MARKETPLACE_ROW_FE => AUTH_JP,
        MARKETPLACE_UK | MARKETPLACE_ROE_EU | MARKETPLACE_ROW_EU => AUTH_UK,
        // Unknown marketplaces default to the UK/ROW endpoint.
        _ => AUTH_UK,
    }
}

/// Whether the GASC flavor of the playback APIs serves a marketplace. Classic
/// marketplaces (US, UK, DE, JP) use the non-GASC flavor.
#[must_use]
pub fn gasc_enabled(marketplace_id: &str) -> bool {
    !matches!(
        marketplace_id,
        MARKETPLACE_US | MARKETPLACE_UK | MARKETPLACE_DE | MARKETPLACE_JP
    )
}

/// The Prime pipeline that serves a title. It selects the PRS API, the PRS
/// request shape, and the Widevine license endpoint, mirroring the receiver's
/// `selectPrsV2Api`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ContentKind {
    /// On-demand: `GetVodPlaybackResources`, `/playback/drm-vod/…`.
    #[default]
    Vod,
    /// Live events: `GetLivePlaybackResources`, `/playback/drm/…`.
    Live,
    /// Linear channels and stations: `GetLiveLinearPlaybackResources`,
    /// `/playback/drm-linear/…`.
    Linear,
}

impl ContentKind {
    /// Classify a load the way the receiver does: a `LINEAR` envelope forces
    /// the linear pipeline; otherwise the sender's `videoMaterialType`
    /// decides, with the Cast stream type as a fallback for senders that
    /// predate `videoMaterialType`.
    #[must_use]
    pub fn classify(
        video_material_type: Option<&str>,
        playback_resource_type: Option<&str>,
        stream_type: StreamType,
    ) -> Self {
        if playback_resource_type == Some("LINEAR") {
            Self::Linear
        } else if video_material_type == Some("LiveStreaming") || stream_type == StreamType::Live {
            Self::Live
        } else {
            Self::Vod
        }
    }

    /// The PRS target a `PlaybackEnvelope.WrongApi.Use*` error code demands,
    /// if any.
    #[must_use]
    pub fn from_wrong_api_code(code: &str) -> Option<Self> {
        match code {
            "PlaybackEnvelope.WrongApi.UseVod" => Some(Self::Vod),
            "PlaybackEnvelope.WrongApi.UseLive" => Some(Self::Live),
            "PlaybackEnvelope.WrongApi.UseLiveLinear" => Some(Self::Linear),
            _ => None,
        }
    }
}

/// Endpoint and device-capability configuration for the Prime API client.
#[derive(Debug, Clone)]
pub struct PrimeApiConfig {
    /// Auth endpoint override; `None` derives the endpoint from the
    /// marketplace of each call (the receiver behavior).
    pub auth_base_url: Option<String>,
    /// Playback (PRS/DRM/TAGS) base URL.
    pub playback_base_url: String,
    pub display_width: u32,
    pub display_height: u32,
    pub hdcp_level: String,
    pub max_video_resolution: String,
    pub supported_codecs: Vec<String>,
    pub dynamic_range_formats: Vec<String>,
    pub supported_frame_rates: Vec<String>,
}

impl Default for PrimeApiConfig {
    fn default() -> Self {
        Self {
            auth_base_url: None,
            playback_base_url: DEFAULT_PLAYBACK_BASE_URL.to_string(),
            display_width: 1920,
            display_height: 1080,
            hdcp_level: "1.4".to_string(),
            max_video_resolution: "1080p".to_string(),
            supported_codecs: vec!["H265".to_string(), "H264".to_string()],
            dynamic_range_formats: vec!["None".to_string()],
            supported_frame_rates: vec!["Standard".to_string(), "High".to_string()],
        }
    }
}

/// Errors raised while calling Prime APIs.
#[derive(Debug)]
pub enum PrimeError {
    NoRefreshToken,
    NoActorToken,
    NoPlaybackUrls,
    NoPlaybackEnvelope,
    EnvelopeUnavailable,
    NoWidevineLicense,
    Http(reqwest::Error),
    Json(serde_json::Error),
    HttpStatus {
        status: u16,
        message: String,
    },
    /// A service-level error carried inside a response body (`globalError`,
    /// a section `error`, or a 4xx error envelope): the code callers match on,
    /// e.g. `PlaybackEnvelope.WrongApi.UseLiveLinear` or
    /// `PlaybackEnvelope.Expired`.
    Service {
        code: String,
        message: String,
    },
}

impl std::fmt::Display for PrimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoRefreshToken => write!(f, "prime register returned no refresh token"),
            Self::NoActorToken => write!(f, "prime token exchange returned no actor token"),
            Self::NoPlaybackUrls => write!(f, "prime playback response had no manifest URLs"),
            Self::NoPlaybackEnvelope => write!(f, "prime envelope refresh returned no envelope"),
            Self::EnvelopeUnavailable => write!(f, "prime envelope refresh was refused"),
            Self::NoWidevineLicense => write!(f, "prime license response missing license"),
            Self::Http(error) => write!(f, "{error}"),
            Self::Json(error) => write!(f, "JSON: {error}"),
            Self::HttpStatus { status, message } => write!(f, "HTTP {status}: {message}"),
            Self::Service { code, message } => write!(f, "{code}: {message}"),
        }
    }
}

impl std::error::Error for PrimeError {}

impl From<reqwest::Error> for PrimeError {
    fn from(error: reqwest::Error) -> Self {
        Self::Http(error)
    }
}

impl From<serde_json::Error> for PrimeError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

/// The PRS error code carried by an error object, if it has one.
fn service_error(error: &PrimeServiceError) -> Option<PrimeError> {
    let code = error.code.as_deref().unwrap_or("unknown");
    Some(PrimeError::Service {
        code: code.to_owned(),
        message: error.message.clone().unwrap_or_default(),
    })
}

/// Auth token tuple returned by Prime registration/token exchange.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PrimeAuthTokens {
    pub account_refresh_token: String,
    pub actor_access_token: String,
    pub actor_refresh_token: Option<String>,
    /// Seconds until the actor access token expires.
    pub actor_access_token_expires_in: Option<u64>,
}

/// Refreshed playback envelope fields for one title.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PrimeEnvelopeData {
    pub playback_envelope: String,
    pub correlation_id: Option<String>,
    /// Epoch milliseconds when the envelope expires, if reported.
    pub expires_at: Option<i64>,
}

/// Human-readable metadata for one Prime title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrimeCatalogMetadata {
    pub title: Option<String>,
    pub subtitle: Option<String>,
}

/// Normalized playback-resource response, shared by all content kinds.
#[derive(Debug, Clone, Default)]
pub struct PrimePlaybackResources {
    pub session_handoff_token: Option<String>,
    pub default_url_set_id: Option<String>,
    pub url_sets: Vec<crate::models::PlaybackUrlSetPayload>,
}

/// Inputs for one PRS playback-resources request.
pub struct PlaybackResourcesParams<'a> {
    /// The pipeline that serves the title.
    pub kind: ContentKind,
    pub token: &'a str,
    pub device_id: &'a str,
    pub marketplace_id: &'a str,
    pub title_id: &'a str,
    pub playback_envelope: &'a str,
    pub locale: &'a str,
    /// Stable per-playback session id, sent with live/linear requests.
    pub user_watch_session_id: &'a str,
}

/// Inputs for one Prime Widevine license request.
pub struct WidevineLicenseParams<'a> {
    pub token: &'a str,
    pub device_id: &'a str,
    pub marketplace_id: &'a str,
    pub title_id: &'a str,
    pub playback_envelope: &'a str,
    pub session_handoff_token: Option<&'a str>,
    pub challenge: &'a [u8],
    pub locale: &'a str,
    pub kind: ContentKind,
}

/// Minimal Prime Video API client.
#[derive(Clone)]
pub struct PrimeVideoApi {
    client: reqwest::Client,
    config: PrimeApiConfig,
}

impl PrimeVideoApi {
    /// Build a Prime API client.
    #[must_use]
    pub fn new(client: reqwest::Client, config: PrimeApiConfig) -> Self {
        Self { client, config }
    }

    /// Build the Widevine license endpoint URL for one title.
    #[must_use]
    pub fn widevine_license_url(
        &self,
        kind: ContentKind,
        device_id: &str,
        marketplace_id: &str,
        title_id: &str,
        locale: &str,
    ) -> String {
        let path = match kind {
            ContentKind::Vod => "/playback/drm-vod/GetWidevineLicense",
            ContentKind::Live => "/playback/drm/GetWidevineLicense",
            ContentKind::Linear => "/playback/drm-linear/GetWidevineLicense",
        };
        build_url(
            &self.config.playback_base_url,
            path,
            &self
                .base_query(device_id, marketplace_id, locale)
                .into_iter()
                .chain([
                    ("firmware", API_FIRMWARE_VERSION.to_string()),
                    ("titleId", title_id.to_string()),
                    ("nerid", new_nerid()),
                ])
                .collect::<Vec<_>>(),
        )
    }

    /// Run Prime's device registration API using a sender-provided link
    /// code, against the auth endpoint of `marketplace_id`.
    pub async fn register_device(
        &self,
        link_code: &str,
        device_id: &str,
        marketplace_id: &str,
    ) -> Result<PrimeAuthTokens, PrimeError> {
        let url = format!("{}/auth/register", self.auth_base(marketplace_id));
        let payload = json!({
            "registration_data": {
                "device_serial": device_id,
                "os_version": "Android",
                "app_name": APP_NAME,
                "app_version": "1.0",
                "device_model": "Generic GCast",
                "device_name": format!("GCast:{API_DEVICE_TYPE_ID}.{device_id}"),
                "device_type": API_DEVICE_TYPE_ID,
                "domain": "Device",
                "software_version": "1.0",
            },
            "auth_data": {"code": link_code},
            "requested_token_type": ["bearer"],
            "scopes": ["aiv:full"],
        });
        let register: AuthRegisterResponse = self
            .post_json(&url, &payload, None, "application/json")
            .await?;
        let refresh_token = register
            .response
            .and_then(|r| r.success)
            .and_then(|s| s.tokens)
            .and_then(|t| t.bearer)
            .map(|b| b.refresh_token)
            .filter(|token| !token.is_empty())
            .ok_or(PrimeError::NoRefreshToken)?;

        Ok(PrimeAuthTokens {
            account_refresh_token: refresh_token,
            ..PrimeAuthTokens::default()
        })
    }

    /// Exchange an account refresh token for an actor access token.
    pub async fn exchange_actor_token(
        &self,
        actor_id: &str,
        account_refresh_token: &str,
        marketplace_id: &str,
    ) -> Result<PrimeAuthTokens, PrimeError> {
        let url = format!("{}/auth/token", self.auth_base(marketplace_id));
        let payload = json!({
            "actor_id": actor_id,
            "app_name": APP_NAME,
            "requested_token_type": "actor_access_token",
            "source_token_type": "refresh_token",
            "source_device_tokens": [{
                "account_refresh_token": {"token": account_refresh_token},
                "device_type": API_DEVICE_TYPE_ID,
            }],
        });
        self.actor_tokens(&url, &payload, account_refresh_token)
            .await
    }

    /// Refresh an actor access token with its refresh token, as the receiver
    /// does hourly.
    pub async fn refresh_actor_token(
        &self,
        account_refresh_token: &str,
        actor_refresh_token: &str,
        marketplace_id: &str,
    ) -> Result<PrimeAuthTokens, PrimeError> {
        let url = format!("{}/auth/token", self.auth_base(marketplace_id));
        let payload = json!({
            "app_name": APP_NAME,
            "requested_token_type": "actor_access_token",
            "source_token_type": "refresh_token",
            "source_token": actor_refresh_token,
            "source_device_tokens": [{
                "account_refresh_token": {"token": account_refresh_token},
                "device_type": API_DEVICE_TYPE_ID,
                "actor_refresh_token": {"token": actor_refresh_token},
            }],
        });
        self.actor_tokens(&url, &payload, account_refresh_token)
            .await
    }

    /// Refresh a playback envelope using the sender's correlation id.
    pub async fn refresh_playback_envelope(
        &self,
        token: &str,
        device_id: &str,
        marketplace_id: &str,
        title_id: &str,
        correlation_id: &str,
    ) -> Result<PrimeEnvelopeData, PrimeError> {
        let url = build_url(
            &self.config.playback_base_url,
            "/playback/tags/getRefreshedPlaybackEnvelope",
            &self
                .base_query(device_id, marketplace_id, "")
                .into_iter()
                .chain([
                    ("firmware", API_FIRMWARE_VERSION.to_string()),
                    ("version", API_VERSION.to_string()),
                    ("nerid", new_nerid()),
                ])
                .collect::<Vec<_>>(),
        );
        let payload = json!({
            "deviceId": device_id,
            "deviceTypeId": API_DEVICE_TYPE_ID,
            "identifiers": {title_id: correlation_id},
            "geoToken": Value::Null,
            "identityContext": Value::Null,
        });
        let refreshed: RefreshedEnvelopeResponse = self
            .post_json(&url, &payload, Some(token), "text/plain")
            .await?;
        let item = refreshed
            .response
            .get(title_id)
            .ok_or(PrimeError::NoPlaybackEnvelope)?;
        if item.refresh_playback_envelope_unavailable_reason.is_some() {
            return Err(PrimeError::EnvelopeUnavailable);
        }
        let experience = item
            .playback_experience
            .as_ref()
            .ok_or(PrimeError::NoPlaybackEnvelope)?;
        let playback_envelope = experience
            .playback_envelope
            .clone()
            .filter(|envelope| !envelope.is_empty())
            .ok_or(PrimeError::NoPlaybackEnvelope)?;
        Ok(PrimeEnvelopeData {
            playback_envelope,
            correlation_id: experience.correlation_id.clone(),
            expires_at: experience
                .expiry_time
                .map(|secs| now_ms() + (secs * 1000.0) as i64),
        })
    }

    /// Resolve a title to DASH URL sets and sessionization data through the
    /// PRS pipeline that serves its content kind.
    pub async fn get_playback_resources(
        &self,
        params: PlaybackResourcesParams<'_>,
    ) -> Result<PrimePlaybackResources, PrimeError> {
        let PlaybackResourcesParams {
            kind,
            token,
            device_id,
            marketplace_id,
            title_id,
            playback_envelope,
            locale,
            user_watch_session_id,
        } = params;
        let (path, payload) = match kind {
            ContentKind::Vod => (
                "/playback/prs/GetVodPlaybackResources",
                self.vod_request(title_id, playback_envelope),
            ),
            ContentKind::Live => (
                "/playback/prs/GetLivePlaybackResources",
                self.live_request(title_id, playback_envelope, user_watch_session_id),
            ),
            ContentKind::Linear => (
                "/playback/prs/GetLiveLinearPlaybackResources",
                self.linear_request(title_id, playback_envelope, user_watch_session_id),
            ),
        };
        let url = build_url(
            &self.config.playback_base_url,
            path,
            &self
                .base_query(device_id, marketplace_id, locale)
                .into_iter()
                .chain([
                    ("firmware", API_FIRMWARE_VERSION.to_string()),
                    ("titleId", title_id.to_string()),
                    ("nerid", new_nerid()),
                ])
                .collect::<Vec<_>>(),
        );

        match kind {
            ContentKind::Vod => {
                let response: VodPlaybackResourcesResponse = self
                    .post_json(&url, &payload, Some(token), "text/plain")
                    .await?;
                vod_resources(response)
            }
            ContentKind::Live => {
                let response: LivePlaybackResourcesResponse = self
                    .post_json(&url, &payload, Some(token), "text/plain")
                    .await?;
                live_resources(
                    response.global_error.as_ref(),
                    response.live_playback_urls.as_ref(),
                    response.sessionization.as_ref(),
                )
            }
            ContentKind::Linear => {
                let response: LiveLinearPlaybackResourcesResponse = self
                    .post_json(&url, &payload, Some(token), "text/plain")
                    .await?;
                live_resources(
                    response.global_error.as_ref(),
                    response.live_linear_playback_urls.as_ref(),
                    response.sessionization.as_ref(),
                )
            }
        }
    }

    /// Fetch display metadata for a Prime title.
    pub async fn get_catalog_metadata(
        &self,
        token: &str,
        device_id: &str,
        marketplace_id: &str,
        title_id: &str,
        locale: &str,
    ) -> Result<Option<PrimeCatalogMetadata>, PrimeError> {
        let url = build_url(
            &self.config.playback_base_url,
            "/cdp/lumina/playerChromeResources/v1",
            &self
                .base_query(device_id, marketplace_id, locale)
                .into_iter()
                .chain([
                    ("desiredResources", "catalogMetadataV2".to_string()),
                    ("entityId", title_id.to_string()),
                    ("firmware", API_FIRMWARE_VERSION.to_string()),
                    ("widgetScheme", "pvplayer-web-v2".to_string()),
                    ("nerid", new_nerid()),
                ])
                .collect::<Vec<_>>(),
        );
        let parsed: PlayerChromeResourcesResponse = self.get_json(&url, token).await?;
        let Some(catalog) = parsed
            .resources
            .and_then(|r| r.catalog_metadata_v2)
            .and_then(|section| section.catalog)
        else {
            return Ok(None);
        };

        let title = non_empty(catalog.event_title).or_else(|| non_empty(catalog.title));
        let subtitle = non_empty(catalog.series_title);
        if title.is_none() && subtitle.is_none() {
            return Ok(None);
        }
        Ok(Some(PrimeCatalogMetadata { title, subtitle }))
    }

    /// Resolve one Widevine license challenge through Prime's DRM endpoint
    /// for the title's content kind.
    pub async fn get_widevine_license(
        &self,
        params: WidevineLicenseParams<'_>,
    ) -> Result<Vec<u8>, PrimeError> {
        let url = self.widevine_license_url(
            params.kind,
            params.device_id,
            params.marketplace_id,
            params.title_id,
            params.locale,
        );
        let mut payload = json!({
            "includeHdcpTestKey": true,
            "playbackEnvelope": params.playback_envelope,
            "licenseChallenge": BASE64.encode(params.challenge),
        });
        if let (Some(token), Some(object)) = (params.session_handoff_token, payload.as_object_mut())
        {
            object.insert(
                "sessionHandoffToken".to_string(),
                Value::String(token.to_string()),
            );
        }

        let parsed: WidevineLicenseResponse = self
            .post_json(&url, &payload, Some(params.token), "text/plain")
            .await?;
        let license = parsed
            .widevine_license
            .map(|payload| payload.license)
            .filter(|license| !license.is_empty())
            .ok_or(PrimeError::NoWidevineLicense)?;
        decode_b64(&license).map_err(|_| PrimeError::NoWidevineLicense)
    }

    /// Append Prime's receiver identity query to a manifest URL, as the web
    /// receiver does for every manifest request.
    #[must_use]
    pub fn manifest_query(&self, url: &str) -> String {
        let Ok(mut parsed) = Url::parse(url) else {
            return url.to_string();
        };
        let existing: HashSet<String> = parsed
            .query_pairs()
            .map(|(key, _)| key.into_owned())
            .collect();
        {
            let mut pairs = parsed.query_pairs_mut();
            for (key, value) in device_query_params() {
                if !existing.contains(key) {
                    pairs.append_pair(key, value);
                }
            }
        }
        parsed.to_string()
    }

    /// The receiver identity query for segment requests, appended by the
    /// player bridge to every media URL a proxied manifest references.
    #[must_use]
    pub fn segment_query(&self) -> String {
        form_urlencoded::Serializer::new(String::new())
            .extend_pairs(device_query_params())
            .finish()
    }

    fn auth_base(&self, marketplace_id: &str) -> String {
        self.config
            .auth_base_url
            .clone()
            .unwrap_or_else(|| auth_base_url_for(marketplace_id).to_owned())
    }

    /// Base query parameters shared by every playback-side call.
    fn base_query(
        &self,
        device_id: &str,
        marketplace_id: &str,
        locale: &str,
    ) -> Vec<(&'static str, String)> {
        let mut query = vec![
            ("deviceID", device_id.to_string()),
            ("deviceTypeID", API_DEVICE_TYPE_ID.to_string()),
            ("gascEnabled", gasc_enabled(marketplace_id).to_string()),
            ("marketplaceID", marketplace_id.to_string()),
        ];
        if !locale.is_empty() {
            query.push(("uxLocale", locale.to_string()));
        }
        query
    }

    async fn actor_tokens(
        &self,
        url: &str,
        payload: &Value,
        account_refresh_token: &str,
    ) -> Result<PrimeAuthTokens, PrimeError> {
        let tokens: AuthTokenResponse = self
            .post_json(url, payload, None, "application/json")
            .await?;
        let device_token = tokens
            .device_tokens
            .into_iter()
            .next()
            .ok_or(PrimeError::NoActorToken)?;
        let access = device_token
            .actor_access_token
            .ok_or(PrimeError::NoActorToken)?;
        let actor_access_token = non_empty(Some(access.token)).ok_or(PrimeError::NoActorToken)?;
        let actor_refresh_token = device_token
            .actor_refresh_token
            .and_then(|t| non_empty(Some(t.token)));

        Ok(PrimeAuthTokens {
            account_refresh_token: account_refresh_token.to_string(),
            actor_access_token,
            actor_refresh_token,
            actor_access_token_expires_in: access.expires_in,
        })
    }

    fn vod_request(&self, title_id: &str, playback_envelope: &str) -> Value {
        json!({
            "globalParameters": self.global_parameters(playback_envelope, None),
            "playbackDataRequest": {},
            "vodPlaybackUrlsRequest": {
                "device": {
                    "hdcpLevel": self.config.hdcp_level,
                    "maxVideoResolution": self.config.max_video_resolution,
                    "supportedStreamingTechnologies": ["DASH"],
                    "streamingTechnologies": {"DASH": self.dash_capabilities(true)},
                    "displayWidth": self.config.display_width,
                    "displayHeight": self.config.display_height,
                },
                "ads": minimal_ads(),
                "playbackCustomizations": {},
                "playbackSettingsRequest": self.playback_settings(title_id),
            },
        })
    }

    fn live_request(
        &self,
        title_id: &str,
        playback_envelope: &str,
        user_watch_session_id: &str,
    ) -> Value {
        json!({
            "globalParameters": self.global_parameters(playback_envelope, Some(user_watch_session_id)),
            "playbackDataRequest": {},
            "livePlaybackUrlsRequest": {
                "device": {
                    "firmwareVersion": FIRMWARE_VERSION,
                    "hdcpLevel": self.config.hdcp_level,
                    "liveManifestTypes": ["Live"],
                    "playableLiveManifestTypes": playable_live_manifest_types(),
                    "maxVideoResolution": "2160p",
                    "operatingSystem": "Android",
                    "supportedStreamingTechnologies": ["DASH"],
                    "streamingTechnologies": {"DASH": self.dash_capabilities(false)},
                },
                "ads": minimal_ads(),
                "playbackCustomizations": {},
                "playbackSettingsRequest": self.playback_settings(title_id),
            },
        })
    }

    fn linear_request(
        &self,
        title_id: &str,
        playback_envelope: &str,
        user_watch_session_id: &str,
    ) -> Value {
        json!({
            "globalParameters": self.global_parameters(playback_envelope, Some(user_watch_session_id)),
            "playbackDataRequest": {},
            "liveLinearPlaybackUrlsRequest": {
                "device": {
                    "firmwareVersion": FIRMWARE_VERSION,
                    "hdcpLevel": self.config.hdcp_level,
                    "playableLiveManifestTypes": playable_live_manifest_types(),
                    "maxVideoResolution": "2160p",
                    "operatingSystem": "Android",
                    "supportedStreamingTechnologies": ["DASH"],
                    "streamingTechnologies": {"DASH": self.dash_capabilities(false)},
                },
                "ads": minimal_ads(),
                "playbackCustomizations": {},
                "playbackSettingsRequest": self.playback_settings(title_id),
            },
        })
    }

    fn global_parameters(
        &self,
        playback_envelope: &str,
        user_watch_session_id: Option<&str>,
    ) -> Value {
        let mut value = json!({
            "deviceCapabilityFamily": "WebPlayer",
            "playbackEnvelope": playback_envelope,
            "capabilityDiscriminators": {
                "operatingSystem": {"name": "Android", "version": "11.0"},
                "deviceModel": {"name": DEVICE_MODEL, "version": "UNKNOWN"},
                "middleware": {"name": "Chrome", "version": "92.0.4515.0"},
                "nativeApplication": {"name": "CAF Receiver SDK", "version": "3.0.0137"},
                "firmware": {"name": "UNKNOWN", "version": FIRMWARE_VERSION},
                "hfrControlMode": "Legacy",
                "displayResolution": {
                    "height": self.config.display_height,
                    "width": self.config.display_width,
                },
            },
        });
        if let (Some(id), Some(object)) = (user_watch_session_id, value.as_object_mut()) {
            object.insert(
                "sessionTrackingMode".to_string(),
                Value::String("WITH_SESSION_HANDOFF".to_string()),
            );
            object.insert(
                "userWatchSessionId".to_string(),
                Value::String(id.to_string()),
            );
        }
        value
    }

    /// DASH capabilities for the streaming-technology block of a device
    /// descriptor. VOD additionally pins the manifest representations that
    /// put subtitles and trickplay in the manifest.
    fn dash_capabilities(&self, vod: bool) -> Value {
        let mut value = json!({
            "bitrateAdaptations": ["CBR", "CVBR"],
            "codecs": self.config.supported_codecs,
            "drmKeyScheme": "DualKey",
            "drmType": "Widevine",
            "dynamicRangeFormats": self.config.dynamic_range_formats,
            "edgeDeliveryAuthorizationSchemes": ["PVExchangeV1", "Transparent"],
            "fragmentRepresentations": ["ByteOffsetRange", "SeparateFile"],
            "frameRates": self.config.supported_frame_rates,
        });
        if vod {
            if let Some(object) = value.as_object_mut() {
                object.insert(
                    "stitchType".to_string(),
                    Value::String("MultiPeriod".to_string()),
                );
                object.insert(
                    "segmentInfoType".to_string(),
                    Value::String("Base".to_string()),
                );
                object.insert(
                    "timedTextRepresentations".to_string(),
                    json!(["NotInManifestNorStream", "SeparateStreamInManifest"]),
                );
                object.insert(
                    "trickplayRepresentations".to_string(),
                    json!(["NotInManifestNorStream"]),
                );
                object.insert(
                    "variableAspectRatio".to_string(),
                    Value::String("unsupported".to_string()),
                );
            }
        }
        value
    }

    fn playback_settings(&self, title_id: &str) -> Value {
        json!({
            "deviceModel": DEVICE_MODEL,
            "operatingSystemName": "Android",
            "firmware": FIRMWARE_VERSION,
            "playerType": "xp",
            "responseFormatVersion": "1.0.0",
            "titleId": title_id,
        })
    }

    async fn get_json<T>(&self, url: &str, token: &str) -> Result<T, PrimeError>
    where
        T: DeserializeOwned,
    {
        let response = self
            .headers(self.client.get(url), Some(token), None)
            .send()
            .await?;
        parse_json(response).await
    }

    async fn post_json<T>(
        &self,
        url: &str,
        payload: &Value,
        token: Option<&str>,
        content_type: &str,
    ) -> Result<T, PrimeError>
    where
        T: DeserializeOwned,
    {
        let builder = self.headers(self.client.post(url), token, Some(content_type));
        let builder = if content_type == "application/json" {
            builder.json(payload)
        } else {
            builder.body(serde_json::to_string(payload)?)
        };
        let response = builder.send().await?;
        parse_json(response).await
    }

    fn headers(
        &self,
        builder: reqwest::RequestBuilder,
        token: Option<&str>,
        content_type: Option<&str>,
    ) -> reqwest::RequestBuilder {
        let mut builder = builder
            .header("Accept", "*/*")
            .header("Accept-Language", "en-US")
            .header("Origin", ORIGIN)
            .header("Referer", REFERER);
        if let Some(content_type) = content_type {
            builder = builder.header("Content-Type", content_type);
        }
        if let Some(token) = token.filter(|token| !token.is_empty()) {
            builder = builder.header("Authorization", format!("Bearer {token}"));
        }
        builder
    }
}

/// The ad-context object real receivers send when the sender provides no ad
/// parameters: constant fields, no ad machinery.
fn minimal_ads() -> Value {
    json!({"mainContentResumeOffsetHintMillis": 0, "playerContractVersion": 1})
}

/// Which live manifest types this receiver can play. vibecast reports no DAI
/// and no embedded-trickplay support, so the service serves plain live
/// manifests without ad stitching.
fn playable_live_manifest_types() -> Value {
    json!({
        "Live": {
            "daiSettings": {
                "supportsDai": "notSupported",
                "supportedDaiFeatures": {"supportsEmbeddedTrickplay": "notSupported"},
            },
            "embeddedTrickplaySettings": {"supportsEmbeddedTrickplay": "notSupported"},
        }
    })
}

/// The receiver identity query parameters Prime's CDN expects on manifest
/// and segment requests.
fn device_query_params() -> [(&'static str, &'static str); 3] {
    [
        ("amznDtid", API_DEVICE_TYPE_ID),
        ("amznPN", "xp"),
        ("amznPV", PLAYER_BUNDLE_VERSION),
    ]
}

fn vod_resources(
    response: VodPlaybackResourcesResponse,
) -> Result<PrimePlaybackResources, PrimeError> {
    if let Some(error) = response.global_error.as_ref().and_then(service_error) {
        return Err(error);
    }
    let section = response
        .vod_playback_urls
        .ok_or(PrimeError::NoPlaybackUrls)?;
    if let Some(error) = section.error.as_ref().and_then(service_error) {
        return Err(error);
    }
    let playback_urls = section
        .result
        .and_then(|result| result.playback_urls)
        .ok_or(PrimeError::NoPlaybackUrls)?;
    Ok(PrimePlaybackResources {
        session_handoff_token: response
            .sessionization
            .and_then(|session| session.session_handoff_token),
        default_url_set_id: playback_urls.default_url_set_id,
        url_sets: playback_urls.url_sets,
    })
}

/// Shared shape of the live and live-linear URLs sections.
fn live_resources(
    global_error: Option<&PrimeServiceError>,
    section: Option<&LivePlaybackUrlsSection>,
    sessionization: Option<&SessionizationPayload>,
) -> Result<PrimePlaybackResources, PrimeError> {
    if let Some(error) = global_error.and_then(service_error) {
        return Err(error);
    }
    if let Some(error) = section
        .and_then(|section| section.error.as_ref())
        .and_then(service_error)
    {
        return Err(error);
    }
    let result = section
        .and_then(|section| section.result.as_ref())
        .ok_or(PrimeError::NoPlaybackUrls)?;
    let url_sets: Vec<crate::models::PlaybackUrlSetPayload> = result
        .url_sets
        .iter()
        .filter_map(|url_set| {
            let url = url_set.urls.as_ref()?.manifest.as_ref()?.url.clone()?;
            if url.is_empty() {
                return None;
            }
            Some(crate::models::PlaybackUrlSetPayload {
                url_set_id: url_set.url_set_id.clone(),
                url,
            })
        })
        .collect();
    if url_sets.is_empty() {
        return Err(PrimeError::NoPlaybackUrls);
    }
    Ok(PrimePlaybackResources {
        session_handoff_token: sessionization
            .and_then(|session| session.session_handoff_token.clone()),
        default_url_set_id: result.default_url_set_id.clone(),
        url_sets,
    })
}

async fn parse_json<T>(response: reqwest::Response) -> Result<T, PrimeError>
where
    T: DeserializeOwned,
{
    let status = response.status();
    let text = response.text().await?;
    if status.as_u16() >= 400 {
        if let Some(error) = service_error_from_body(&text) {
            return Err(error);
        }
        return Err(PrimeError::HttpStatus {
            status: status.as_u16(),
            message: preview(&text),
        });
    }
    serde_json::from_str(&text).map_err(PrimeError::Json)
}

/// Extract a service error from a non-2xx body, trying the shapes Prime's
/// APIs use: `{"error": {…}}`, `{"globalError": {…}}`, and the CDP envelope
/// `{"message": {"statusCode": "ERROR", "body": {…}}}`.
fn service_error_from_body(text: &str) -> Option<PrimeError> {
    let value: Value = serde_json::from_str(text).ok()?;
    let error_at = |value: &Value| -> Option<PrimeError> {
        let code = value.get("code")?.as_str()?;
        let message = value
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default();
        Some(PrimeError::Service {
            code: code.to_owned(),
            message: message.to_owned(),
        })
    };
    error_at(value.get("error")?)
        .or_else(|| error_at(value.get("globalError")?))
        .or_else(|| error_at(value.get("message")?.get("body")?))
}

fn preview(text: &str) -> String {
    text.replace('\n', " ").chars().take(300).collect()
}

fn build_url(base: &str, path: &str, query: &[(&str, String)]) -> String {
    let encoded = query
        .iter()
        .fold(
            form_urlencoded::Serializer::new(String::new()),
            |mut serializer, (key, value)| {
                serializer.append_pair(key, value);
                serializer
            },
        )
        .finish();
    format!("{base}{path}?{encoded}")
}

fn new_nerid() -> String {
    let uuid = Uuid::new_v4().simple().to_string();
    format!("vibecast{}", &uuid[..16])
}

/// Current wall-clock time in epoch milliseconds.
pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or_default()
}

fn non_empty(value: Option<String>) -> Option<String> {
    let trimmed = value?.trim().to_string();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn decode_b64(value: &str) -> Result<Vec<u8>, base64::DecodeError> {
    let mut padded = value.to_string();
    let missing = (4 - padded.len() % 4) % 4;
    padded.extend(std::iter::repeat_n('=', missing));
    BASE64.decode(padded)
}
