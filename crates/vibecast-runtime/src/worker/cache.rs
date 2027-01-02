//! Per-document caches. Scripts and binary media have separate budgets.
use http_cache_semantics::{CacheOptions, CachePolicy};
use reqwest::{header, Response};
use std::collections::HashMap;
use std::time::{Instant, SystemTime};
use url::Url;

#[derive(Default)]
pub(super) struct Cache<T> {
    entries: HashMap<Url, (Instant, usize, T)>,
    pub(super) generation: u64,
}

impl<T: Clone> Cache<T> {
    pub(super) fn get(&self, url: &Url) -> Option<T> {
        let (until, _, value) = self.entries.get(url)?;
        (*until > Instant::now()).then(|| value.clone())
    }

    pub(super) fn invalidate(&mut self, url: &Url) {
        self.entries.remove(url);
        // An older GET can finish after a POST or reload.
        self.generation += 1;
    }

    pub(super) fn store(&mut self, url: Url, until: Instant, size: usize, value: T) {
        let now = Instant::now();
        self.entries.retain(|_, (expiry, _, _)| *expiry > now);
        let used: usize = self.entries.values().map(|(_, size, _)| size).sum();
        let size = url.as_str().len() + size;
        if until > now && self.entries.len() < 32 && used + size <= 4 * 1024 * 1024 {
            self.entries.insert(url, (until, size, value));
        }
    }
}

// Only for GETs with fixed headers. Skip representations that depend
// on request headers or require cookie processing or revalidation.
pub(super) fn expiry(response: &Response) -> Option<Instant> {
    let headers = response.headers();
    if response.status() != http::StatusCode::OK
        || headers.contains_key(header::VARY)
        || headers.contains_key(header::SET_COOKIE)
    {
        return None;
    }
    let request = http::Request::get(response.url().as_str()).body(()).ok()?;
    let mut reply = http::Response::new(());
    *reply.headers_mut() = headers.clone();
    let options = CacheOptions {
        shared: false,
        ..Default::default()
    };
    let now = SystemTime::now();
    let policy = CachePolicy::new_options(&request, &reply, now, options);
    let ttl = policy.time_to_live(now);
    if ttl.is_zero() {
        return None;
    }
    Instant::now().checked_add(ttl)
}

// Avoid caching live manifests, app state and opaque license exchanges.
// Unknown lengths can be unbounded streams, even for audio and video.
pub(super) fn media_expiry(response: &Response, limit: usize) -> Option<Instant> {
    let mime = response
        .headers()
        .get(header::CONTENT_TYPE)?
        .to_str()
        .ok()?
        .split(';')
        .next()?
        .trim()
        .to_ascii_lowercase();
    if !matches!(
        mime.as_str(),
        "video/mp4"
            | "audio/mp4"
            | "video/webm"
            | "audio/webm"
            | "audio/mpeg"
            | "audio/aac"
            | "application/mp4"
    ) || response.headers().contains_key(header::CONTENT_RANGE)
        || response.content_length()? > limit as u64
    {
        return None;
    }
    expiry(response)
}
