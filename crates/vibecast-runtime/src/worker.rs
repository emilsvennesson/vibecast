//! One isolated JS heap on a dedicated thread per web receiver. Media bytes travel
//! separately from JSON. Never propagate script messages or URLs into logs.
mod xhr;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use reqwest::{
    cookie::Jar,
    header::{self, HeaderMap},
    Client,
};
use rquickjs::{
    loader::{ImportAttributes, Loader, Resolver},
    Context, Ctx, Function, Module, Promise, Runtime,
};
use scraper::{Html, Selector};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use url::Url;
use vibecast_sdk::{AppContext, PlayerCapabilities};

const TIME: Duration = Duration::from_secs(8);
const MAX: usize = 2 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
    #[error("receiver request failed")]
    Fetch,
    #[error("invalid receiver description")]
    Invalid,
    #[error("cross-origin receiver script is unsupported")]
    ScriptOrigin,
    #[error("receiver worker stopped")]
    Closed,
    #[error("receiver exceeded budget")]
    Limit,
    #[error("receiver did not call CastReceiverContext.start")]
    NotStarted,
    #[error("receiver script failed")]
    Script,
    #[error("receiver initialization failed at script {0}")]
    Startup(usize),
}
impl From<rquickjs::Error> for Error {
    fn from(_: rquickjs::Error) -> Self {
        Self::Script
    }
}

type Result<T> = std::result::Result<T, Error>;
type Reply = (Value, Option<Vec<u8>>);
struct Job {
    body: Option<Vec<u8>>,
    input: String,
    ctx: AppContext,
    disconnected: Option<String>,
    reply: oneshot::Sender<Result<Reply>>,
}

pub(super) struct Worker {
    pub(super) manages_queue: bool,
    pub(super) origin: String,
    pub(super) client: Client,
    pub(super) cookies: Arc<Jar>,
    send: mpsc::Sender<Job>,
    cancelled: Arc<AtomicBool>,
}

impl Worker {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed)
    }
    pub async fn call(&self, ctx: &AppContext, event: Value) -> Result<Value> {
        Ok(self.call_bytes(ctx, event, None).await?.0)
    }

    pub async fn call_bytes(
        &self,
        ctx: &AppContext,
        event: Value,
        body: Option<Vec<u8>>,
    ) -> Result<Reply> {
        if body.as_ref().is_some_and(|v| v.len() > 16 * 1024 * 1024) {
            return Err(Error::Limit);
        }
        let (reply, rx) = oneshot::channel();
        let data = event.to_string();
        if data.len() > MAX {
            return Err(Error::Limit);
        }
        self.send
            .try_send(Job {
                body,
                input: data,
                ctx: ctx.clone(),
                reply,
                disconnected: if event["type"] == "SENDER_DISCONNECTED" {
                    event["senderId"].as_str().map(str::to_owned)
                } else {
                    None
                },
            })
            .map_err(|_| Error::Closed)?;
        tokio::time::timeout(TIME, rx)
            .await
            .map_err(|_| Error::Limit)?
            .map_err(|_| Error::Closed)?
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel()
    }
}

pub(super) fn media_url(raw: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.host().is_some())
    .then_some(url)
}

#[derive(Clone, Copy, PartialEq)]
enum Resource {
    Document,
    ClassicScript,
    Module,
}

fn check_origin(headers: &HeaderMap, origin: &str, credentialed: bool) -> Result<()> {
    let mut values = headers.get_all(header::ACCESS_CONTROL_ALLOW_ORIGIN).iter();
    let allowed = values
        .next()
        .is_some_and(|v| v == origin || (!credentialed && v == "*"));
    let mut credentials = headers
        .get_all(header::ACCESS_CONTROL_ALLOW_CREDENTIALS)
        .iter();
    if allowed
        && values.next().is_none()
        && (!credentialed
            || (credentials.next().is_some_and(|v| v == "true") && credentials.next().is_none()))
    {
        Ok(())
    } else {
        Err(Error::Fetch)
    }
}

