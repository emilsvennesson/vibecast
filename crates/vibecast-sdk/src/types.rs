//! Owned data types exchanged between apps and the coordinator.

use cast_messages::{IdleReason, MediaImage, PlayerState, StreamType};
use serde_json::Value;

/// Supported DRM key systems.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrmSystem {
    /// Google Widevine (`com.widevine.alpha`).
    Widevine,
    /// Microsoft PlayReady (`com.microsoft.playready`).
    PlayReady,
    /// W3C ClearKey (`org.w3.clearkey`).
    ClearKey,
    /// Apple FairPlay Streaming (`com.apple.fps`).
    FairPlay,
}

/// DRM configuration for a protected stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrmInfo {
    /// Key system.
    pub system: DrmSystem,
    /// License acquisition URL.
    pub license_url: String,
    /// Extra headers required for license acquisition.
    pub headers: std::collections::HashMap<String, String>,
}

impl DrmInfo {
    /// Build DRM info with no extra headers.
    #[must_use]
    pub fn new(system: DrmSystem, license_url: impl Into<String>) -> Self {
        Self {
            system,
            license_url: license_url.into(),
            headers: std::collections::HashMap::new(),
        }
    }
}

/// Where a stream's manifest/media bytes come from.
///
/// Most apps point at a [`Url`](StreamSource::Url) the proxy fetches (and, for
/// DASH/HLS, normalizes). Apps that construct a manifest themselves (e.g.
/// YouTube synthesizing a DASH MPD from adaptive formats) return an
/// [`InlineManifest`](StreamSource::InlineManifest) body, which the bridge
/// serves verbatim from the session manifest route — so any player (browser
/// Shaka, Kodi InputStream Adaptive, …) consumes it as an ordinary proxied
/// manifest URL. Segment/media URLs inside an inline manifest must be absolute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamSource {
    /// Fetch (and normalize, for DASH/HLS) the manifest/media from this URL.
    Url(String),
    /// Serve this app-generated manifest body directly. The `content_type`
    /// on the owning [`PlaybackStream`] selects the manifest kind.
    InlineManifest(String),
    /// A finite, seekable audio or video resource owned by this load.
    InlineMedia(InlineMedia),
    /// A growing collection of load-local manifests and media segments.
    Files(MediaFiles),
}

/// Presentation seconds retained in a generated media source. This describes
/// the local cache, independent of any live DVR window or decoder buffer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MediaBuffer {
    pub start: f64,
    pub end: f64,
}

/// A load-local resource provider. Return only files owned by this presentation.
pub trait MediaResources: Send + Sync {
    /// Opaque app-local attachment identity for playback and seek callbacks.
    fn presentation_id(&self) -> Option<&str> {
        None
    }
    /// Direct CDM attachment (player document, element, keys) for this presentation.
    fn eme_attachment(&self) -> Option<(&str, u32, u32)> {
        None
    }
    /// Relative name of the initial manifest.
    fn entry(&self) -> &'static str;
    /// Sorted, disjoint retained ranges. An empty list means no playable media.
    fn buffered(&self) -> Option<Vec<MediaBuffer>> {
        None
    }
    /// Snapshot a file by exact relative name and return its MIME type.
    fn read(&self, name: &str) -> Option<(bytes::Bytes, &'static str)>;
}

/// Cloned playback snapshots share the same live provider.
#[derive(Clone)]
pub struct MediaFiles(pub std::sync::Arc<dyn MediaResources>);

impl PartialEq for MediaFiles {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for MediaFiles {}

impl std::fmt::Debug for MediaFiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MediaFiles")
    }
}

/// Immutable media shared across playback snapshots without copying its body.
#[derive(Clone, PartialEq, Eq)]
pub struct InlineMedia(pub bytes::Bytes);

impl std::fmt::Debug for InlineMedia {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("InlineMedia").field(&self.0.len()).finish()
    }
}

impl InlineMedia {
    /// Resolve a single HTTP byte range into a nonempty half-open slice.
    pub fn byte_range(header: &str, size: usize) -> Option<std::ops::Range<usize>> {
        let (unit, spec) = header.trim().split_once('=')?;
        if !unit.eq_ignore_ascii_case("bytes") {
            return None;
        }
        let (first, last) = spec.split_once('-')?;
        let number = |s: &str| {
            s.bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| s.parse::<usize>().ok())
                .flatten()
        };
        let start = if first.is_empty() {
            size.saturating_sub(number(last)?)
        } else {
            number(first)?
        };
        let end = if first.is_empty() || last.is_empty() {
            size
        } else {
            size.min(number(last)?.saturating_add(1))
        };
        (start < end).then_some(start..end)
    }
}

impl StreamSource {
    /// The fetch URL if this is a [`Url`](StreamSource::Url) source.
    #[must_use]
    pub fn as_url(&self) -> Option<&str> {
        match self {
            StreamSource::Url(url) => Some(url),
            StreamSource::InlineManifest(_)
            | StreamSource::InlineMedia(_)
            | StreamSource::Files(_) => None,
        }
    }
}

