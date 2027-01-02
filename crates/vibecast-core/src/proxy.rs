//! Session-scoped DRM-license and manifest proxy handler.
//!
//! Handles the proxied license/manifest requests and the stream-URL rewriting.
//! Registered with the player bridge under the session id, it runs inside the
//! bridge's HTTP handler tasks (not the hub actor), so its upstream fetches
//! never block message routing.
//!
//! License requests are dispatched to the app session's `resolve_license`,
//! which by default forwards them via [`DefaultLicenseForwarder`]; apps like
//! Prime Video override it for custom DRM handling.

use crate::relay::Relay;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use cast_messages::LiveSeekableRange;
use http::{HeaderMap, HeaderName, HeaderValue};
use vibecast_player_api::headers::{filter_upstream_response_headers, HOP_BY_HOP_REQUEST_HEADERS};
use vibecast_player_api::{
    append_segment_query, default_manifest_content_type, infer_manifest_kind,
    manifest::proxy_hls_playlists, manifest_route_suffix, normalize_manifest_bytes, DrmPayload,
    DrmSystem as WireDrmSystem, LicenseHandler, LicenseRequest as WireLicenseRequest,
    LicenseResponse as WireLicenseResponse, ManifestHandler, ManifestKind, ManifestProxyRequest,
    ManifestProxyResponse, PlaybackMediaPayload, PlaybackStreamPayload, ProxyResult, RouteId,
};
use vibecast_sdk::{
    AppContext, AppSession, DrmSystem, LicenseForwarder, LicenseRequest, LicenseResponse,
    LicenseRoute as SdkLicenseRoute, PlaybackMedia, PlaybackStream, StreamSource,
};

/// A resolved DRM license target.
pub(crate) struct LicenseRoute {
    pub system: DrmSystem,
    pub upstream_url: String,
    pub headers: HeaderMap,
}

/// Where a proxied manifest's bytes come from.
pub(crate) enum ManifestSource {
    /// Fetch (and normalize) the manifest from this upstream URL.
    Upstream(String),
    /// Serve these app-generated manifest bytes verbatim (already absolute).
    Inline(Vec<u8>),
    Files {
        prefix: String,
        files: vibecast_sdk::MediaFiles,
    },
    Media {
        key: String,
        body: bytes::Bytes,
    },
}

/// A resolved manifest target.
pub(crate) struct ManifestRoute {
    pub kind: ManifestKind,
    live: bool,
    pub content_type: String,
    pub source: ManifestSource,
    /// Query appended to every segment URL in the manifest (CDN auth tokens).
    pub segment_query: Option<String>,
    /// App-required headers for the upstream fetch; they override the player's.
    pub request_headers: HeaderMap,
    /// Upstream URLs of the HLS child playlists this route has rewritten to
    /// `?child={index}`.
    children: Mutex<Vec<Playlist>>,
}

struct Playlist {
    url: String,
    primary: bool,
}

impl ManifestRoute {
    pub(crate) fn headers_for(&self, url: &url::Url) -> HeaderMap {
        if let ManifestSource::Upstream(src) = &self.source {
            if url::Url::parse(src).is_ok_and(|src| src.origin() == url.origin()) {
                return self.request_headers.clone();
            }
        }
        let mut safe = HeaderMap::new();
        if let Some(ua) = self.request_headers.get(http::header::USER_AGENT) {
            safe.insert(http::header::USER_AGENT, ua.clone());
        }
        safe
    }

    /// Apply `segment_query` to a normalized manifest body: HLS master
    /// playlists get their children routed back through `route_file`, media
    /// manifests get the query on every segment URL.
    fn tokenize(&self, body: Vec<u8>, route_file: &str, relay: Option<&Relay>) -> Vec<u8> {
        let query = self.segment_query.as_deref().unwrap_or("");
        if self.kind == ManifestKind::Hls {
            if let Some(master) = proxy_hls_playlists(&body, route_file, query, |uri, primary| {
                self.child(uri, primary)
            }) {
                return master;
            }
        }
        let body = append_segment_query(&body, self.kind, query);
        match relay {
            Some(relay) => vibecast_player_api::manifest::route_media(&body, self.kind, |url| {
                relay.register(url, self)
            }),
            None => body,
        }
    }

    /// The index of child playlist `uri`, registering it on first sight.
    fn child(&self, uri: &str, primary: bool) -> usize {
        let mut children = self.children.lock().unwrap_or_else(PoisonError::into_inner);
        children
            .iter()
            .position(|child| child.url == uri && child.primary == primary)
            .unwrap_or_else(|| {
                children.push(Playlist {
                    url: uri.to_string(),
                    primary,
                });
                children.len() - 1
            })
    }
}

/// Session-scoped proxy handler backing the bridge's license/manifest routes.
pub(crate) struct SessionProxy {
    pub network: Option<vibecast_sdk::NetworkHooks>,
    pub relay: Relay,
    timeline: Mutex<Timeline>,
    app: Arc<dyn AppSession>,
    ctx: AppContext,
    license_routes: HashMap<RouteId, LicenseRoute>,
    pub manifest_routes: HashMap<RouteId, ManifestRoute>,
}

// Keep only the most recent playlist. Sequence numbers are local to a
// rendition and do not encode elapsed time. Sum actual expired durations.
struct HlsWindow {
    child: Option<usize>,
    sequence: u64,
    durations: Vec<f64>,
    range: LiveSeekableRange,
}