async fn preflight(
    client: &Client,
    url: &Url,
    origin: &str,
    headers: &HeaderMap,
    credentialed: bool,
    method: &str,
) -> Result<()> {
    let mut names: Vec<_> = headers.keys().map(|n| n.as_str()).collect();
    names.sort_unstable();
    let reply = client
        .request(reqwest::Method::OPTIONS, url.clone())
        .header(header::ORIGIN, origin)
        .header(header::ACCESS_CONTROL_REQUEST_METHOD, method)
        .header(header::ACCESS_CONTROL_REQUEST_HEADERS, names.join(","))
        .send()
        .await
        .map_err(|_| Error::Fetch)?;
    if !reply.status().is_success() {
        return Err(Error::Fetch);
    }
    check_origin(reply.headers(), origin, credentialed)?;
    let permits = |key, requested: &str| {
        reply
            .headers()
            .get_all(key)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .any(|v| (!credentialed && v.trim() == "*") || v.trim().eq_ignore_ascii_case(requested))
    };
    if !permits(header::ACCESS_CONTROL_ALLOW_METHODS, method)
        || !names
            .iter()
            .all(|n| permits(header::ACCESS_CONTROL_ALLOW_HEADERS, n))
    {
        return Err(Error::Fetch);
    }
    Ok(())
}

async fn get(client: &Client, url: Url, origin: Option<&Url>, kind: Resource) -> Result<String> {
    let external_script =
        kind == Resource::ClassicScript && origin.is_some_and(|page| page.origin() != url.origin());
    let mut response = client.get(url).send().await.map_err(|_| Error::Fetch)?;
    if !response.status().is_success() {
        return Err(Error::Fetch);
    }
    // Only the registry document can declare an external classic script.
    // Require a JavaScript MIME type even without X-Content-Type-Options.
    if external_script {
        let mime = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if !matches!(mime.as_str(), "text/javascript" | "application/javascript") {
            return Err(Error::ScriptOrigin);
        }
    }
    let limit = match kind {
        Resource::ClassicScript | Resource::Module => 4 * 1024 * 1024,
        _ => MAX,
    };
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Error::Fetch)? {
        if body.len() + chunk.len() > limit {
            return Err(Error::Limit);
        }
        body.extend_from_slice(&chunk);
    }
    String::from_utf8(body).map_err(|_| Error::Invalid)
}

pub(super) async fn start(
    registry: &str,
    id: &str,
    player: &PlayerCapabilities,
    profile: &super::DeviceProfile,
    identity: &cast_receiver::LaunchIdentity,
) -> Result<(Worker, String, Vec<String>)> {
    tokio::time::timeout(TIME, prepare(registry, id, player, profile, identity))
        .await
        .map_err(|_| Error::Limit)?
}