/// A single playable stream candidate with optional DRM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaybackStream {
    /// Where the stream's manifest/media bytes come from.
    pub source: StreamSource,
    /// MIME type.
    pub content_type: String,
    /// DRM configuration, if the stream is protected.
    pub drm: Option<DrmInfo>,
    /// Query string (`name=value[&...]`, already URL-encoded) the manifest
    /// proxy appends to every segment and initialization URL in the manifest,
    /// for CDNs that authorize each media request with a token parameter.
    pub segment_query: Option<String>,
    /// HTTP headers required on the stream's manifest and media requests (e.g.
    /// a `User-Agent` a CDN token is bound to). The manifest proxy sends them
    /// upstream, and they are forwarded to the player for its segment requests.
    pub request_headers: std::collections::HashMap<String, String>,
}

impl PlaybackStream {
    /// A clear stream the proxy fetches from `url`.
    #[must_use]
    pub fn url(url: impl Into<String>, content_type: impl Into<String>) -> Self {
        Self {
            source: StreamSource::Url(url.into()),
            content_type: content_type.into(),
            drm: None,
            segment_query: None,
            request_headers: std::collections::HashMap::new(),
        }
    }

    /// A clear stream served from an app-generated manifest `body`.
    #[must_use]
    pub fn inline_manifest(body: impl Into<String>, content_type: impl Into<String>) -> Self {
        Self {
            source: StreamSource::InlineManifest(body.into()),
            content_type: content_type.into(),
            drm: None,
            segment_query: None,
            request_headers: std::collections::HashMap::new(),
        }
    }

    /// Attach DRM configuration to this stream.
    #[must_use]
    pub fn with_drm(mut self, drm: DrmInfo) -> Self {
        self.drm = Some(drm);
        self
    }

    /// Append `query` to every segment/initialization URL the proxied manifest
    /// references (see [`segment_query`](Self::segment_query)).
    #[must_use]
    pub fn with_segment_query(mut self, query: impl Into<String>) -> Self {
        self.segment_query = Some(query.into());
        self
    }

    /// Require `name: value` on the stream's manifest and media requests (see
    /// [`request_headers`](Self::request_headers)).
    #[must_use]
    pub fn with_request_header(
        mut self,
        name: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        self.request_headers.insert(name.into(), value.into());
        self
    }
}

/// Per-load callback identity. Only the owning application resolves this ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetworkHooks {
    pub id: u64,
    pub manifest_request: bool,
    pub manifest_response: bool,
    pub segment_request: bool,
    pub segment_response: bool,
    pub captions_request: bool,
    pub license_request: bool,
    pub license_response: bool,
}

/// Resource selected by the receiver's media engine.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum NetworkResource {
    Manifest,
    Segment,
    Captions,
    License,
}

/// A media fetch before transmission. Never log headers, bodies or URLs.
pub struct NetworkRequest {
    pub content: Option<Vec<u8>>,
    pub url: String,
    pub headers: http::HeaderMap,
    pub timeout: Option<std::time::Duration>,
}

/// Canonical media description returned by an app's `resolve_media`.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaybackMedia {
    /// A receiver may replace or clear the sender’s ad schedule.
    pub ads: Option<cast_messages::AdSchedule>,
    pub network: Option<NetworkHooks>,
    /// Tracks supplied by the receiver, if it replaced the sender's list.
    pub tracks: Vec<cast_messages::Track>,
    pub text_track_style: Option<Value>,
    /// Owning session id.
    pub session_id: String,
    /// Stream candidates in preference order.
    pub streams: Vec<PlaybackStream>,
    /// On-demand vs live.
    pub stream_type: StreamType,
    /// Original content identifier from the LOAD request.
    pub content_id: Option<String>,
    /// Display title.
    pub title: Option<String>,
    /// Display subtitle.
    pub subtitle: Option<String>,
    /// Poster / artwork images.
    pub images: Vec<MediaImage>,
    /// Duration in seconds, if known.
    pub duration: Option<f64>,
    /// Whether playback starts automatically.
    pub autoplay: bool,
    /// Resume position in seconds.
    pub start_time: f64,
    /// For live streams, distinguish joining live from seeking to zero.
    pub start_at_live_edge: Option<bool>,
    /// Unix time corresponding to the live presentation origin.
    pub start_absolute_time: Option<f64>,
    /// App-specific data echoed to senders (`None` = omit).
    pub custom_data: Option<Value>,
}

impl PlaybackMedia {
    /// Build media with the common defaults (autoplay, no metadata).
    #[must_use]
    pub fn new(
        session_id: impl Into<String>,
        streams: Vec<PlaybackStream>,
        stream_type: StreamType,
    ) -> Self {
        Self {
            network: None,
            session_id: session_id.into(),
            streams,
            stream_type,
            tracks: Vec::new(),
            ads: None,
            text_track_style: None,
            content_id: None,
            title: None,
            subtitle: None,
            images: Vec::new(),
            duration: None,
            autoplay: true,
            start_time: 0.0,
            start_at_live_edge: None,
            start_absolute_time: None,
            custom_data: None,
        }
    }
}

/// Canonical playback state reported to apps via `on_playback_update`.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaybackState {
    /// Playback state.
    pub player_state: PlayerState,
    /// Current position in seconds.
    pub current_time: f64,
    /// Total duration in seconds, if known.
    pub duration: Option<f64>,
    /// Reason for entering IDLE, if applicable.
    pub idle_reason: Option<IdleReason>,
}

/// Credentials supplied with a `LAUNCH` request.
#[derive(Debug, Clone, Default)]
pub struct LaunchCredentials {
    /// Opaque credentials blob.
    pub credentials: Option<String>,
    /// Credentials type discriminator.
    pub credentials_type: Option<String>,
}