fn hls_window(body: &[u8], child: Option<usize>) -> Option<HlsWindow> {
    let mut lines = std::str::from_utf8(body).ok()?.lines();
    if lines.next()? != "#EXTM3U" {
        return None;
    }
    let mut event = false;
    let mut sequence = 0;
    let mut durations = Vec::new();
    let mut end = 0.0;
    let mut done = false;
    let mut pending = None;
    for line in lines {
        if line == "#EXT-X-PLAYLIST-TYPE:EVENT" {
            event = true;
        } else if line.starts_with("#EXT-X-PLAYLIST-TYPE:") || line.starts_with("#EXT-X-SKIP:") {
            return None;
        } else if let Some(value) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            sequence = value.parse().ok()?;
        } else if line == "#EXT-X-ENDLIST" {
            done = true;
        } else if let Some(value) = line.strip_prefix("#EXTINF:") {
            let duration = value.split(',').next()?.parse::<f64>().ok()?;
            if !duration.is_finite() || duration <= 0.0 || pending.replace(duration).is_some() {
                return None;
            }
        } else if !line.is_empty() && !line.starts_with('#') {
            let duration = pending.take()?;
            if !event {
                durations.push(duration);
            }
            end += duration;
        }
    }
    (pending.is_none() && end > 0.0 && end.is_finite()).then_some(HlsWindow {
        child,
        sequence,
        durations,
        range: LiveSeekableRange {
            start: 0.0,
            end,
            is_moving_window: !event,
            is_live_done: done,
        },
    })
}

#[derive(Default)]
enum Timeline {
    #[default]
    Empty,
    Known(HlsWindow),
    Unaligned,
}

impl Timeline {
    fn observe(&mut self, mut next: HlsWindow) {
        match self {
            Self::Unaligned => return,
            Self::Empty => {
                // A static playlist alone isn't evidence of a live transition.
                if next.range.is_moving_window && next.range.is_live_done {
                    return;
                }
            }
            Self::Known(old) => {
                if old.range.is_live_done
                    || next.range.is_moving_window != old.range.is_moving_window
                {
                    return;
                }
                if next.range.is_moving_window {
                    if next.child != old.child {
                        *self = Self::Unaligned;
                        return;
                    }
                    let Some(delta) = next.sequence.checked_sub(old.sequence) else {
                        return;
                    };
                    let Some(expired) = usize::try_from(delta)
                        .ok()
                        .and_then(|n| old.durations.get(..n))
                    else {
                        // Missed at least one full segment. Do not invent its duration.
                        *self = Self::Unaligned;
                        return;
                    };
                    next.range.start = old.range.start + expired.iter().sum::<f64>();
                    next.range.end += next.range.start;
                }
                if next.range.end + 1e-6 < old.range.end || !next.range.end.is_finite() {
                    return;
                }
            }
        }
        *self = Self::Known(next);
    }
}

impl SessionProxy {
    pub(crate) fn resource_buffer(&self) -> Option<Vec<vibecast_sdk::MediaBuffer>> {
        self.manifest_routes
            .values()
            .find_map(|route| match &route.source {
                ManifestSource::Files { files, .. } => files.0.buffered(),
                _ => None,
            })
    }

    pub(crate) fn hls_range(&self) -> Option<LiveSeekableRange> {
        match &*self.timeline.lock().unwrap_or_else(PoisonError::into_inner) {
            Timeline::Known(window) => Some(window.range),
            _ => None,
        }
    }

    pub(crate) fn new(
        app: Arc<dyn AppSession>,
        ctx: AppContext,
        manifest_routes: HashMap<RouteId, ManifestRoute>,
        license_routes: HashMap<RouteId, LicenseRoute>,
    ) -> Self {
        Self {
            network: None,
            relay: Relay::default(),
            timeline: Mutex::default(),
            app,
            ctx,
            license_routes,
            manifest_routes,
        }
    }
}

