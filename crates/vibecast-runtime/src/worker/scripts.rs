//! Private to one document. Cache source bytes, never evaluated globals.
use http_cache_semantics::{CacheOptions, CachePolicy};
use reqwest::{header, Response};
use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{Instant, SystemTime};
use url::Url;

#[derive(Default)]
pub(super) struct Cache(RefCell<HashMap<Url, (Instant, String)>>);

impl Cache {
    pub(super) fn get(&self, url: &Url) -> Option<String> {
        let entries = self.0.borrow();
        let (until, script) = entries.get(url)?;
        (*until > Instant::now()).then(|| script.clone())
    }

    pub(super) fn store(&self, url: Url, until: Instant, script: &str) {
        let mut entries = self.0.borrow_mut();
        let now = Instant::now();
        entries.retain(|_, (expiry, _)| *expiry > now);
        let used: usize = entries
            .iter()
            .map(|(key, (_, body))| key.as_str().len() + body.len())
            .sum();
        if until > now
            && entries.len() < 32
            && used + url.as_str().len() + script.len() <= 4 * 1024 * 1024
        {
            entries.insert(url, (until, script.to_owned()));
        }
    }
}

// Script requests are GETs with fixed document headers. Skip representations
// that depend on request headers or require cookie processing or revalidation.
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
    Instant::now().checked_add(policy.time_to_live(now))
}
