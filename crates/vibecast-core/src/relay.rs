//! Per-load targets. Players supply only an opaque ID and DASH substitutions.
use crate::proxy::ManifestRoute;
use futures_util::{StreamExt, TryStreamExt};
use http::{header, HeaderMap, Method};
use regex::Regex;
use reqwest::Client;
use std::collections::{HashMap, VecDeque};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::Duration;
use url::Url;
use vibecast_sdk::{AppContext, AppSession, NetworkHooks, NetworkRequest, NetworkResource};
type Callbacks<'a> = (&'a dyn AppSession, &'a AppContext, NetworkHooks);
use vibecast_player_api::{proxy::MediaResponse, ProxyError, ProxyResult};

static FIELD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\$(Number|Time|Bandwidth|RepresentationID)(%0?[0-9]+d)?\$").unwrap()
});

#[derive(Default)]
pub(crate) struct Relay {
    targets: Mutex<Targets>,
    client: OnceLock<Client>,
}

#[derive(Default)]
struct Targets {
    by_id: HashMap<String, Target>,
    by_url: HashMap<String, String>,
    order: VecDeque<String>,
}

impl Targets {
    fn insert(&mut self, raw: &str, headers: HeaderMap, kind: NetworkResource) -> String {
        if let Some(id) = self.by_url.get(raw) {
            if self.by_id[id].headers == headers && self.by_id[id].kind == kind {
                return id.clone();
            }
        }
        // Retire one old live playlist entry at a time. Never invalidate the
        // entire playing window on a refresh.
        if self.order.len() >= 8192 {
            let oldest = self.order.pop_front().unwrap();
            let expired = self.by_id.remove(&oldest).unwrap();
            if self.by_url.get(&expired.url) == Some(&oldest) {
                self.by_url.remove(&expired.url);
            }
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        self.order.push_back(id.clone());
        self.by_url.insert(raw.into(), id.clone());
        self.by_id.insert(
            id.clone(),
            Target {
                url: raw.into(),
                kind,
                headers,
            },
        );
        id
    }
}

#[derive(Clone)]
struct Target {
    kind: NetworkResource,
    url: String,
    headers: HeaderMap,
}

impl Target {
    fn expand(&self, fields: &str) -> Option<Url> {
        let mut parts = fields.split('/').filter(|s| !s.is_empty());
        let mut result = String::new();
        let mut last = 0;
        for field in FIELD.find_iter(&self.url) {
            let part = parts.next()?;
            if part.len() > 128
                || part == "."
                || part == ".."
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            {
                return None;
            }
            result.push_str(&self.url[last..field.start()]);
            result.push_str(part);
            last = field.end();
        }
        if parts.next().is_some() {
            return None;
        }
        result.push_str(&self.url[last..]);
        let url = Url::parse(&result).ok()?;
        (url.origin() == Url::parse(&self.url).ok()?.origin()).then_some(url)
    }
}

pub(crate) async fn callback_body(response: &mut reqwest::Response) -> ProxyResult<Vec<u8>> {
    let mut input = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| ProxyError::Upstream("media read failed".into()))?
    {
        if input.len() + chunk.len() > 16 * 1024 * 1024 {
            return Err(ProxyError::Upstream("callback body too large".into()));
        }
        input.extend_from_slice(&chunk);
    }
    Ok(input)
}