#[async_trait]
impl LicenseHandler for SessionProxy {
    async fn handle_license(
        &self,
        request: WireLicenseRequest,
    ) -> ProxyResult<WireLicenseResponse> {
        let Some(route_id) = request.route_id else {
            return Ok(error_license(400, "missing license route"));
        };
        let Some(route) = self.license_routes.get(&route_id) else {
            return Ok(error_license(404, "unknown license route"));
        };

        let req_bytes = request.body.len();
        let upstream_url = route.upstream_url.clone();
        let system = route.system;
        let sdk_request = LicenseRequest {
            session_id: request.session_id.clone(),
            body: request.body,
            content_type: request.content_type,
            route_id: Some(route_id.to_string()),
            headers: request.headers,
        };
        let sdk_route = SdkLicenseRoute {
            route_id: route_id.to_string(),
            system,
            upstream_url: upstream_url.clone(),
            headers: route.headers.clone(),
        };
        let forwarder = DefaultLicenseForwarder(self);
        tracing::info!(
            session_id = %request.session_id,
            req_bytes,
            ?system,
            "license request forwarding"
        );
        let started = tokio::time::Instant::now();
        let response = self
            .app
            .resolve_license(&self.ctx, sdk_request, sdk_route, &forwarder)
            .await;
        match &response {
            LicenseResponse { status, body, .. } if *status >= 200 && *status < 300 => {
                tracing::info!(
                    session_id = %request.session_id,
                    status = *status,
                    resp_bytes = body.len(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "license response"
                );
            }
            LicenseResponse { status, body, .. } => {
                tracing::warn!(
                    session_id = %request.session_id,
                    status = *status,
                    resp_bytes = body.len(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "license response non-2xx"
                );
            }
        }
        Ok(WireLicenseResponse {
            body: response.body,
            content_type: response.content_type,
            status: response.status,
        })
    }
}

#[async_trait]
impl ManifestHandler for SessionProxy {
    async fn stream(
        &self,
        resource: &str,
        method: http::Method,
        headers: HeaderMap,
    ) -> ProxyResult<Option<vibecast_player_api::proxy::MediaResponse>> {
        for route in self.manifest_routes.values() {
            if let ManifestSource::Files { prefix, files } = &route.source {
                if let Some(name) = resource.strip_prefix(prefix) {
                    let Some((bytes, mime)) = files.0.read(name) else {
                        return Ok(None);
                    };
                    return crate::relay::inline(&bytes, mime, method, headers).map(Some);
                }
            }
            if let ManifestSource::Media { key, body } = &route.source {
                if key == resource {
                    return crate::relay::inline(body, &route.content_type, method, headers)
                        .map(Some);
                }
            }
        }
        self.relay
            .get(
                resource,
                method,
                headers,
                self.network
                    .map(|hooks| (self.app.as_ref(), &self.ctx, hooks)),
            )
            .await
    }

    async fn handle_manifest(
        &self,
        request: ManifestProxyRequest,
    ) -> ProxyResult<ManifestProxyResponse> {
        let Some(route) = self.manifest_routes.get(&request.route_id) else {
            return Ok(error_manifest(404, "unknown manifest route"));
        };

        if route.kind == ManifestKind::Unknown {
            return Ok(error_manifest(404, "not a manifest"));
        }
        let is_head = request.method == http::Method::HEAD;
        let suffix = manifest_route_suffix(route.kind);
        let route_file = if request.relay {
            format!("{}.relay{}", request.route_id, suffix)
        } else {
            format!("{}{suffix}", request.route_id)
        };
        let (child_url, primary) = match request.child {
            Some(index) => {
                let children = route
                    .children
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                match children.get(index) {
                    Some(child) => (Some(child.url.clone()), child.primary),
                    None => return Ok(error_manifest(404, "unknown child playlist")),
                }
            }
            None => (None, true),
        };

        let process = |body: Vec<u8>| {
            // Alternate audio, subtitles and trick-play playlists may finish
            // independently. Only the main presentation can signal live end.
            if route.live
                && route.kind == ManifestKind::Hls
                && self.manifest_routes.len() == 1
                && primary
            {
                if let Some(window) = hls_window(&body, request.child) {
                    self.timeline
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .observe(window);
                }
            }
            route.tokenize(body, &route_file, request.relay.then_some(&self.relay))
        };

        // Inline manifests go through the same normalization as remote ones.
        let upstream_url = match (&child_url, &route.source) {
            (Some(url), _) => url,
            (None, ManifestSource::Inline(body)) => {
                let content_type = if route.content_type.is_empty() {
                    default_manifest_content_type(route.kind).to_string()
                } else {
                    route.content_type.clone()
                };
                return Ok(ManifestProxyResponse {
                    body: if is_head {
                        Vec::new()
                    } else {
                        process(normalize_manifest_bytes(body, "", Some(&content_type)).0)
                    },
                    content_type,
                    status: 200,
                    headers: HeaderMap::new(),
                });
            }
            (None, ManifestSource::Media { .. } | ManifestSource::Files { .. }) => {
                return Ok(error_manifest(404, "not a manifest"))
            }
            (None, ManifestSource::Upstream(url)) => url,
        };

        let Ok(url) = url::Url::parse(upstream_url) else {
            return Ok(error_manifest(502, "invalid manifest URL"));
        };
        let mut headers = route.headers_for(&url);
        for name in [
            http::header::ACCEPT,
            http::header::USER_AGENT,
            http::header::ACCEPT_LANGUAGE,
        ] {
            if let Some(value) = request.headers.get(&name) {
                headers.entry(name).or_insert(value.clone());
            }
        }
        let method = if is_head {
            reqwest::Method::HEAD
        } else {
            reqwest::Method::GET
        };

        let mut fetch = vibecast_sdk::NetworkRequest {
            url: url.into(),
            headers,
            timeout: None,
            content: None,
        };
        if let Some(hooks) = self.network.filter(|h| h.manifest_request) {
            fetch = match self
                .app
                .network_request(
                    &self.ctx,
                    hooks.id,
                    vibecast_sdk::NetworkResource::Manifest,
                    fetch,
                )
                .await
            {
                Ok(updated) => updated,
                Err(_) => return Ok(error_manifest(502, "manifest request handler failed")),
            };
        }
        let Ok(url) = url::Url::parse(&fetch.url) else {
            return Ok(error_manifest(502, "invalid manifest URL"));
        };
        let mut response = match self
            .relay
            .fetch(method, url, fetch.headers, fetch.timeout)
            .await
        {
            Ok(response) => response,
            Err(_) => {
                tracing::warn!("manifest fetch failed");
                return Ok(error_manifest(502, "manifest request failed"));
            }
        };

        let final_url = response.url().to_string();
        let status = response.status().as_u16();
        let mut content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
            .unwrap_or_else(|| {
                if route.content_type.is_empty() {
                    default_manifest_content_type(route.kind).to_string()
                } else {
                    route.content_type.clone()
                }
            });
        let response_headers = filter_upstream_response_headers(response.headers());

        if is_head {
            return Ok(ManifestProxyResponse {
                body: Vec::new(),
                content_type,
                status,
                headers: response_headers,
            });
        }

        let mut body = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) if body.len() + chunk.len() <= 16 * 1024 * 1024 => {
                    body.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                _ => return Ok(error_manifest(502, "invalid or oversized manifest")),
            }
        }
        if status < 400 {
            if let Some(hooks) = self.network.filter(|h| h.manifest_response) {
                let Ok(text) = String::from_utf8(body) else {
                    return Ok(error_manifest(502, "invalid manifest text"));
                };
                body = match self
                    .app
                    .manifest_response(&self.ctx, hooks.id, response.headers(), text)
                    .await
                {
                    Ok(text) => text.into_bytes(),
                    Err(_) => return Ok(error_manifest(502, "manifest response handler failed")),
                };
            }
            let (normalized, resolved_content_type) =
                normalize_manifest_bytes(&body, &final_url, Some(&content_type));
            body = process(normalized);
            content_type = resolved_content_type;
        }

        Ok(ManifestProxyResponse {
            body,
            content_type,
            status,
            headers: response_headers,
        })
    }
}