async fn prepare(
    registry: &str,
    id: &str,
    player: &PlayerCapabilities,
    profile: &super::DeviceProfile,
    identity: &cast_receiver::LaunchIdentity,
) -> Result<(Worker, String, Vec<String>)> {
    let mut headers = HeaderMap::new();
    headers.insert(
        "cast-device-capabilities",
        profile
            .device_capabilities
            .parse()
            .map_err(|_| Error::Invalid)?,
    );
    let client = Client::builder()
        .user_agent(&profile.user_agent)
        .default_headers(headers)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(TIME)
        .build()
        .map_err(|_| Error::Fetch)?;
    let mut lookup = Url::parse(registry).map_err(|_| Error::Invalid)?;
    lookup.query_pairs_mut().extend_pairs([
        ("m", profile.model.as_str()),
        ("M", profile.manufacturer.as_str()),
        ("p", "anba"),
        ("b", profile.firmware.as_str()),
        ("c", "ethernet"),
        ("r", ""),
        ("pt", "4"),
        ("at", "1"),
        ("a", id),
    ]);
    let body = get(&client, lookup.clone(), None, Resource::Document).await?;
    let app: Value = serde_json::from_str(body.trim_start().trim_start_matches(")]}'").trim())
        .map_err(|_| Error::Invalid)?;
    if !app["app_id"]
        .as_str()
        .is_some_and(|v| v.eq_ignore_ascii_case(id))
    {
        return Err(Error::Invalid);
    }
    let page = app["url"]
        .as_str()
        .and_then(media_url)
        .ok_or(Error::Invalid)?;
    if page.scheme() != "https" && page.origin() != lookup.origin() {
        return Err(Error::Invalid);
    }
    let name = app["display_name"]
        .as_str()
        .unwrap_or(id)
        .chars()
        .take(100)
        .collect();
    let html = get(&client, page.clone(), None, Resource::Document).await?;
    let (send, mut jobs) = mpsc::channel::<Job>(8);
    let (ready, rx) = oneshot::channel();
    let cancelled = Arc::new(AtomicBool::new(false));
    let cookies = Arc::new(Jar::default());
    let mut worker = Worker {
        manages_queue: false,
        cookies: cookies.clone(),
        origin: page.origin().ascii_serialization(),
        client: client.clone(),
        send,
        cancelled: cancelled.clone(),
    };
    let handle = tokio::runtime::Handle::current();
    let [width, height] = profile
        .resolution
        .unwrap_or([player.max_resolution.width, player.max_resolution.height]);
    let device: Value =
        serde_json::from_str(&profile.device_capabilities).map_err(|_| Error::Invalid)?;
    let capabilities = serde_json::json!({
        "application":{"id":id,"name":name,"sessionId":identity.session_id,
            "launchingSenderId":identity.sender_id,"launchedFrom":"CAST",
            "iconUrl":app["icon_url"].as_str().unwrap_or_default()},
        "deviceId":identity.device_id,"brand":profile.manufacturer,
        "volume":{"level":profile.volume_level,"muted":profile.muted},
        "audio":player.audio_codecs, "video":profile.video_codecs.as_ref().unwrap_or(&player.video_codecs),
        "width":width, "height":height, "frameRates":player.frame_rates, "hdr":player.hdr_formats,
        "userAgent":profile.user_agent, "language":profile.locale, "device":device, "model":profile.model,
    }).to_string();
    std::thread::Builder::new()
        .name("web-receiver".into())
        .stack_size(4 * 1024 * 1024)
        .spawn(move || {
            let host = Rc::new(Host {
                page,
                capabilities,
                cookies,
                xhr: Default::default(),
                presentation: Default::default(),
                client,
                handle,
                cancelled,
                deadline: Cell::new(Instant::now() + TIME),
                requests: Cell::new(0),
            });
            let (host, _runtime, context, names) = match navigate(host, html) {
                Ok(v) => v,
                Err(e) => {
                    let _ = ready.send(Err(e));
                    return;
                }
            };
            let manages_queue = context
                .with(|ctx| ctx.eval::<bool, _>("__managesQueue()"))
                .unwrap_or(false);
            if ready.send(Ok((names.clone(), manages_queue))).is_err() {
                return;
            }
            // Resume background timers once a sender has activated this session.
            // Timer callbacks may reply long after another sender joined. Keep
            // the actual bound channels and never turn a stale reply into broadcast.
            let mut senders = std::collections::HashMap::new();
            let mut active = None;
            let mut delay = None;
            loop {
                let job = host.handle.block_on(async {
                    tokio::select! {
                        job = jobs.recv() => Ok(job),
                        event = host.xhr.next(), if active.is_some() => Err(event),
                        _ = tokio::time::sleep(Duration::from_millis(delay.unwrap_or_default())),
                            if delay.is_some() => Err((r#"{"type":"timer"}"#.into(), None)),
                    }
                });
                if host.cancelled.load(Ordering::Relaxed) {
                    break;
                }
                let (input, body, output) = match job {
                    Ok(None) => break,
                    Ok(Some(Job {
                        input,
                        body,
                        ctx,
                        disconnected,
                        reply,
                    })) => {
                        if let Some(id) = disconnected {
                            senders.remove(&id);
                        } else if let Some(id) = ctx.sender_id() {
                            senders.insert(id.to_owned(), ctx.clone());
                        }
                        if reply.is_closed() {
                            continue;
                        }
                        active = Some(ctx);
                        (input, body, Some(reply))
                    }
                    Err((event, bytes)) => (event, bytes, None),
                };
                host.deadline.set(Instant::now() + TIME);
                host.requests.set(0);
                let mut binary = None;
                let mut loads = std::collections::HashMap::new();
                let result = context.with(|ctx| -> Result<Value> {
                    let dispatch: Function = ctx.globals().get("__dispatch")?;
                    let bytes = body
                        .map(|v| rquickjs::TypedArray::<u8>::new_copy(ctx.clone(), v))
                        .transpose()?;
                    let promise: Promise = dispatch.call((input, bytes))?;
                    finish(&ctx, &host, promise)?;
                    // Listeners can start promise chains without returning them.
                    // Snapshot actions and timers only after the microtask checkpoint.
                    ctx.drain_jobs().map_err(|_| Error::Script)?;
                    // rquickjs 0.15 only exposes borrowed byte slices via unsafe APIs.
                    // QuickJS encodes the exact view natively, outside the JSON budget.
                    let text: String = ctx.eval("__take()")?;
                    if text.len() > MAX {
                        return Err(Error::Limit);
                    }
                    let response: Value =
                        serde_json::from_str(&text).map_err(|_| Error::Invalid)?;
                    let take: Function = ctx.globals().get("__takeBinary")?;
                    let mut remaining = 16 * 1024 * 1024usize;
                    let mut decode = |encoded: String| {
                        let data = STANDARD.decode(encoded).map_err(|_| Error::Invalid)?;
                        remaining = remaining.checked_sub(data.len()).ok_or(Error::Limit)?;
                        Ok::<_, Error>(data)
                    };
                    binary = take
                        .call::<_, Option<String>>(())?
                        .map(&mut decode)
                        .transpose()?;
                    for (i, action) in response["actions"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .take(32)
                        .enumerate()
                    {
                        if action["type"] == "load" {
                            if let Some(id) = action["presentation"].as_str() {
                                let active = host.presentation.borrow();
                                let (_, source) = active
                                    .as_ref()
                                    .filter(|(key, _)| key == id)
                                    .ok_or(Error::Invalid)?;
                                loads.insert(
                                    i,
                                    vibecast_sdk::StreamSource::Files(vibecast_sdk::MediaFiles(
                                        source.clone(),
                                    )),
                                );
                            } else if let Some(encoded) = take.call::<_, Option<String>>((i,))? {
                                loads.insert(i, super::inline_source(decode(encoded)?));
                            }
                        }
                    }
                    Ok(response)
                });
                delay = result
                    .as_ref()
                    .ok()
                    .and_then(|v| v["delay"].as_u64())
                    .map(|ms| ms.clamp(10, 86_400_000));
                let result = match (result, &active) {
                    (Ok(response), Some(ctx)) if !host.expired() => host
                        .handle
                        .block_on(super::apply(
                            ctx,
                            &names,
                            &senders,
                            response,
                            loads,
                            &host.page.origin().ascii_serialization(),
                        ))
                        .map_err(|_| Error::Invalid),
                    (Err(e), _) => Err(e),
                    _ => Err(Error::Limit),
                };
                if let Some(output) = output {
                    let _ = output.send(result.map(|v| (v, binary)));
                }
                if host.expired() {
                    break;
                }
            }
        })
        .map_err(|_| Error::Closed)?;
    let (names, manages_queue) = tokio::time::timeout(TIME, rx)
        .await
        .map_err(|_| Error::Limit)?
        .map_err(|_| Error::Closed)??;
    worker.manages_queue = manages_queue;
    Ok((worker, name, names))
}

struct Host {
    page: Url,
    capabilities: String,
    cookies: Arc<Jar>,
    xhr: xhr::Requests,
    presentation: std::cell::RefCell<Option<(String, Arc<super::mse::Presentation>)>>,
    client: Client,
    handle: tokio::runtime::Handle,
    cancelled: Arc<AtomicBool>,
    deadline: Cell<Instant>,
    requests: Cell<u8>,
}
impl Host {
    fn expired(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed) || Instant::now() >= self.deadline.get()
    }
    fn read(&self, url: Url, kind: Resource) -> Result<String> {
        if self.expired() {
            return Err(Error::Limit);
        }
        if url.origin() != self.page.origin()
            && !(kind == Resource::ClassicScript
                && self.page.scheme() == "https"
                && url.scheme() == "https")
        {
            return Err(Error::ScriptOrigin);
        }
        if media_url(url.as_str()).is_none() {
            return Err(Error::Invalid);
        }
        if self.requests.get() >= 32 {
            return Err(Error::Limit);
        }
        self.requests.set(self.requests.get() + 1);
        self.handle.block_on(async {
            tokio::time::timeout_at(
                self.deadline.get().into(),
                get(&self.client, url, Some(&self.page), kind),
            )
            .await
            .map_err(|_| Error::Limit)?
        })
    }
}

struct Imports(Rc<Host>);
impl Resolver for Imports {
    fn resolve<'js>(
        &mut self,
        _: &Ctx<'js>,
        base: &str,
        name: &str,
        _: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        Url::parse(base)
            .and_then(|u| u.join(name))
            .map(Into::into)
            .map_err(|_| rquickjs::Error::new_resolving("receiver", "module"))
    }
}
impl Loader for Imports {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js>> {
        let source = media_url(name)
            .and_then(|u| self.0.read(u, Resource::Module).ok())
            .ok_or_else(|| rquickjs::Error::new_loading("module"))?;
        Module::declare(ctx.clone(), name, source)
    }
}

struct Page {
    runtime: Runtime,
    context: Context,
    location: Url,
}

fn navigate(
    mut host: Rc<Host>,
    mut html: String,
) -> Result<(Rc<Host>, Runtime, Context, Vec<String>)> {
    // Landing pages sometimes select a version by assigning location.href.
    // Always discard the old JS realm before evaluating a new document.
    for hop in 0..=3 {
        let page = initialize(host.clone(), &html)?;
        if page.location == host.page {
            let names = page
                .context
                .with(|ctx| ctx.eval::<Vec<String>, _>("__namespaces()"))
                .map_err(|_| Error::NotStarted)?;
            if names.len() > 32
                || names.iter().any(|name| {
                    name.len() > 128
                        || !name.starts_with("urn:x-cast:")
                        || name.starts_with("urn:x-cast:com.google.cast.")
                })
            {
                return Err(Error::Invalid);
            }
            return Ok((host, page.runtime, page.context, names));
        }
        if hop == 3 {
            return Err(Error::Limit);
        }
        html = host.read(page.location.clone(), Resource::Document)?;
        host = Rc::new(Host {
            page: page.location,
            capabilities: host.capabilities.clone(),
            cookies: host.cookies.clone(),
            xhr: Default::default(),
            presentation: Default::default(),
            client: host.client.clone(),
            handle: host.handle.clone(),
            cancelled: host.cancelled.clone(),
            deadline: host.deadline.clone(),
            requests: host.requests.clone(),
        });
    }
    Err(Error::Limit)
}

fn finish(ctx: &Ctx<'_>, host: &Host, promise: Promise<'_>) -> Result<()> {
    loop {
        match promise.finish() {
            Err(rquickjs::Error::WouldBlock) => tick(ctx, host)?,
            other => return Ok(other?),
        }
    }
}

fn tick(ctx: &Ctx<'_>, host: &Host) -> Result<()> {
    let wait = ctx.eval::<Option<u64>, _>("__delay()")?;
    if wait.is_none() && !host.xhr.active() {
        return Err(Error::Script);
    }
    let until = Instant::now() + Duration::from_millis(wait.unwrap_or(8000).clamp(1, 8000));
    loop {
        if host.expired() {
            return Err(Error::Limit);
        }
        let delay = until.saturating_duration_since(Instant::now());
        if delay.is_zero() {
            ctx.eval::<(), _>("__tick()")?;
            break;
        }
        let event = host.handle.block_on(async {
            tokio::time::timeout(delay.min(Duration::from_millis(50)), host.xhr.next()).await
        });
        if let Ok((event, body)) = event {
            let handler: Function = ctx.globals().get("__xhrEvent")?;
            let bytes = body
                .map(|v| rquickjs::TypedArray::<u8>::new_copy(ctx.clone(), v))
                .transpose()?;
            handler.call::<_, ()>((event, bytes))?;
            break;
        }
    }
    ctx.drain_jobs().map_err(|_| Error::Script)
}

// Preserve the original query bytes until the script mutates searchParams.
fn parse_url(raw: String, base: String) -> Option<String> {
    let url = if base.is_empty() {
        Url::parse(&raw)
    } else {
        Url::parse(&base).and_then(|b| b.join(&raw))
    }
    .ok()?;
    Some(
        serde_json::json!({
            "prefix": &url[..url::Position::AfterPath],
            "origin":url.origin().ascii_serialization(),
            "protocol": format!("{}:",url.scheme()),
            "hostname":url.host_str().unwrap_or(""),
            "host":&url[url::Position::BeforeHost..url::Position::AfterPort],
            "port":url.port().map(|n|n.to_string()).unwrap_or_default(),
            "pathname":url.path(),
            "search":&url[url::Position::AfterPath..url::Position::AfterQuery],
            "hash":&url[url::Position::AfterQuery..],
        })
        .to_string(),
    )
}

fn elements(document: &Html) -> Result<String> {
    let all = Selector::parse("*").map_err(|_| Error::Invalid)?;
    let mut positions = std::collections::HashMap::new();
    let mut elements = Vec::new();
    let mut bytes = 0;
    for element in document.select(&all) {
        if elements.len() >= 4096 {
            return Err(Error::Limit);
        }
        let parent = element
            .parent()
            .and_then(|p| positions.get(&p.id()))
            .copied()
            .unwrap_or(0);
        let attrs = element
            .value()
            .attrs()
            .collect::<std::collections::HashMap<_, _>>();
        let template =
            (element.value().name() == "template").then(|| element.text().collect::<String>());
        bytes += template.as_ref().map_or(0, String::len);
        if bytes > MAX {
            return Err(Error::Limit);
        }
        elements.push((parent, element.value().name(), attrs, template));
        positions.insert(element.id(), elements.len());
    }
    serde_json::to_string(&elements).map_err(|_| Error::Invalid)
}

fn request_headers(fields: &str) -> Result<HeaderMap> {
    let pairs: Vec<(String, String)> = serde_json::from_str(fields).map_err(|_| Error::Invalid)?;
    let mut headers = HeaderMap::new();
    for (key, value) in pairs {
        let name = header::HeaderName::from_bytes(key.as_bytes()).map_err(|_| Error::Invalid)?;
        if name == header::RANGE {
            // Permit only a CORS-safelisted single byte range.
            let (start, end) = value
                .strip_prefix("bytes=")
                .and_then(|v| v.split_once('-'))
                .ok_or(Error::Invalid)?;
            if value.len() > 128
                || headers.contains_key(header::RANGE)
                || !start.bytes().chain(end.bytes()).all(|b| b.is_ascii_digit())
                || start.is_empty()
                || (!end.is_empty()
                    && start.parse::<u64>().map_err(|_| Error::Invalid)?
                        > end.parse::<u64>().map_err(|_| Error::Invalid)?)
            {
                return Err(Error::Invalid);
            }
        } else if name != header::CONTENT_TYPE && !name.as_str().starts_with("x-") {
            return Err(Error::Invalid);
        }
        headers.insert(name, value.parse().map_err(|_| Error::Invalid)?);
    }
    Ok(headers)
}

fn encode_utf8(ctx: Ctx<'_>, value: String) -> rquickjs::Result<rquickjs::TypedArray<'_, u8>> {
    rquickjs::TypedArray::new_copy(ctx, value.as_bytes())
}

fn initialize(host: Rc<Host>, html: &str) -> Result<Page> {
    let rt = Runtime::new()?;
    rt.set_memory_limit(64 * 1024 * 1024);
    rt.set_max_stack_size(2 * 1024 * 1024);
    let guard = host.clone();
    rt.set_interrupt_handler(Some(Box::new(move || guard.expired())));
    rt.set_loader(Imports(host.clone()), Imports(host.clone()));
    let context = Context::full(&rt)?;
    let location = context.with(|ctx| -> Result<Url> {
        let location = rquickjs::Object::new(ctx.clone())?;
        location.set("href", host.page.as_str())?;
        ctx.globals().set("location", location)?;
        let owner = host.clone();
        ctx.globals().set(
            "__openMedia",
            Function::new(ctx.clone(), move || {
                let id = uuid::Uuid::new_v4().to_string();
                owner.presentation.replace(Some((
                    id.clone(),
                    Arc::new(super::mse::Presentation::default()),
                )));
                id
            })?,
        )?;
        let owner = host.clone();
        ctx.globals().set(
            "__resetMedia",
            Function::new(ctx.clone(), move |id: String| {
                owner
                    .presentation
                    .borrow()
                    .as_ref()
                    .is_some_and(|(key, source)| key == &id && source.reset())
            })?,
        )?;
        let owner = host.clone();
        ctx.globals().set(
            "__mediaRanges",
            Function::new(ctx.clone(), move |id: String, kind: String| {
                let active = owner.presentation.borrow();
                let (_, source) = active.as_ref().filter(|(key, _)| key == &id)?;
                Some(source.ranges(&kind))
            })?,
        )?;
        let owner = host.clone();
        ctx.globals().set(
            "__removeMedia",
            Function::new(
                ctx.clone(),
                move |id: String, kind: String, start: f64, end: f64| {
                    owner
                        .presentation
                        .borrow()
                        .as_ref()
                        .is_some_and(|(key, source)| key == &id && source.remove(&kind, start, end))
                },
            )?,
        )?;
        let owner = host.clone();
        ctx.globals().set(
            "__makeMediaRoom",
            Function::new(
                ctx.clone(),
                move |id: String, incoming: usize, position: f64| {
                    let active = owner.presentation.borrow();
                    let (_, source) = active.as_ref().filter(|(key, _)| key == &id)?;
                    source.make_room(incoming, position)
                },
            )?,
        )?;
        let owner = host.clone();
        ctx.globals().set(
            "__appendMedia",
            Function::new(
                ctx.clone(),
                move |id: String, kind: String, data: Option<String>| {
                    let active = owner.presentation.borrow();
                    let (_, source) = active.as_ref().filter(|(key, _)| key == &id)?;
                    let Some(data) = data else {
                        source.abort(&kind);
                        return Some(true);
                    };
                    if data.len() > (16 * 1024 * 1024usize).div_ceil(3) * 4 || owner.expired() {
                        return None;
                    }
                    source.append(&kind, &STANDARD.decode(data).ok()?)?;
                    Some(true)
                },
            )?,
        )?;
        let owner = host.clone();
        ctx.globals().set(
            "__endMedia",
            Function::new(ctx.clone(), move |id: String, detach: bool| {
                let mut active = owner.presentation.borrow_mut();
                let Some((_, source)) = active.as_ref().filter(|(key, _)| key == &id) else {
                    return false;
                };
                if detach {
                    active.take();
                    true
                } else {
                    source.end()
                }
            })?,
        )?;
        ctx.globals().set(
            "__uuid",
            Function::new(ctx.clone(), || uuid::Uuid::new_v4().to_string())?,
        )?;
        ctx.globals().set(
            "__byteRange",
            Function::new(ctx.clone(), |value: String, size: usize| {
                vibecast_sdk::InlineMedia::byte_range(&value, size)
                    .map(|range| vec![range.start, range.end])
            })?,
        )?;
        ctx.globals()
            .set("__capabilities", host.capabilities.as_str())?;
        ctx.globals()
            .set("__url", Function::new(ctx.clone(), parse_url)?)?;
        ctx.globals()
            .set("__encodeUtf8", Function::new(ctx.clone(), encode_utf8)?)?;
        ctx.globals().set(
            "__decodeUtf8",
            Function::new(ctx.clone(), |encoded: String| {
                STANDARD
                    .decode(encoded)
                    .ok()
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            })?,
        )?;
        let xhr = host.clone();
        ctx.globals().set(
            "__xhrStart",
            Function::new(
                ctx.clone(),
                move |id: u32,
                      raw: String,
                      fields: String,
                      body: Option<String>,
                      mode: String,
                      binary: bool| {
                    let Ok(bytes) = body.map(|s| STANDARD.decode(s)).transpose() else {
                        return false;
                    };
                    xhr.xhr
                        .start(&xhr, id, &raw, &fields, bytes, &mode, binary)
                        .is_ok()
                },
            )?,
        )?;
        let xhr = host.clone();
        ctx.globals().set(
            "__xhrAbort",
            Function::new(ctx.clone(), move |id: u32| xhr.xhr.abort(id))?,
        )?;
        let scripts = host.clone();
        ctx.globals().set(
            "__script",
            Function::new(ctx.clone(), move |src: String| {
                let url = scripts.page.join(&src).ok()?;
                scripts.read(url, Resource::Module).ok()
            })?,
        )?;
        let document = Html::parse_document(html);
        let elements = elements(&document)?;
        ctx.globals().set("__elements", elements)?;
        ctx.eval::<(), _>(include_str!("browser.js"))?;
        ctx.eval::<(), _>(include_str!("events.js"))?;
        ctx.eval::<(), _>(include_str!("tracks.js"))?;
        ctx.eval::<(), _>(include_str!("breaks.js"))?;
        ctx.eval::<(), _>(include_str!("queue.js"))?;
        ctx.eval::<(), _>(include_str!("mse.js"))?;
        ctx.eval::<(), _>(include_str!("receiver.js"))?;
        let selector = Selector::parse("script").map_err(|_| Error::Invalid)?;
        for (i, tag) in document.select(&selector).enumerate() {
            let kind = tag.value().attr("type").unwrap_or("");
            if !matches!(
                kind,
                "" | "module" | "text/javascript" | "application/javascript"
            ) {
                continue;
            }
            let (url, source) = if let Some(src) = tag.value().attr("src") {
                let url = host.page.join(src).map_err(|_| Error::Invalid)?;
                if url.host_str() == Some("www.gstatic.com") && url.path().starts_with("/cast/sdk/")
                {
                    continue;
                }
                let resource = if kind == "module" || tag.value().attr("crossorigin").is_some() {
                    Resource::Module
                } else {
                    Resource::ClassicScript
                };
                let text = host.read(url.clone(), resource)?;
                (url, text)
            } else {
                (host.page.clone(), tag.text().collect::<String>())
            };
            if kind == "module" {
                let promise = Module::evaluate(ctx.clone(), url.as_str(), source)
                    .map_err(|_| Error::Startup(i + 1))?;
                finish(&ctx, &host, promise)?;
            } else {
                let mut options = rquickjs::context::EvalOptions::default();
                options.strict = false;
                ctx.eval_with_options::<(), _>(source, options)
                    .map_err(|_| Error::Startup(i + 1))?;
            }
            if let Some(handler) = tag
                .value()
                .attr("onload")
                .filter(|_| tag.value().attr("src").is_some())
            {
                let script = format!(
                    "(function(event){{{handler}\n}}).call(\
                    document.getElementsByTagName('script')[{i}],{{type:'load'}})"
                );
                ctx.eval::<(), _>(script)?;
            }
        }
        finish(&ctx, &host, ctx.eval::<Promise, _>("__loaded()")?)?;
        ctx.drain_jobs().map_err(|_| Error::Script)?;
        // Network chunks have arbitrary sizes. Bound bootstrap by the launch
        // deadline and byte budget, not by the number of callback events.
        while !host.expired() {
            if ctx.eval::<bool, _>("__started() || location.href!==document.URL")? {
                break;
            }
            if !host.xhr.active()
                && ctx
                    .eval::<Option<u64>, _>("__delay()")?
                    .is_none_or(|ms| ms > 2000)
            {
                break;
            }
            tick(&ctx, &host)?;
        }
        if ctx.eval::<bool, _>("location.href === document.URL")? {
            finish(&ctx, &host, ctx.eval::<Promise, _>("__ready()")?)?;
            return Ok(host.page.clone());
        }
        let href: String = ctx.eval("location.href")?;
        host.page.join(&href).map_err(|_| Error::Invalid)
    })?;
    Ok(Page {
        runtime: rt,
        context,
        location,
    })
}