impl Relay {
    pub fn register_public(&self, raw: &str) -> Option<String> {
        let url = Url::parse(raw).ok()?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return None;
        }
        let key =
            self.targets
                .lock()
                .unwrap()
                .insert(raw, HeaderMap::new(), NetworkResource::Captions);
        Some(format!("media/{key}"))
    }

    pub fn register(&self, raw: &str, route: &ManifestRoute) -> String {
        let Ok(url) = Url::parse(raw) else {
            return raw.to_owned();
        };
        if !matches!(url.scheme(), "http" | "https") {
            return raw.to_owned();
        }
        let key = self.targets.lock().unwrap().insert(
            raw,
            route.headers_for(&url),
            NetworkResource::Segment,
        );
        // Resolve against the player's bridge address, including remote Kodi.
        let mut path = format!("media/{key}");
        for field in FIELD.find_iter(raw) {
            path.push('/');
            path.push_str(field.as_str());
        }
        path
    }

    /// One cookie-free client per load. Strip provider headers on a CDN hop,
    /// including custom authentication fields unknown to reqwest.
    pub(crate) async fn fetch(
        &self,
        method: Method,
        mut url: Url,
        mut upstream: HeaderMap,
        timeout: Option<Duration>,
    ) -> ProxyResult<reqwest::Response> {
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(ProxyError::Upstream("invalid media URL".into()));
        }
        let fail = || ProxyError::Upstream("media transfer failed".into());
        if self.client.get().is_none() {
            let client = Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(8))
                .read_timeout(Duration::from_secs(30))
                .build()
                .map_err(|_| fail())?;
            let _ = self.client.set(client);
        }
        let client = self.client.get().unwrap();
        let mut redirects = 0;
        loop {
            let mut request = client
                .request(method.clone(), url.clone())
                .headers(upstream.clone());
            if let Some(timeout) = timeout {
                request = request.timeout(timeout);
            }
            let response = request.send().await.map_err(|_| fail())?;
            if !response.status().is_redirection() {
                return Ok(response);
            }
            redirects += 1;
            let next = response
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| url.join(v).ok())
                .ok_or_else(fail)?;
            if redirects > 4
                || !matches!(next.scheme(), "http" | "https")
                || (url.scheme() == "https" && next.scheme() == "http")
                || !next.username().is_empty()
                || next.password().is_some()
            {
                return Err(fail());
            }
            if next.origin() != url.origin() {
                let mut safe = HeaderMap::new();
                for name in [header::RANGE, header::IF_RANGE, header::USER_AGENT] {
                    if let Some(value) = upstream.get(&name) {
                        safe.insert(name, value.clone());
                    }
                }
                upstream = safe;
            }
            url = next;
        }
    }

    pub async fn get(
        &self,
        resource: &str,
        method: Method,
        headers: HeaderMap,
        callbacks: Option<Callbacks<'_>>,
    ) -> ProxyResult<Option<MediaResponse>> {
        let (key, fields) = resource.split_once('/').unwrap_or((resource, ""));
        let Some(target) = self.targets.lock().unwrap().by_id.get(key).cloned() else {
            return Ok(None);
        };
        let Some(url) = target.expand(fields) else {
            return Ok(None);
        };
        let mut upstream = target.headers;
        for name in [header::RANGE, header::IF_RANGE] {
            if let Some(value) = headers.get(&name) {
                upstream.insert(name, value.clone());
            }
        }
        upstream.insert(
            header::ACCEPT_ENCODING,
            http::HeaderValue::from_static("identity"),
        );
        let mut request = NetworkRequest {
            url: url.into(),
            headers: upstream,
            timeout: None,
            content: None,
        };
        if let Some((app, ctx, hooks)) = callbacks.filter(|(_, _, h)| match target.kind {
            NetworkResource::Segment => h.segment_request,
            NetworkResource::Captions => h.captions_request,
            NetworkResource::Manifest | NetworkResource::License => false,
        }) {
            request = app
                .network_request(ctx, hooks.id, target.kind, request)
                .await
                .map_err(|_| ProxyError::Upstream("media request callback failed".into()))?;
        }
        let transform = callbacks.filter(|(_, _, h)| {
            h.segment_response && target.kind == NetworkResource::Segment && method != Method::HEAD
        });
        let url = Url::parse(&request.url)
            .map_err(|_| ProxyError::Upstream("invalid media URL".into()))?;
        let mut response = self
            .fetch(method, url, request.headers, request.timeout)
            .await?;
        let transform = transform.filter(|_| response.status().is_success());
        let mut out = http::Response::builder()
            .status(response.status())
            .header(header::CACHE_CONTROL, "no-store")
            .header("x-content-type-options", "nosniff")
            .header("content-security-policy", "sandbox; default-src 'none'");
        for name in [
            header::CONTENT_TYPE,
            header::CONTENT_LENGTH,
            header::CONTENT_RANGE,
            header::ACCEPT_RANGES,
            header::ETAG,
            header::LAST_MODIFIED,
        ] {
            if transform.is_some()
                && matches!(
                    name,
                    header::CONTENT_LENGTH | header::ETAG | header::LAST_MODIFIED
                )
            {
                continue;
            }
            if let Some(value) = response.headers().get(&name) {
                out = out.header(name, value);
            }
        }
        let body = if let Some((app, ctx, hooks)) = transform {
            let input = callback_body(&mut response).await?;
            let len = input.len();
            let data = app
                .binary_response(ctx, hooks.id, target.kind, response.headers(), input)
                .await
                .map_err(|_| ProxyError::Upstream("segment callback failed".into()))?;
            if data.len() != len && response.status() == http::StatusCode::PARTIAL_CONTENT {
                return Err(ProxyError::Upstream("segment changed range length".into()));
            }
            out = out.header(header::CONTENT_LENGTH, data.len());
            futures_util::stream::once(async move { Ok(data.into()) }).boxed()
        } else {
            response
                .bytes_stream()
                .map_err(|_| std::io::Error::other("media read failed"))
                .boxed()
        };
        let out: MediaResponse = out
            .body(body)
            .map_err(|_| ProxyError::Internal("invalid media response".into()))?;
        Ok(Some(out))
    }
}

