//! XHR runs off the JS thread. A response can stay open while
//! senders issue commands. Binary chunks travel separately from JSON.
use super::{cache, media_url, Error, Host, Result, MAX};
use reqwest::{cookie::CookieStore, header, ResponseBuilderExt};
use serde_json::json;
use std::{cell::RefCell, collections::HashMap, sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, watch, Mutex, Semaphore},
    task::JoinHandle,
};

type Event = (u32, String, Option<bytes::Bytes>, bool);
const BINARY_LIMIT: usize = 16 * 1024 * 1024;

const CACHE_ITEM_LIMIT: usize = 512 * 1024;
type MediaCache = Mutex<cache::Cache<http::Response<bytes::Bytes>>>;

struct Pending {
    task: JoinHandle<()>,
    fill: Option<(url::Url, watch::Receiver<()>)>,
}

pub(super) struct Requests {
    media: Arc<MediaCache>,
    network: Arc<Semaphore>,
    slots: Arc<Semaphore>,
    pending: RefCell<HashMap<u32, Pending>>,
    tx: mpsc::Sender<Event>,
    rx: Mutex<mpsc::Receiver<Event>>,
}

impl Default for Requests {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel(16);
        Self {
            media: Default::default(),
            network: Arc::new(Semaphore::new(32)),
            slots: Arc::new(Semaphore::new(8)),
            pending: RefCell::default(),
            tx,
            rx: Mutex::new(rx),
        }
    }
}

impl Drop for Requests {
    fn drop(&mut self) {
        for (_, pending) in self.pending.get_mut().drain() {
            pending.task.abort();
        }
    }
}

impl Requests {
    pub(super) fn abort(&self, id: u32) {
        if let Some(pending) = self.pending.borrow_mut().remove(&id) {
            pending.task.abort();
        }
    }

    pub(super) fn active(&self) -> bool {
        !self.pending.borrow().is_empty()
    }