/// The default license behavior: merge headers and POST to the upstream URL.
struct DefaultLicenseForwarder<'a>(&'a SessionProxy);

impl DefaultLicenseForwarder<'_> {
    async fn post(
        &self,
        request: LicenseRequest,
        route: SdkLicenseRoute,
    ) -> ProxyResult<LicenseResponse> {
        use vibecast_sdk::{NetworkRequest, NetworkResource::License};
        let proxy = self.0;
        let failed =
            || vibecast_player_api::ProxyError::Upstream("license forwarding failed".into());
        // Route headers take precedence; add non-hop-by-hop request headers that
        // the route did not already set.
        let mut headers = route.headers;
        for (name, value) in &request.headers {
            if HOP_BY_HOP_REQUEST_HEADERS.contains(&name.as_str()) {
                continue;
            }
            if !headers.contains_key(name) {
                headers.append(name.clone(), value.clone());
            }
        }
        if let Ok(content_type) = HeaderValue::from_str(&request.content_type) {
            if !request.content_type.is_empty() {
                headers.insert(http::header::CONTENT_TYPE, content_type);
            }
        }

        let mut fetch = NetworkRequest {
            url: route.upstream_url,
            headers,
            content: Some(request.body),
            timeout: None,
        };
        if let Some(h) = proxy.network.filter(|h| h.license_request) {
            fetch = proxy
                .app
                .network_request(&proxy.ctx, h.id, License, fetch)
                .await
                .map_err(|_| failed())?;
        }
        // Never replay a receiver's binary POST or custom headers on a redirect.
        let client = if proxy
            .network
            .is_some_and(|h| h.license_request || h.license_response)
        {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .map_err(|_| failed())?
        } else {
            proxy.ctx.http.clone()
        };
        let mut post = client
            .post(fetch.url)
            .headers(fetch.headers)
            .body(fetch.content.ok_or_else(failed)?);
        if let Some(timeout) = fetch.timeout {
            post = post.timeout(timeout);
        }
        let mut response = post.send().await.map_err(|_| failed())?;
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_string();
        let body = if let Some(h) = proxy
            .network
            .filter(|h| h.license_response && response.status().is_success())
        {
            let data = crate::relay::callback_body(&mut response).await?;
            proxy
                .app
                .binary_response(&proxy.ctx, h.id, License, response.headers(), data)
                .await
                .map_err(|_| failed())?
        } else {
            response.bytes().await.map_err(|_| failed())?.to_vec()
        };
        Ok(LicenseResponse {
            body,
            content_type,
            status,
        })
    }
}

#[async_trait]
impl LicenseForwarder for DefaultLicenseForwarder<'_> {
    async fn forward(&self, request: LicenseRequest, route: SdkLicenseRoute) -> LicenseResponse {
        match self.post(request, route).await {
            Ok(response) => response,
            Err(_) => {
                tracing::warn!("license forward failed");
                LicenseResponse {
                    body: b"app license resolution failed".to_vec(),
                    content_type: "application/octet-stream".to_string(),
                    status: 502,
                }
            }
        }
    }
}

fn error_license(status: u16, message: &str) -> WireLicenseResponse {
    WireLicenseResponse {
        body: message.as_bytes().to_vec(),
        content_type: "application/octet-stream".to_string(),
        status,
    }
}

fn error_manifest(status: u16, message: &str) -> ManifestProxyResponse {
    ManifestProxyResponse {
        body: message.as_bytes().to_vec(),
        content_type: "text/plain".to_string(),
        status,
        headers: HeaderMap::new(),
    }
}

/// Convert an app's string-keyed header config into a validated [`HeaderMap`],
/// silently dropping any entries with invalid header names or values.
fn header_map(map: &HashMap<String, String>) -> HeaderMap {
    let mut headers = HeaderMap::with_capacity(map.len());
    for (name, value) in map {
        if let (Ok(name), Ok(value)) = (
            HeaderName::try_from(name.as_str()),
            HeaderValue::from_str(value),
        ) {
            headers.insert(name, value);
        }
    }
    headers
}

/// The manifest kind to proxy this stream as, or `None` when it is not a
/// manifest (a plain [`StreamSource::Url`] with an unknown kind — e.g. a
/// progressive MP4 — reaches the player directly). Inline manifests are always
/// proxied, classified by their `content_type`.
///
/// `collect_routes` and `rewrite_streams` must agree on this so the registered
/// routes and the rewritten URLs line up.
pub(crate) fn manifest_kind_for(stream: &PlaybackStream) -> Option<ManifestKind> {
    match &stream.source {
        StreamSource::Url(url) => {
            let kind = infer_manifest_kind(Some(&stream.content_type), url);
            (kind != ManifestKind::Unknown).then_some(kind)
        }
        StreamSource::InlineMedia(_) | StreamSource::Files(_) => None,
        StreamSource::InlineManifest(_) => {
            Some(infer_manifest_kind(Some(&stream.content_type), ""))
        }
    }
}