pub(crate) fn inline(
    body: &bytes::Bytes,
    mime: &str,
    method: Method,
    headers: HeaderMap,
) -> ProxyResult<MediaResponse> {
    let size = body.len();
    let mime = mime.split(';').next().unwrap_or("").trim();
    let mime = if mime.starts_with("audio/")
        || mime.starts_with("video/")
        || mime == "application/vnd.apple.mpegurl"
        || mime == "application/dash+xml"
    {
        mime
    } else {
        "application/octet-stream"
    };
    let mut out = http::Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::ACCEPT_RANGES, "bytes");
    let range = match headers
        .get(header::RANGE)
        .filter(|_| method == Method::GET && !headers.contains_key(header::IF_RANGE))
    {
        None => 0..size,
        Some(value) => match value
            .to_str()
            .ok()
            .and_then(|v| vibecast_sdk::InlineMedia::byte_range(v, size))
        {
            Some(range) => {
                out = out.status(206).header(
                    header::CONTENT_RANGE,
                    format!("bytes {}-{}/{size}", range.start, range.end - 1),
                );
                range
            }
            None => {
                out = out
                    .status(416)
                    .header(header::CONTENT_RANGE, format!("bytes */{size}"));
                0..0
            }
        },
    };
    let stream = if method == Method::HEAD || range.is_empty() {
        futures_util::stream::empty().boxed()
    } else {
        futures_util::stream::iter([Ok(body.slice(range.clone()))]).boxed()
    };
    out.header(header::CONTENT_LENGTH, range.len())
        .body(stream)
        .map_err(|_| ProxyError::Internal("invalid media response".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::collect_routes;
    use vibecast_sdk::{PlaybackMedia, PlaybackStream, StreamType};
    use wiremock::{
        matchers::{header, method, path},
        Mock, MockServer, ResponseTemplate,
    };

    #[tokio::test]
    async fn relay_scopes_targets_preserves_ranges_and_rejects_unregistered_paths() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/a/00007.m4s"))
            .and(header("range", "bytes=1-3"))
            .and(header("user-agent", "fixture"))
            .respond_with(
                ResponseTemplate::new(206)
                    .insert_header("content-range", "bytes 1-3/8")
                    .set_body_bytes(b"abc".to_vec()),
            )
            .expect(1)
            .mount(&server)
            .await;
        let media = PlaybackMedia::new(
            "x",
            vec![PlaybackStream::url(
                format!("{}/video.mpd", server.uri()),
                "application/dash+xml",
            )
            .with_request_header("User-Agent", "fixture")],
            StreamType::Buffered,
        );
        let (routes, _) = collect_routes(&media);
        let relay = Relay::default();
        let uri = relay.register(
            &format!("{}/$RepresentationID$/$Number%05d$.m4s", server.uri()),
            routes.values().next().unwrap(),
        );
        let target = uri.strip_prefix("media/").unwrap();
        assert!(target.ends_with("/$RepresentationID$/$Number%05d$"));
        let key = target.split('/').next().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(header::RANGE, "bytes=1-3".parse().unwrap());
        let res = relay
            .get(&format!("{key}/a/00007"), Method::GET, headers, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(res.status(), 206);
        assert_eq!(res.headers()[header::CONTENT_RANGE], "bytes 1-3/8");
        assert_eq!(
            &res.into_body().try_next().await.unwrap().unwrap()[..],
            b"abc"
        );
        for bad in [
            "unknown".to_string(),
            format!("{key}/../7"),
            format!("{key}/a/7/more"),
            format!("{key}/a"),
        ] {
            assert!(relay
                .get(&bad, Method::GET, HeaderMap::new(), None)
                .await
                .unwrap()
                .is_none());
        }
    }
}
