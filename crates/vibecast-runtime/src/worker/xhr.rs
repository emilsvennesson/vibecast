//! XHR runs off the JS thread. A response can stay open while
//! senders issue commands. Binary chunks travel separately from JSON.
use super::{media_url, Error, Host, Result, MAX};
use reqwest::{cookie::CookieStore, header};
use serde_json::json;
use std::{cell::RefCell, collections::HashMap, sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, Mutex, Semaphore},
    task::JoinHandle,
};

type Event = (u32, String, Option<Vec<u8>>, bool);
const BINARY_LIMIT: usize = 16 * 1024 * 1024;

pub(super) struct Requests {
    slots: Arc<Semaphore>,
    pending: RefCell<HashMap<u32, JoinHandle<()>>>,
    tx: mpsc::Sender<Event>,
    rx: Mutex<mpsc::Receiver<Event>>,
}

impl Default for Requests {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel(16);
        Self {
            slots: Arc::new(Semaphore::new(8)),
            pending: RefCell::default(),
            tx,
            rx: Mutex::new(rx),
        }
    }
}

impl Drop for Requests {
    fn drop(&mut self) {
        for (_, task) in self.pending.get_mut().drain() {
            task.abort();
        }
    }
}

impl Requests {
    pub(super) fn abort(&self, id: u32) {
        if let Some(task) = self.pending.borrow_mut().remove(&id) {
            task.abort();
        }
    }

    pub(super) fn active(&self) -> bool {
        !self.pending.borrow().is_empty()
    }

    pub(super) async fn next(&self) -> (String, Option<Vec<u8>>) {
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
    ) -> Result<()> {
        let mut url = media_url(raw).ok_or(Error::Invalid)?;
        url.set_fragment(None);

        if host.expired()
            || self.pending.borrow().len() >= 32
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
        let task = host.handle.spawn(async move {
            let result = async {
                // Queue bursts behind active transfers. Aborting the task also
                // cancels a queued acquisition or releases its in-flight slot.
                let _permit = slots.acquire().await.map_err(|_| Error::Closed)?;
                let mut cross = false;
                for hop in 0..=20 {
                    cross |= url.origin() != page;
                    let jar = (include || (!cross && same_origin)).then_some(&cookies);
                    let preflight =
                        cross && (body.is_some() || headers.keys().any(|k| k != header::RANGE));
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
                    if let Some(value) = jar.and_then(|j| j.cookies(&url)) {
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
                            if url.origin() != page && url.origin() != next.origin() {
                                origin = "null".to_owned();
                            }
                            if matches!(status, 301..=303) && body.take().is_some() {
                                headers.remove(header::CONTENT_TYPE);
                            }
                            url = next;
                            continue;
                        }
                    }
                    return read(response, id, binary, cross, jar.is_some(), hop != 0, &tx).await;
                }
                Err(Error::Limit)
            };
            let result = tokio::time::timeout(Duration::from_secs(65), result).await;
            let ok = matches!(result, Ok(Ok(())));
            let event = json!({"type":"xhr","id":id,"done":true,"ok":ok}).to_string();
            let _ = tx.send((id, event, None, true)).await;
        });
        self.pending.borrow_mut().insert(id, task);
        Ok(())
    }
}

async fn read(
    mut response: reqwest::Response,
    id: u32,
    binary: bool,
    cross: bool,
    credentialed: bool,
    redirected: bool,
    tx: &mpsc::Sender<Event>,
) -> Result<()> {
    let expose_range = !cross
        || response
            .headers()
            .get_all(header::ACCESS_CONTROL_EXPOSE_HEADERS)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .any(|v| {
                v.trim().eq_ignore_ascii_case("content-range") || (v.trim() == "*" && !credentialed)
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
    let event = json!({
        "type":"xhr", "id":id, "status":response.status().as_u16(), "headers":headers,
        "url":response.url().as_str(), "redirected":redirected, "cors":cross,
    })
    .to_string();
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
            // Bound queued bytes even when a server sends a very large chunk.
            for part in chunk.chunks(64 * 1024) {
                let event = json!({"type":"xhr","id":id}).to_string();
                tx.send((id, event, Some(part.to_vec()), false))
                    .await
                    .map_err(|_| Error::Closed)?;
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
    if !bytes.is_empty() {
        return Err(Error::Invalid);
    }
    Ok(())
}