/// Collect proxy route maps from the resolved media streams.
pub(crate) fn collect_routes(
    media: &PlaybackMedia,
) -> (
    HashMap<RouteId, ManifestRoute>,
    HashMap<RouteId, LicenseRoute>,
) {
    let mut manifest_routes = HashMap::new();
    let mut license_routes = HashMap::new();
    for (index, stream) in media.streams.iter().enumerate() {
        {
            let kind = manifest_kind_for(stream).unwrap_or(ManifestKind::Unknown);
            let source = match &stream.source {
                StreamSource::Url(url) => ManifestSource::Upstream(url.clone()),
                StreamSource::Files(files) => ManifestSource::Files {
                    prefix: format!("{}/", uuid::Uuid::new_v4().simple()),
                    files: files.clone(),
                },
                StreamSource::InlineMedia(media) => ManifestSource::Media {
                    key: uuid::Uuid::new_v4().simple().to_string(),
                    body: media.0.clone(),
                },
                StreamSource::InlineManifest(body) => {
                    ManifestSource::Inline(body.clone().into_bytes())
                }
            };
            manifest_routes.insert(
                RouteId::manifest(index),
                ManifestRoute {
                    kind,
                    live: media.stream_type == vibecast_sdk::StreamType::Live,
                    content_type: stream.content_type.clone(),
                    source,
                    segment_query: stream.segment_query.clone(),
                    request_headers: header_map(&stream.request_headers),
                    children: Mutex::default(),
                },
            );
        }
        if let Some(drm) = &stream.drm {
            license_routes.insert(
                RouteId::license(index),
                LicenseRoute {
                    system: drm.system,
                    upstream_url: drm.license_url.clone(),
                    headers: header_map(&drm.headers),
                },
            );
        }
    }
    (manifest_routes, license_routes)
}

/// Rewrite stream URLs to point at the bridge proxy routes.
///
/// `media_session_id` is appended to each manifest proxy URL as a cache-buster
/// (`?v=...`). Without it, two LOADs against the same session produce identical
/// proxy URLs (`/manifest/{session}/m0.mpd`), and players (browser Shaka,
/// Kodi InputStream) serve the first stream's cached manifest for every
/// subsequent stream switch. Bumping the version per load makes each load a
/// distinct resource so the manifest is always re-fetched.
pub(crate) fn rewrite_streams(
    media: &mut PlaybackMedia,
    manifest_base: Option<&str>,
    license_base: Option<&str>,
    media_session_id: i64,
) {
    for (index, stream) in media.streams.iter_mut().enumerate() {
        if let (Some(kind), Some(base)) = (manifest_kind_for(stream), manifest_base) {
            // Some receivers declare the segment container rather than the
            // playlist MIME. The player is opening a normalized manifest.
            stream.content_type = default_manifest_content_type(kind).to_owned();
            stream.source = StreamSource::Url(format!(
                "{base}/{route}{}?v={media_session_id}",
                manifest_route_suffix(kind),
                route = RouteId::manifest(index),
            ));
        }
        if let Some(drm) = &mut stream.drm {
            if let Some(base) = license_base {
                drm.license_url = format!("{base}?route={}", RouteId::license(index));
                drm.headers = HashMap::new();
            }
        }
    }
}