    pub(super) async fn next(&self) -> (String, Option<bytes::Bytes>) {
        loop {
            let (id, event, bytes, done) =
                self.rx.lock().await.recv().await.expect("host owns sender");
            if self.pending.borrow().contains_key(&id) {
                if done {
                    self.pending.borrow_mut().remove(&id);
                }
                return (event, bytes);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn start(
        &self,
        host: &Host,
        id: u32,
        raw: &str,
        fields: &str,
        body: Option<Vec<u8>>,
        mode: &str,
        binary: bool,
        redirect: &str,
        cache_mode: &str,
    ) -> Result<()> {
        let mut url = media_url(raw).ok_or(Error::Invalid)?;
        url.set_fragment(None);

        if host.expired()
            || self.pending.borrow().len() >= 64
            || self.pending.borrow().contains_key(&id)
            || fields.len() > 8192
        {
            return Err(Error::Limit);
        }
        if body.as_ref().is_some_and(|s| s.len() > 256 * 1024) {
            return Err(Error::Limit);
        }
        let mut headers = super::request_headers(fields)?;
        let mut body = body;
        if !matches!(mode, "include" | "omit" | "same-origin")
            || !matches!(redirect, "follow" | "manual" | "error")
        {
            return Err(Error::Invalid);
        }
        let include = mode == "include";
        let same_origin = mode == "same-origin";
        let follow = redirect == "follow";
        let manual = redirect == "manual";
        let cookies = host.cookies.clone();
        let budget = host.requests.borrow().clone();
        let client = host.client.clone();
        let page = host.page.origin();
        let mut origin = page.ascii_serialization();
        let tx = self.tx.clone();
        let slots = self.slots.clone();
        let media = self.media.clone();
        let use_cache = matches!(cache_mode, "default" | "force-cache" | "only-if-cached");
        let eligible = use_cache
            && binary
            && body.is_none()
            && headers.is_empty()
            && url.origin() == page
            && (mode == "omit" || cookies.cookies(&url).is_none());
        let network = self.network.clone();
        let require_hit = cache_mode == "only-if-cached";
        let wait = if eligible && !require_hit {
            self.pending
                .borrow()
                .values()
                .filter_map(|p| p.fill.as_ref())
                .find(|(key, rx)| *key == url && rx.has_changed().is_ok())
                .map(|(_, rx)| rx.clone())
        } else {
            None
        };
        // Readers waiting for the same cache entry need no network slot.
        // On a miss they must acquire one like any independent request.
        let reservation = if wait.is_none() && !require_hit {
            network.clone().try_acquire_owned().ok()
        } else {
            None
        };
        if !eligible && !require_hit && reservation.is_none() {
            return Err(Error::Limit);
        }
        let (notify, fill) = if eligible && reservation.is_some() {
            let (tx, rx) = watch::channel(());
            (Some(tx), Some((url.clone(), rx)))
        } else {
            (None, None)
        };
        let reload = matches!(cache_mode, "reload" | "no-cache");
        let task = host.handle.spawn(async move {
            let result = async {
                // Dropping the sender on completion or cancellation wakes all
                // readers. Bound the wait for streams that never finish.
                let _notify = notify;
                let mut reservation = reservation;
                if let Some(mut rx) = wait {
                    let _ = tokio::time::timeout(Duration::from_millis(250), rx.changed()).await;
                }
                // Queue bursts behind active transfers. Aborting the task also
                // cancels a queued acquisition or releases its in-flight slot.
                let _permit = slots.acquire().await.map_err(|_| Error::Closed)?;
                let mut cross = false;
                for hop in 0..=20 {
                    cross |= url.origin() != page;
                    let jar = (include || (!cross && same_origin)).then_some(&cookies);
                    let cookie = jar.and_then(|j| j.cookies(&url));
                    let mut store = None;
                    if hop == 0
                        && !cross
                        && binary
                        && body.is_none()
                        && cookie.is_none()
                        && headers.is_empty()
                        && (use_cache || reload)
                    {
                        let mut entries = media.lock().await;
                        if reload {
                            entries.invalidate(&url);
                        } else if let Some(response) = entries.get(&url) {
                            drop(entries);
                            return read(response.into(), id, binary, None, false, &tx, None).await;
                        }
                        store = Some((&*media, entries.generation));
                    }
                    if require_hit {
                        return Err(Error::Fetch);
                    }
                    if reservation.is_none() {
                        reservation = Some(
                            network
                                .clone()
                                .try_acquire_owned()
                                .map_err(|_| Error::Limit)?,
                        );
                    }
                    let preflight = cross && headers.keys().any(|k| k != header::RANGE);
                    super::charge(&budget, if preflight { 2 } else { 1 })?;
                    if preflight {
                        super::preflight(
                            &client,
                            &url,
                            &origin,
                            &headers,
                            jar.is_some(),
                            if body.is_some() { "POST" } else { "GET" },
                        )
                        .await?;
                    }
                    let mut request = if let Some(bytes) = &body {
                        client
                            .post(url.clone())
                            .header(header::ORIGIN, &origin)
                            .body(bytes.clone())
                    } else if cross {
                        client.get(url.clone()).header(header::ORIGIN, &origin)
                    } else {
                        client.get(url.clone())
                    };
                    if let Some(value) = cookie {
                        request = request.header(header::COOKIE, value);
                    }
                    let response = request
                        .headers(headers.clone())
                        .timeout(Duration::from_secs(65))
                        .send()
                        .await
                        .map_err(|_| Error::Fetch)?;
                    if cross {
                        super::check_origin(response.headers(), &origin, jar.is_some())?;
                    }
                    if let Some(jar) = jar {
                        jar.set_cookies(
                            &mut response.headers().get_all(header::SET_COOKIE).iter(),
                            &url,
                        );
                    }
                    let status = response.status().as_u16();
                    if body.is_some() && status < 400 {
                        media.lock().await.invalidate(&url);
                    }
                    if matches!(status, 301 | 302 | 303 | 307 | 308) {
                        if manual {
                            let event = json!({"type":"xhr","id":id,"status":0,"url":url.as_str()});
                            return tx
                                .send((id, event.to_string(), None, false))
                                .await
                                .map_err(|_| Error::Closed);
                        }
                        if !follow {
                            return Err(Error::Fetch);
                        }
                        if let Some(location) = response.headers().get(header::LOCATION) {
                            if hop == 20 {
                                return Err(Error::Limit);
                            }
                            let target = url
                                .join(location.to_str().map_err(|_| Error::Invalid)?)
                                .map_err(|_| Error::Invalid)?;
                            let mut next = media_url(target.as_str()).ok_or(Error::Invalid)?;
                            next.set_fragment(None);
                            if url.scheme() == "https" && next.scheme() != "https" {
                                return Err(Error::Fetch);
                            }
                            // After a foreign origin redirects across origins, Fetch
                            // serializes the request origin as null for all later hops.
                            if url.origin() != next.origin() {
                                headers.remove(header::AUTHORIZATION);
                                if url.origin() != page {
                                    origin = "null".to_owned();
                                }
                            }
                            if matches!(status, 301..=303) && body.take().is_some() {
                                headers.remove(header::CONTENT_TYPE);
                            }
                            url = next;
                            continue;
                        }
                    }
                    return read(
                        response,
                        id,
                        binary,
                        cross.then_some(jar.is_some()),
                        hop != 0,
                        &tx,
                        store,
                    )
                    .await;
                }
                Err(Error::Limit)
            };
            let result = tokio::time::timeout(Duration::from_secs(65), result).await;
            let ok = matches!(result, Ok(Ok(())));
            let event = json!({"type":"xhr","id":id,"done":true,"ok":ok}).to_string();
            let _ = tx.send((id, event, None, true)).await;
        });
        self.pending.borrow_mut().insert(id, Pending { task, fill });
        Ok(())
    }
}

async fn read(
    mut response: reqwest::Response,
    id: u32,
    binary: bool,
    cors_credentials: Option<bool>,
    redirected: bool,
    tx: &mpsc::Sender<Event>,
    store: Option<(&MediaCache, u64)>,
) -> Result<()> {
    let cross = cors_credentials.is_some();
    let expose_range = !cross
        || response
            .headers()
            .get_all(header::ACCESS_CONTROL_EXPOSE_HEADERS)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .any(|v| {
                v.trim().eq_ignore_ascii_case("content-range")
                    || (v.trim() == "*" && cors_credentials == Some(false))
            });
    let headers: std::collections::BTreeMap<_, _> = response
        .headers()
        .iter()
        .filter(|(k, _)| {
            matches!(
                k.as_str(),
                "content-type"
                    | "content-length"
                    | "cache-control"
                    | "last-modified"
                    | "expires"
                    | "content-language"
                    | "pragma"
            ) || (expose_range && *k == header::CONTENT_RANGE)
        })
        .filter_map(|(k, v)| Some((k.as_str(), v.to_str().ok()?)))
        .collect();
    let length = response.content_length();
    let mut capture = store.and_then(|(entries, generation)| {
        let until = cache::media_expiry(&response, CACHE_ITEM_LIMIT)?;
        let mut builder = http::Response::builder().url(response.url().clone());
        for (&key, &value) in &headers {
            builder = builder.header(key, value);
        }
        Some((entries, generation, until, builder))
    });
    let event = json!({
        "type":"xhr", "id":id, "status":response.status().as_u16(), "headers":headers,
        "url":response.url().as_str(), "redirected":redirected, "cors":cross,
    })
    .to_string();
    let metadata_size = event.len();
    tx.send((id, event, None, false))
        .await
        .map_err(|_| Error::Closed)?;
    let mut total = 0;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Error::Fetch)? {
        total += chunk.len();
        if binary {
            if total > BINARY_LIMIT {
                return Err(Error::Limit);
            }
            if total > CACHE_ITEM_LIMIT {
                capture = None;
            } else if capture.is_some() {
                bytes.extend_from_slice(&chunk);
            }
            // Forward normal network chunks directly. Split oversized bodies
            // into independent allocations so one queued part cannot pin them.
            const MAX_PART: usize = 64 * 1024;
            if chunk.is_empty() {
                continue;
            }
            let event = json!({"type":"xhr","id":id}).to_string();
            if chunk.len() <= MAX_PART {
                tx.send((id, event, Some(chunk), false))
                    .await
                    .map_err(|_| Error::Closed)?;
            } else {
                for part in chunk.chunks(MAX_PART) {
                    let bytes = bytes::Bytes::copy_from_slice(part);
                    tx.send((id, event.clone(), Some(bytes), false))
                        .await
                        .map_err(|_| Error::Closed)?;
                }
            }
            continue;
        }
        if total > MAX {
            return Err(Error::Limit);
        }
        bytes.extend_from_slice(&chunk);
        // Keep any incomplete UTF-8 code point until the next chunk.
        let len = match std::str::from_utf8(&bytes) {
            Ok(_) => bytes.len(),
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            Err(_) => return Err(Error::Invalid),
        };
        if len > 0 {
            let text = std::str::from_utf8(&bytes[..len]).map_err(|_| Error::Invalid)?;
            let event = json!({"type":"xhr","id":id,"chunk":text}).to_string();
            tx.send((id, event, None, false))
                .await
                .map_err(|_| Error::Closed)?;
            bytes.drain(..len);
        }
    }
    if !binary && !bytes.is_empty() {
        return Err(Error::Invalid);
    }
    if let Some((entries, generation, until, builder)) = capture {
        let mut entries = entries.lock().await;
        if generation == entries.generation && length == Some(total as u64) {
            if let Ok(cached) = builder.body(bytes::Bytes::from(bytes)) {
                entries.store(response.url().clone(), until, metadata_size + total, cached);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    #[tokio::test]
    async fn binary_events_share_small_responses_and_bound_large_ones() {
        for size in [65536, 65537] {
            let input = Bytes::from(vec![42; size]);
            let response = http::Response::new(input.clone());
            let (tx, mut rx) = mpsc::channel(3);
            read(response.into(), 1, true, None, false, &tx, None)
                .await
                .unwrap();
            assert!(rx.try_recv().unwrap().2.is_none()); // headers
            let first = rx.try_recv().unwrap().2.unwrap();
            assert_eq!(first, input[..65536]);
            if size == 65536 {
                assert_eq!(first.as_ptr(), input.as_ptr());
            } else {
                let tail = rx.try_recv().unwrap().2.unwrap();
                assert_eq!(tail, input[65536..]);
                assert!(first.is_unique() && tail.is_unique());
            }
            assert!(rx.is_empty());
        }
    }
}