/// Convert SDK media into the bridge's player wire payload.
pub(crate) fn to_payload(media: &PlaybackMedia) -> PlaybackMediaPayload {
    PlaybackMediaPayload {
        playback_rate: 1.0,
        gapless: false,
        preload_id: None,
        tracks: media.tracks.clone(),
        text_track_style: media.text_track_style.clone(),
        active_track_ids: None,
        load_id: None,
        streams: media
            .streams
            .iter()
            .map(|stream| PlaybackStreamPayload {
                receiver_buffered: matches!(
                    &stream.source,
                    StreamSource::Files(files) if files.0.buffered().is_some()
                ),
                eme: None,
                relay_url: None,
                // Proxied streams are rewritten to `Url` before this point; an
                // inline manifest that reached here unrewritten (no proxy base)
                // has no player-facing URL, so it is dropped to an empty string.
                url: match &stream.source {
                    StreamSource::Url(url) => url.clone(),
                    StreamSource::InlineManifest(_)
                    | StreamSource::InlineMedia(_)
                    | StreamSource::Files(_) => String::new(),
                },
                content_type: stream.content_type.clone(),
                drm: stream.drm.as_ref().map(|drm| DrmPayload {
                    system: match drm.system {
                        DrmSystem::Widevine => WireDrmSystem::Widevine,
                        DrmSystem::PlayReady => WireDrmSystem::PlayReady,
                        DrmSystem::ClearKey => WireDrmSystem::ClearKey,
                        DrmSystem::FairPlay => WireDrmSystem::FairPlay,
                    },
                    license_url: drm.license_url.clone(),
                    headers: drm.headers.clone(),
                }),
                headers: stream.request_headers.clone(),
            })
            .collect(),
        stream_type: media.stream_type,
        title: media.title.clone(),
        subtitle: media.subtitle.clone(),
        images: media.images.clone(),
        duration: media.duration,
        autoplay: media.autoplay,
        start_time: media.start_time,
        start_at_live_edge: media.start_at_live_edge,
        custom_data: media
            .custom_data
            .clone()
            .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new())),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn sliding_range_uses_only_known_expired_durations() {
        let playlist = |seq, child, segments: &[f64], done| {
            let mut body = format!("#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:{seq}\n");
            for (i, duration) in segments.iter().enumerate() {
                body.push_str(&format!("#EXTINF:{duration},\n{}.ts\n", seq + i));
            }
            if done {
                body.push_str("#EXT-X-ENDLIST\n");
            }
            hls_window(body.as_bytes(), child).unwrap()
        };
        let mut clock = Timeline::Empty;
        clock.observe(playlist(500usize, None, &[1.25, 2.5, 3.0], false));
        clock.observe(playlist(502, None, &[3.0, 4.0], false));
        clock.observe(playlist(500, None, &[1.25, 2.5, 3.0], false));
        let Timeline::Known(ref current) = clock else {
            panic!()
        };
        assert_eq!(current.range.start, 3.75);
        assert_eq!(current.range.end, 10.75);
        assert!(current.range.is_moving_window);
        clock.observe(playlist(503, None, &[4.0, 2.5], true));
        clock.observe(playlist(504, None, &[2.5, 3.0], false));
        let Timeline::Known(current) = clock else {
            panic!()
        };
        assert_eq!(current.range.start, 6.75);
        assert_eq!(current.range.end, 13.25);
        assert!(current.range.is_live_done);

        for (next, child) in [(505, None), (501, Some(1))] {
            let mut clock = Timeline::Empty;
            clock.observe(playlist(500, None, &[2.0, 2.0], false));
            clock.observe(playlist(next, child, &[2.0, 2.0], false));
            assert!(matches!(clock, Timeline::Unaligned));
        }
    }

    #[test]
    fn event_playlists_require_complete_segments() {
        let header = "#EXTM3U\n#EXT-X-PLAYLIST-TYPE:EVENT\n";
        let segments = "#EXTINF:1.25,Title\na.ts\n#EXTINF:2,\nb.ts\n";
        let parse = |text: String| super::hls_window(text.as_bytes(), None).map(|w| w.range);
        let range = parse(format!("{header}{segments}")).unwrap();
        assert_eq!(range.end, 3.25);
        assert!(!range.is_live_done);
        assert!(
            parse(format!("{header}{segments}#EXT-X-ENDLIST"))
                .unwrap()
                .is_live_done
        );
        assert!(parse(format!("#EXTM3U\n#EXT-X-PLAYLIST-TYPE:VOD\n{segments}")).is_none());
        assert!(parse(format!("{header}{segments}#EXTINF:3,")).is_none());
        assert!(parse(format!("{header}#EXTINF:NaN,\na.ts")).is_none());
    }

    use super::*;
    use std::path::PathBuf;
    use vibecast_player_api::ManifestHandler;
    use vibecast_sdk::{
        LoadRequest, MediaResolveError, NoopSenderChannel, ReceiverContext, StreamType,
    };

    /// A session whose media resolution the manifest proxy never invokes.
    struct UnreachableSession;

    #[async_trait]
    impl AppSession for UnreachableSession {
        async fn resolve_media(
            &self,
            _ctx: &AppContext,
            _request: &LoadRequest,
        ) -> Result<PlaybackMedia, MediaResolveError> {
            unreachable!("the manifest proxy never resolves media")
        }
    }

    fn test_context() -> AppContext {
        AppContext::new(
            "sess",
            "transport",
            "APP",
            reqwest::Client::new(),
            ReceiverContext::new("vibecast", "Model", "dev", PathBuf::new()),
            Arc::new(NoopSenderChannel),
        )
    }

    #[tokio::test]
    async fn license_proxy_transforms_success_only_and_does_not_replay_redirects() {
        use vibecast_sdk::{NetworkHooks, NetworkRequest, NetworkResource};
        use wiremock::{
            matchers::{body_bytes, header, method, path},
            Mock, MockServer, ResponseTemplate,
        };
        struct Fixture;
        #[async_trait]
        impl AppSession for Fixture {
            async fn resolve_media(
                &self,
                _: &AppContext,
                _: &LoadRequest,
            ) -> Result<PlaybackMedia, MediaResolveError> {
                unreachable!()
            }
            async fn network_request(
                &self,
                _: &AppContext,
                id: u64,
                kind: NetworkResource,
                mut request: NetworkRequest,
            ) -> Result<NetworkRequest, MediaResolveError> {
                assert!(id == 42 && kind == NetworkResource::License);
                request.content.as_mut().unwrap().reverse();
                request.headers.insert("x-test", "edited".parse().unwrap());
                request.url.push_str("/edited");
                Ok(request)
            }
            async fn binary_response(
                &self,
                _: &AppContext,
                id: u64,
                kind: NetworkResource,
                headers: &HeaderMap,
                mut data: Vec<u8>,
            ) -> Result<Vec<u8>, MediaResolveError> {
                assert!(id == 42 && kind == NetworkResource::License);
                assert_eq!(headers["x-response"], "ok");
                data.reverse();
                Ok(data)
            }
        }
        let server = MockServer::start().await;
        for status in [200, 403, 307] {
            let mut response = ResponseTemplate::new(status).set_body_bytes(vec![0, 255]);
            if status == 307 {
                response = response.insert_header("location", "/unexpected");
            }
            if status == 200 {
                response = response.insert_header("x-response", "ok");
            }
            Mock::given(method("POST"))
                .and(path(format!("/{status}/edited")))
                .and(header("x-test", "edited"))
                .and(body_bytes(vec![255, 0]))
                .respond_with(response)
                .expect(1)
                .mount(&server)
                .await;
            let id = RouteId::license(0);
            let route = LicenseRoute {
                system: DrmSystem::Widevine,
                upstream_url: format!("{}/{status}", server.uri()),
                headers: HeaderMap::new(),
            };
            let mut proxy = SessionProxy::new(
                Arc::new(Fixture),
                test_context(),
                HashMap::new(),
                HashMap::from([(id, route)]),
            );
            proxy.network = Some(NetworkHooks {
                id: 42,
                license_request: true,
                license_response: true,
                manifest_request: false,
                manifest_response: false,
                segment_request: false,
                segment_response: false,
                captions_request: false,
            });
            let out = proxy
                .handle_license(WireLicenseRequest {
                    route_id: Some(id),
                    body: vec![0, 255],
                    headers: HeaderMap::new(),
                    content_type: "application/octet-stream".into(),
                    session_id: "sess".into(),
                })
                .await
                .unwrap();
            assert_eq!(out.status, status);
            assert_eq!(out.body, if status == 200 { [255, 0] } else { [0, 255] });
        }
        assert_eq!(server.received_requests().await.unwrap().len(), 3);
    }

    fn inline_media() -> PlaybackMedia {
        PlaybackMedia::new(
            "sess",
            vec![PlaybackStream::inline_manifest(
                "<MPD>body</MPD>",
                "application/dash+xml",
            )],
            StreamType::Buffered,
        )
    }

    #[test]
    fn inline_stream_registers_inline_manifest_route() {
        let (manifest_routes, license_routes) = collect_routes(&inline_media());
        assert!(license_routes.is_empty());
        let route = manifest_routes
            .get(&RouteId::manifest(0))
            .expect("inline stream should register a manifest route");
        assert!(matches!(route.kind, ManifestKind::Dash));
        assert!(
            matches!(&route.source, ManifestSource::Inline(body) if body == b"<MPD>body</MPD>")
        );
    }

    #[test]
    fn rewrite_and_payload_expose_the_proxy_url_for_inline() {
        let mut media = inline_media();
        rewrite_streams(&mut media, Some("http://proxy/manifest/sess"), None, 7);
        assert_eq!(
            media.streams[0].source.as_url(),
            Some("http://proxy/manifest/sess/m0.mpd?v=7")
        );
        assert_eq!(
            to_payload(&media).streams[0].url,
            "http://proxy/manifest/sess/m0.mpd?v=7"
        );
    }

    #[test]
    fn proxied_dash_uses_manifest_mime_and_progressive_mp4_stays_direct() {
        let direct = "https://cdn.example/movie.mp4";
        let mut media = PlaybackMedia::new(
            "sess",
            vec![
                PlaybackStream::url("https://cdn.example/live.mpd?version=1", "video/mp4"),
                PlaybackStream::url(direct, "video/mp4"),
            ],
            StreamType::Live,
        );
        rewrite_streams(&mut media, Some("http://proxy/manifest/sess"), None, 1);
        assert_eq!(media.streams[0].content_type, "application/dash+xml");
        assert_eq!(media.streams[1].source.as_url(), Some(direct));
        assert_eq!(media.streams[1].content_type, "video/mp4");
    }

    #[test]
    fn stream_request_headers_reach_route_and_player_payload() {
        let mut media = PlaybackMedia::new(
            "sess",
            vec![
                PlaybackStream::url("https://cdn.example/stream.mpd", "application/dash+xml")
                    .with_request_header("User-Agent", "Agent/1"),
            ],
            StreamType::Live,
        );
        let (manifest_routes, _) = collect_routes(&media);
        assert_eq!(
            manifest_routes[&RouteId::manifest(0)].request_headers["user-agent"],
            "Agent/1"
        );
        rewrite_streams(&mut media, Some("http://proxy/manifest/sess"), None, 1);
        assert_eq!(
            to_payload(&media).streams[0].headers,
            HashMap::from([("User-Agent".to_string(), "Agent/1".to_string())])
        );
    }

    #[tokio::test]
    async fn upstream_manifest_fetch_uses_app_request_headers_over_the_players() {
        use wiremock::matchers::{header, method};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(header("user-agent", "Agent/1"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/dash+xml")
                    .set_body_string("<MPD/>"),
            )
            .expect(1)
            .mount(&server)
            .await;

        let media = PlaybackMedia::new(
            "sess",
            vec![PlaybackStream::url(
                format!("{}/stream.mpd", server.uri()),
                "application/dash+xml",
            )
            .with_request_header("User-Agent", "Agent/1")],
            StreamType::Live,
        );
        let (manifest_routes, _) = collect_routes(&media);
        let proxy = SessionProxy::new(
            Arc::new(UnreachableSession),
            test_context(),
            manifest_routes,
            HashMap::new(),
        );
        let mut player_headers = HeaderMap::new();
        player_headers.insert(
            http::header::USER_AGENT,
            HeaderValue::from_static("Kodi/21"),
        );

        let response = proxy
            .handle_manifest(ManifestProxyRequest {
                relay: false,
                session_id: "sess".into(),
                route_id: RouteId::manifest(0),
                method: http::Method::GET,
                headers: player_headers,
                child: None,
            })
            .await
            .unwrap();
        assert_eq!(response.status, 200);
    }

    #[tokio::test]
    async fn hls_segment_query_reaches_child_playlist_segments() {
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/master.m3u8"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nvideo/hi.m3u8\n\
                     #EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"cc\",URI=\"cc.m3u8\"\n",
            ))
            .mount(&server)
            .await;
        Mock::given(path("/cc.m3u8"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                "#EXTM3U\n#EXT-X-PLAYLIST-TYPE:EVENT\n#EXTINF:8,\ns.vtt\n#EXT-X-ENDLIST\n",
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/video/hi.m3u8"))
            .and(query_param("t", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                "#EXTM3U\n#EXT-X-PLAYLIST-TYPE:EVENT\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://key\"\n\
                 #EXTINF:4.0,\ns1.m4s\n",
            ))
            .expect(1)
            .mount(&server)
            .await;

        let media = PlaybackMedia::new(
            "sess",
            vec![PlaybackStream::url(
                format!("{}/master.m3u8", server.uri()),
                "application/vnd.apple.mpegurl",
            )
            .with_segment_query("t=1")],
            StreamType::Live,
        );
        let (manifest_routes, _) = collect_routes(&media);
        let proxy = SessionProxy::new(
            Arc::new(UnreachableSession),
            test_context(),
            manifest_routes,
            HashMap::new(),
        );
        let request = |child| ManifestProxyRequest {
            relay: false,
            session_id: "sess".into(),
            route_id: RouteId::manifest(0),
            method: http::Method::GET,
            headers: HeaderMap::new(),
            child,
        };

        let master = proxy.handle_manifest(request(None)).await.unwrap();
        let master = String::from_utf8(master.body).unwrap();
        assert!(master.contains("\nm0.m3u8?child=0\n"), "{master}");

        let child = proxy.handle_manifest(request(Some(0))).await.unwrap();
        let child = String::from_utf8(child.body).unwrap();
        assert!(
            child.contains(&format!("{}/video/s1.m4s?t=1\n", server.uri())),
            "{child}"
        );
        assert!(child.contains(r#"URI="skd://key""#), "{child}");

        let window = proxy.hls_range().unwrap();
        assert_eq!(window.end, 4.0);
        let captions = proxy.handle_manifest(request(Some(1))).await.unwrap();
        assert_eq!(captions.status, 200);
        let window = proxy.hls_range().unwrap();
        assert!(!window.is_live_done);
        assert_eq!(window.end, 4.0);

        let unknown = proxy.handle_manifest(request(Some(9))).await.unwrap();
        assert_eq!(unknown.status, 404);
    }

    #[tokio::test]
    async fn redirected_hls_relays_relative_segments_without_forwarding_credentials() {
        use futures_util::TryStreamExt;
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let origin = MockServer::start().await;
        let cdn = MockServer::start().await;
        Mock::given(path("/master.m3u8"))
            .and(header("x-fixture-token", "private"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", format!("{}/live/master.m3u8", cdn.uri())),
            )
            .mount(&origin)
            .await;
        Mock::given(path("/live/master.m3u8"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nchild.m3u8\n"),
            )
            .mount(&cdn)
            .await;
        Mock::given(path("/live/child.m3u8"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string("#EXTM3U\n#EXTINF:4.0,\npart.aac\n"),
            )
            .mount(&cdn)
            .await;
        Mock::given(path("/live/part.aac"))
            .and(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![1, 2, 3]))
            .mount(&cdn)
            .await;
        let media = PlaybackMedia::new(
            "sess",
            vec![PlaybackStream::url(
                format!("{}/master.m3u8", origin.uri()),
                "application/vnd.apple.mpegurl",
            )
            .with_request_header("x-fixture-token", "private")],
            StreamType::Live,
        );
        let (routes, licenses) = collect_routes(&media);
        let proxy = SessionProxy::new(
            Arc::new(UnreachableSession),
            test_context(),
            routes,
            licenses,
        );
        let request = |child| {
            let mut headers = HeaderMap::new();
            headers.insert("cookie", HeaderValue::from_static("player=test"));
            ManifestProxyRequest {
                relay: true,
                session_id: "sess".into(),
                route_id: RouteId::manifest(0),
                method: http::Method::GET,
                headers,
                child,
            }
        };
        let master = proxy.handle_manifest(request(None)).await.unwrap();
        assert!(String::from_utf8(master.body)
            .unwrap()
            .contains("m0.relay.m3u8?child=0"));
        let child = proxy.handle_manifest(request(Some(0))).await.unwrap();
        let body = String::from_utf8(child.body).unwrap();
        let resource = body.lines().last().unwrap().strip_prefix("media/").unwrap();
        let segment = proxy
            .stream(resource, http::Method::GET, HeaderMap::new())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            &segment.into_body().try_next().await.unwrap().unwrap()[..],
            &[1, 2, 3]
        );
        for req in cdn.received_requests().await.unwrap() {
            assert!(!req.headers.contains_key("x-fixture-token"));
            assert!(!req.headers.contains_key("cookie"));
        }
    }

    #[tokio::test]
    async fn inline_manifest_segments_get_the_segment_query() {
        let media = PlaybackMedia::new(
            "sess",
            vec![PlaybackStream::inline_manifest(
                "<MPD><SegmentTemplate media=\"https://cdn.example/$Number$.m4s\"/></MPD>",
                "application/dash+xml",
            )
            .with_segment_query("t=1")],
            StreamType::Live,
        );
        let (manifest_routes, _) = collect_routes(&media);
        let proxy = SessionProxy::new(
            Arc::new(UnreachableSession),
            test_context(),
            manifest_routes,
            HashMap::new(),
        );
        let response = proxy
            .handle_manifest(ManifestProxyRequest {
                relay: false,
                session_id: "sess".into(),
                route_id: RouteId::manifest(0),
                method: http::Method::GET,
                headers: HeaderMap::new(),
                child: None,
            })
            .await
            .unwrap();
        let body = String::from_utf8(response.body).unwrap();
        assert!(body.contains("$Number$.m4s?t=1"), "{body}");
    }

    #[tokio::test]
    async fn handle_manifest_serves_inline_body_without_upstream_fetch() {
        let ctx = test_context();
        let mut manifest_routes = HashMap::new();
        manifest_routes.insert(
            RouteId::manifest(0),
            ManifestRoute {
                kind: ManifestKind::Dash,
                live: false,
                content_type: "application/dash+xml".to_string(),
                source: ManifestSource::Inline(b"<MPD>inline</MPD>".to_vec()),
                segment_query: None,
                request_headers: HeaderMap::new(),
                children: Mutex::default(),
            },
        );
        let proxy = SessionProxy::new(
            Arc::new(UnreachableSession),
            ctx,
            manifest_routes,
            HashMap::new(),
        );

        let get = proxy
            .handle_manifest(ManifestProxyRequest {
                relay: false,
                session_id: "sess".into(),
                route_id: RouteId::manifest(0),
                method: http::Method::GET,
                headers: HeaderMap::new(),
                child: None,
            })
            .await
            .unwrap();
        assert_eq!(get.status, 200);
        assert_eq!(get.content_type, "application/dash+xml");
        assert_eq!(get.body, b"<MPD>inline</MPD>");

        let head = proxy
            .handle_manifest(ManifestProxyRequest {
                relay: false,
                session_id: "sess".into(),
                route_id: RouteId::manifest(0),
                method: http::Method::HEAD,
                headers: HeaderMap::new(),
                child: None,
            })
            .await
            .unwrap();
        assert!(head.body.is_empty());
        assert_eq!(head.content_type, "application/dash+xml");
    }
}
