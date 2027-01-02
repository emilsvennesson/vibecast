//! Each web receiver has a dedicated thread and isolated JS runtime. Media bytes travel
//! separately from JSON. Never propagate script messages or URLs into logs.
mod cache;
mod crypto;
mod dedicated;
mod eme;
mod frame;
mod mse;
mod policy;
mod snapshot;
mod socket;
#[cfg(test)]
mod wpt;
mod xhr;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{
    atomic::{AtomicBool, AtomicU8, Ordering},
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
    Context, Ctx, Function, Module, Persistent, Promise, Runtime,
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
    pub(super) string_namespaces: Vec<String>,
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
    Frame,
    FrameScript,
    ClassicScript,
    ServiceWorker,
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
            .any(|v| {
                (!credentialed && requested != "authorization" && v.trim() == "*")
                    || v.trim().eq_ignore_ascii_case(requested)
            })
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

#[derive(Default)]
struct ResourceData {
    body: String,
    expiry: Option<Instant>,
    media_policy: policy::MediaPolicy,
}

async fn get(
    client: &Client,
    url: Url,
    origin: Option<&Url>,
    kind: Resource,
) -> Result<ResourceData> {
    let external_script =
        kind == Resource::ClassicScript && origin.is_some_and(|page| page.origin() != url.origin());
    let mut response = client.get(url).send().await.map_err(|_| Error::Fetch)?;
    if !response.status().is_success() {
        return Err(Error::Fetch);
    }
    if kind == Resource::Frame {
        let headers = response.headers();
        let html = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("text/html"));
        // Until frame-ancestors and script-src are implemented, fail closed.
        if !html
            || headers.contains_key("x-frame-options")
            || headers.contains_key("content-security-policy")
        {
            return Err(Error::ScriptOrigin);
        }
    }
    // Only the registry document can declare an external classic script.
    // Require a JavaScript MIME type even without X-Content-Type-Options.
    if external_script || matches!(kind, Resource::ServiceWorker | Resource::FrameScript) {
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
    let expiry = if matches!(kind, Resource::ClassicScript | Resource::Module) && !external_script {
        cache::expiry(&response)
    } else {
        None
    };
    let limit = match kind {
        Resource::Frame | Resource::FrameScript => frame::LIMIT,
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
    let media_policy = if matches!(kind, Resource::Document | Resource::Frame) {
        policy::MediaPolicy::from_response(response.headers(), response.url())
    } else {
        Default::default()
    };
    Ok(ResourceData {
        body: String::from_utf8(body).map_err(|_| Error::Invalid)?,
        expiry,
        media_policy,
    })
}

pub(super) async fn start(
    registry: &str,
    id: &str,
    player: &PlayerCapabilities,
    profile: &super::DeviceProfile,
    identity: &cast_receiver::LaunchIdentity,
    backend: Option<Arc<dyn vibecast_eme::backend::Backend>>,
) -> Result<(Worker, String, Vec<String>)> {
    tokio::time::timeout(
        TIME,
        prepare(registry, id, player, profile, identity, backend),
    )
    .await
    .map_err(|_| Error::Limit)?
}

async fn prepare(
    registry: &str,
    id: &str,
    player: &PlayerCapabilities,
    profile: &super::DeviceProfile,
    identity: &cast_receiver::LaunchIdentity,
    backend: Option<Arc<dyn vibecast_eme::backend::Backend>>,
) -> Result<(Worker, String, Vec<String>)> {
    let [width, height] = profile
        .resolution
        .unwrap_or([player.max_resolution.width, player.max_resolution.height]);
    let mut device: serde_json::Map<String, Value> =
        serde_json::from_str(&profile.device_capabilities).map_err(|_| Error::Invalid)?;
    let mut decoder = player.clone();
    decoder.max_resolution = vibecast_sdk::Resolution::new(width, height);
    if let Some(video) = &profile.video_codecs {
        decoder.video_codecs.clone_from(video);
    }
    let eme_profiles = backend
        .as_ref()
        .map(|b| b.profiles().to_vec())
        .unwrap_or_default();
    let mut header = profile.device_capabilities.clone();
    if !device.contains_key("is_cbcs_supported")
        && eme::supports_cbcs(
            &eme_profiles,
            &decoder,
            device.get("display_supported") != Some(&Value::Bool(false)),
        )
    {
        device.insert("is_cbcs_supported".into(), Value::Bool(true));
        header = serde_json::to_string(&device).map_err(|_| Error::Invalid)?;
    }
    let mut headers = HeaderMap::new();
    headers.insert(
        "cast-device-capabilities",
        header.parse().map_err(|_| Error::Invalid)?,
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
    let body = get(&client, lookup.clone(), None, Resource::Document)
        .await?
        .body;
    let app: Value = serde_json::from_str(body.trim_start().trim_start_matches(")]}'").trim())
        .map_err(|_| Error::Invalid)?;
    if !app["app_id"]
        .as_str()
        .is_some_and(|v| v.eq_ignore_ascii_case(id))
    {
        return Err(Error::Invalid);
    }
    let mut page = app["url"]
        .as_str()
        .and_then(media_url)
        .ok_or(Error::Invalid)?;
    // Expand only the query component. Preserve existing escapes and repeated
    // parameters, and never let a player name change the catalog origin.
    const FRIENDLY_NAME: &str = "${URL_ENCODED_FRIENDLY_NAME}";
    if let Some(query) = page.query().filter(|query| query.contains(FRIENDLY_NAME)) {
        let name = url::form_urlencoded::byte_serialize(identity.friendly_name.as_bytes())
            .collect::<String>()
            .replace('+', "%20");
        page.set_query(Some(&query.replace(FRIENDLY_NAME, &name)));
    }
    if page.scheme() != "https" && page.origin() != lookup.origin() {
        return Err(Error::Invalid);
    }
    let name = app["display_name"]
        .as_str()
        .unwrap_or(id)
        .chars()
        .take(100)
        .collect();
    let document = get(&client, page.clone(), None, Resource::Document).await?;
    let (send, mut jobs) = mpsc::channel::<Job>(8);
    let (ready, rx) = oneshot::channel();
    let cancelled = Arc::new(AtomicBool::new(false));
    let cookies = Arc::new(Jar::default());
    let mut worker = Worker {
        manages_queue: false,
        string_namespaces: Vec::new(),
        cookies: cookies.clone(),
        origin: page.origin().ascii_serialization(),
        client: client.clone(),
        send,
        cancelled: cancelled.clone(),
    };
    let handle = tokio::runtime::Handle::current();
    let capabilities = serde_json::json!({
        "application":{"id":id,"name":name,"sessionId":identity.session_id,
            "launchingSenderId":identity.sender_id,"launchedFrom":"CAST",
            "iconUrl":app["icon_url"].as_str().unwrap_or_default()},
        "deviceId":identity.device_id,"brand":profile.manufacturer,
        "display":{"visible":identity.display.visible(),"standby":identity.display.standby},
        "volume":{"level":identity.volume.as_ref().map_or(profile.volume_level, |v| v.level),
            "muted":identity.volume.as_ref().map_or(profile.muted, |v| v.muted)},
        "audio":player.audio_codecs, "video":decoder.video_codecs,
        "width":width, "height":height, "frameRates":player.frame_rates, "hdr":player.hdr_formats,
        "hdrVideoCodecs":player.hdr_video_codecs,"videoDecoding":player.video_decoding,
        "userAgent":profile.user_agent, "language":profile.locale, "device":device, "model":profile.model,
    }).to_string();
    std::thread::Builder::new()
        .name("web-receiver".into())
        .stack_size(4 * 1024 * 1024)
        .spawn(move || {
            let host = Rc::new(Host {
                page,
                capabilities,
                decoder: Rc::new(decoder),
                eme_profiles,
                backend,
                eme: Default::default(),
                cookies,
                xhr: Default::default(),
                sockets: Default::default(),
                scripts: Default::default(),
                presentations: Default::default(),
                client,
                handle,
                cancelled,
                deadline: Cell::new(Instant::now() + TIME),
                requests: Default::default(),
            });
            let (host, page, names) = match navigate(host, document) {
                Ok(v) => v,
                Err(e) => {
                    let _ = ready.send(Err(e));
                    return;
                }
            };
            let context = &page.context;
            let manages_queue = context
                .with(|ctx| ctx.eval::<bool, _>("__managesQueue()"))
                .unwrap_or(false);
            let Ok(mut strings) =
                context.with(|ctx| ctx.eval::<Vec<String>, _>("__stringNamespaces()"))
            else {
                let _ = ready.send(Err(Error::Invalid));
                return;
            };
            strings.retain(|name| names.contains(name));
            // Only the host may speak command-and-control. Keep the reserved
            // namespace out of the allowlist for script-generated messages.
            let mut advertised = names.clone();
            if context
                .with(|ctx| ctx.eval::<bool, _>("__handlesCommands()"))
                .unwrap_or(false)
            {
                advertised.push(super::COMMAND_AND_CONTROL.to_owned());
            }
            if ready
                .send(Ok((advertised, manages_queue, strings)))
                .is_err()
            {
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
                        event = host.next_event(), if active.is_some() => Err(event),
                        _ = wait_for_timer(Duration::from_millis(delay.unwrap_or_default())),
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
                        (input, body.map(bytes::Bytes::from), Some(reply))
                    }
                    Err((event, bytes)) => (event, bytes, None),
                };
                host.deadline.set(Instant::now() + TIME);
                host.requests.replace(Default::default());
                let mut binary = None;
                let mut loads = std::collections::HashMap::new();
                let result = page.dispatch(input, body).and_then(|()| {
                    context.with(|ctx| -> Result<Value> {
                        let text: String = ctx.eval("__take()")?;
                        if text.len() > MAX {
                            return Err(Error::Limit);
                        }
                        let response: Value =
                            serde_json::from_str(&text).map_err(|_| Error::Invalid)?;
                        let take: Function = ctx.globals().get("__takeBinary")?;
                        let mut remaining = 16 * 1024 * 1024usize;
                        let mut copy = |view: rquickjs::TypedArray<u8>| {
                            let data = snapshot::bounded(&view, remaining)?;
                            remaining -= data.len();
                            Ok::<_, Error>(data)
                        };
                        binary = take
                            .call::<_, Option<rquickjs::TypedArray<u8>>>(())?
                            .map(&mut copy)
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
                                    let sources = host.presentations.borrow();
                                    let source = sources.get(id).ok_or(Error::Invalid)?;
                                    loads.insert(
                                        i,
                                        vibecast_sdk::StreamSource::Files(
                                            vibecast_sdk::MediaFiles(Arc::new(mse::Files {
                                                id: id.to_owned(),
                                                source: source.clone(),
                                                attachment: host
                                                    .eme
                                                    .root
                                                    .attachment(&action["eme"])?,
                                            })),
                                        ),
                                    );
                                } else if let Some(view) =
                                    take.call::<_, Option<rquickjs::TypedArray<u8>>>((i,))?
                                {
                                    loads.insert(i, super::inline_source(copy(view)?));
                                }
                            }
                        }
                        Ok(response)
                    })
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
    let (names, manages_queue, strings) = tokio::time::timeout(TIME, rx)
        .await
        .map_err(|_| Error::Limit)?
        .map_err(|_| Error::Closed)??;
    worker.manages_queue = manages_queue;
    worker.string_namespaces = strings;
    Ok((worker, name, names))
}

struct Host {
    page: Url,
    capabilities: String,
    decoder: Rc<PlayerCapabilities>,
    eme_profiles: Vec<vibecast_eme::Profile>,
    backend: Option<Arc<dyn vibecast_eme::backend::Backend>>,
    eme: eme::Documents,
    cookies: Arc<Jar>,
    xhr: xhr::Requests,
    sockets: socket::Sockets,
    scripts: RefCell<cache::Cache<String>>,
    presentations:
        std::cell::RefCell<std::collections::HashMap<String, Arc<vibecast_mse::Presentation>>>,
    client: Client,
    handle: tokio::runtime::Handle,
    cancelled: Arc<AtomicBool>,
    deadline: Cell<Instant>,
    // A transfer can follow redirects after a later event has begun.
    // Charge all hops to the event that initiated the transfer.
    requests: std::cell::RefCell<Arc<AtomicU8>>,
}
fn charge(requests: &AtomicU8, cost: u8) -> Result<()> {
    requests
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            (n + cost <= 32).then_some(n + cost)
        })
        .map(|_| ())
        .map_err(|_| Error::Limit)
}

impl Host {
    fn expired(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed) || Instant::now() >= self.deadline.get()
    }
    fn read(&self, url: Url, kind: Resource) -> Result<String> {
        Ok(self.fetch(url, kind)?.body)
    }
    fn fetch(&self, url: Url, kind: Resource) -> Result<ResourceData> {
        if self.expired() {
            return Err(Error::Limit);
        }
        if url.origin() != self.page.origin()
            && !(matches!(kind, Resource::Frame | Resource::FrameScript) && secure_context(&url))
            && !(kind == Resource::ClassicScript
                && self.page.scheme() == "https"
                && url.scheme() == "https")
        {
            return Err(Error::ScriptOrigin);
        }
        if media_url(url.as_str()).is_none() {
            return Err(Error::Invalid);
        }
        if matches!(kind, Resource::ClassicScript | Resource::Module) {
            if let Some(script) = self.scripts.borrow().get(&url) {
                return Ok(ResourceData {
                    body: script,
                    ..Default::default()
                });
            }
        }
        charge(&self.requests.borrow(), 1)?;
        let data = self.handle.block_on(async {
            tokio::time::timeout_at(
                self.deadline.get().into(),
                get(&self.client, url.clone(), Some(&self.page), kind),
            )
            .await
            .map_err(|_| Error::Limit)?
        })?;
        if let Some(expiry) = data.expiry {
            self.scripts
                .borrow_mut()
                .store(url, expiry, data.body.len(), data.body.clone());
        }
        Ok(data)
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
    // Drop the saved JS function before its owning runtime.
    provision: Persistent<Function<'static>>,
    context: Context,
    // Keep each context's native callback data alive as long as its JS functions.
    workers: RefCell<Vec<Context>>,
    host: Rc<Host>,
    location: Url,
}

fn navigate(
    mut host: Rc<Host>,
    mut document: ResourceData,
) -> Result<(Rc<Host>, Page, Vec<String>)> {
    // Landing pages sometimes select a version by assigning location.href.
    // Always discard the old JS realm before evaluating a new document.
    for hop in 0..=3 {
        let page = initialize(host.clone(), document)?;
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
            return Ok((host, page, names));
        }
        if hop == 3 {
            return Err(Error::Limit);
        }
        document = host.fetch(page.location.clone(), Resource::Document)?;
        host = Rc::new(Host {
            page: page.location,
            capabilities: host.capabilities.clone(),
            decoder: host.decoder.clone(),
            eme_profiles: host.eme_profiles.clone(),
            backend: host.backend.clone(),
            eme: Default::default(),
            cookies: host.cookies.clone(),
            xhr: Default::default(),
            sockets: Default::default(),
            scripts: Default::default(),
            presentations: Default::default(),
            client: host.client.clone(),
            handle: host.handle.clone(),
            cancelled: host.cancelled.clone(),
            deadline: host.deadline.clone(),
            requests: host.requests.clone(),
        });
    }
    Err(Error::Limit)
}

impl Page {
    fn dispatch(&self, input: String, body: Option<bytes::Bytes>) -> Result<()> {
        self.prepare_worker()?;
        self.run(|ctx| {
            let dispatch: Function = ctx.globals().get("__dispatch")?;
            let bytes = body
                .map(|v| rquickjs::TypedArray::<u8>::new_copy(ctx.clone(), v))
                .transpose()?;
            Ok(dispatch.call((input, bytes))?)
        })?;
        // Listeners can start promise chains without returning them.
        self.context.with(|ctx| run_media_tasks(&ctx))
    }

    fn run(&self, start: impl for<'js> FnOnce(&Ctx<'js>) -> Result<Promise<'js>>) -> Result<()> {
        let mut pending = self.context.with(|ctx| {
            let promise = start(&ctx)?;
            suspend(&ctx, promise)
        })?;
        while let Some(promise) = pending {
            self.tick()?;
            pending = self
                .context
                .with(|ctx| suspend(&ctx, promise.restore(&ctx)?))?;
        }
        Ok(())
    }

    fn tick(&self) -> Result<()> {
        self.prepare_worker()?;
        self.context.with(|ctx| tick(&ctx, &self.host))
    }
}

// Release the runtime lock while waiting for a worker or another event.
fn suspend<'js>(
    ctx: &Ctx<'js>,
    promise: Promise<'js>,
) -> Result<Option<Persistent<Promise<'static>>>> {
    match promise.finish::<()>() {
        Err(rquickjs::Error::WouldBlock) => Ok(Some(Persistent::save(ctx, promise))),
        other => other.map(|()| None).map_err(Into::into),
    }
}

// A zero delay means media tasks are already runnable.
async fn wait_for_timer(delay: Duration) {
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
}

fn tick(ctx: &Ctx<'_>, host: &Host) -> Result<()> {
    let wait = ctx.eval::<Option<u64>, _>("__delay()")?;
    if wait.is_none()
        && !host.xhr.active()
        && !host.sockets.active()
        && !ctx.eval::<bool, _>(
            "globalThis.__emeActive?.() || globalThis.__frameActive?.() || false",
        )?
    {
        return Err(Error::Script);
    }
    let until = Instant::now() + Duration::from_millis(wait.unwrap_or(8000).min(8000));
    loop {
        if host.expired() {
            return Err(Error::Limit);
        }
        let delay = until.saturating_duration_since(Instant::now());
        // Poll ready network and CDM replies even when media tasks are due.
        // Sleeping for each queued event would add milliseconds per append.
        let event = host.handle.block_on(async {
            tokio::select! {
                biased;
                event = host.next_event() => Some(event),
                _ = wait_for_timer(delay.min(Duration::from_millis(50))) => None,
            }
        });
        if let Some((event, body)) = event {
            let handler: Function = ctx.globals().get("__asyncEvent")?;
            let bytes = body
                .map(|v| rquickjs::TypedArray::<u8>::new_copy(ctx.clone(), v))
                .transpose()?;
            handler.call::<_, ()>((event, bytes))?;
            // A continually ready XHR queue must not starve already due tasks.
            if wait == Some(0) {
                ctx.drain_jobs().map_err(|_| Error::Script)?;
                ctx.eval::<(), _>("__tick()")?;
            }
            break;
        }
        if delay.is_zero() {
            ctx.eval::<(), _>("__tick()")?;
            break;
        }
    }
    run_media_tasks(ctx)
}

// Give each media event its own microtask checkpoint before handing queued
// actions to a player that can answer immediately. Bound the batch so an
// append loop cannot starve timers, network replies or sender commands.
fn run_media_tasks(ctx: &Ctx<'_>) -> Result<()> {
    ctx.drain_jobs().map_err(|_| Error::Script)?;
    let next: Function = ctx.globals().get("__runMediaTask")?;
    for _ in 0..32 {
        if !next.call::<_, bool>(())? {
            break;
        }
        ctx.drain_jobs().map_err(|_| Error::Script)?;
    }
    Ok(())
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
        } else if name != header::AUTHORIZATION
            && name != header::CONTENT_TYPE
            && !name.as_str().starts_with("x-")
        {
            return Err(Error::Invalid);
        }
        let mut value = header::HeaderValue::from_str(&value).map_err(|_| Error::Invalid)?;
        if name == header::AUTHORIZATION {
            value.set_sensitive(true);
        }
        headers.insert(name, value);
    }
    Ok(headers)
}

fn encode_utf8(ctx: Ctx<'_>, value: String) -> rquickjs::Result<rquickjs::TypedArray<'_, u8>> {
    rquickjs::TypedArray::new_copy(ctx, value.as_bytes())
}

fn random_bytes(
    ctx: Ctx<'_>,
    length: u32,
) -> rquickjs::Result<Option<rquickjs::TypedArray<'_, u8>>> {
    if length > 65536 {
        return Ok(None);
    }
    let mut bytes = vec![0; length as usize];
    if getrandom::fill(&mut bytes).is_err() {
        return Ok(None);
    }
    rquickjs::TypedArray::new_copy(ctx, &bytes).map(Some)
}

fn install_primitives(ctx: &Ctx<'_>, secure: bool) -> rquickjs::Result<()> {
    ctx.globals().set("isSecureContext", secure)?;
    ctx.globals()
        .set("__randomBytes", Function::new(ctx.clone(), random_bytes)?)?;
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
        .set("__url", Function::new(ctx.clone(), parse_url)?)?;
    ctx.globals()
        .set("__encodeUtf8", Function::new(ctx.clone(), encode_utf8)?)?;
    ctx.globals().set(
        "__utf8Prefix",
        Function::new(ctx.clone(), |text: String, capacity: usize| {
            text[..text.floor_char_boundary(capacity)]
                .encode_utf16()
                .count()
        })?,
    )?;
    ctx.globals().set(
        "__decodeUtf8",
        Function::new(ctx.clone(), |encoded: String| {
            STANDARD
                .decode(encoded)
                .ok()
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        })?,
    )?;
    ctx.globals().set(
        "__decodeChunk",
        Function::new(ctx.clone(), |data: String, stream: bool, fatal: bool| {
            let bytes = STANDARD.decode(data).ok()?;
            let mut rest = bytes.as_slice();
            let mut end = bytes.len();
            while let Err(error) = std::str::from_utf8(rest) {
                rest = &rest[error.valid_up_to()..];
                if stream && error.error_len().is_none() {
                    end -= rest.len();
                    break;
                }
                if fatal {
                    return None;
                }
                rest = &rest[error.error_len().unwrap_or(rest.len())..];
            }
            Some(rquickjs::prelude::List((
                bytes.len() - end,
                String::from_utf8_lossy(&bytes[..end]).into_owned(),
            )))
        })?,
    )?;
    ctx.eval::<(), _>(include_str!("media_idl.js"))?;
    if secure {
        crypto::install(ctx)?;
    }
    Ok(())
}

fn install_web(ctx: &Ctx<'_>, host: &Rc<Host>) -> rquickjs::Result<()> {
    install_primitives(ctx, secure_context(&host.page))?;
    let xhr = host.clone();
    ctx.globals().set(
        "__xhrStart",
        Function::new(
            ctx.clone(),
            move |id: u32,
                  raw: String,
                  fields: String,
                  body: Option<String>,
                  binary: bool,
                  options: rquickjs::Object<'_>| {
                let (Ok(mode), Ok(redirect), Ok(cache)) = (
                    options.get::<_, String>("credentials"),
                    options.get::<_, String>("redirect"),
                    options.get::<_, String>("cache"),
                ) else {
                    return false;
                };
                let Ok(bytes) = body.map(|s| STANDARD.decode(s)).transpose() else {
                    return false;
                };
                xhr.xhr
                    .start(
                        &xhr, id, &raw, &fields, bytes, &mode, binary, &redirect, &cache,
                    )
                    .is_ok()
            },
        )?,
    )?;
    let xhr = host.clone();
    ctx.globals().set(
        "__xhrAbort",
        Function::new(ctx.clone(), move |id: u32| xhr.xhr.abort(id))?,
    )?;
    ctx.eval::<(), _>(include_str!("../vendor/web-streams-polyfill/polyfill.js"))?;
    let scripts = host.clone();
    ctx.globals().set(
        "__script",
        Function::new(ctx.clone(), move |src: String| {
            let url = scripts.page.join(&src).ok()?;
            scripts.read(url, Resource::Module).ok()
        })?,
    )?;
    Ok(())
}

fn secure_context(page: &Url) -> bool {
    page.scheme() == "https"
        || (page.scheme() == "http"
            && match page.host() {
                Some(url::Host::Domain(host)) => {
                    let host = host.strip_suffix('.').unwrap_or(host);
                    host == "localhost" || host.ends_with(".localhost")
                }
                Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
                Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
                None => false,
            })
}

#[test]
fn eme_requires_a_secure_document_or_loopback() {
    for (url, allowed) in [
        ("https://receiver.example", true),
        ("http://127.0.0.1:8080", true),
        ("http://[::1]", true),
        ("http://fixture.localhost", true),
        ("http://localhost.example", false),
        ("http://receiver.example", false),
        ("http://192.168.1.1", false),
    ] {
        assert_eq!(secure_context(&Url::parse(url).unwrap()), allowed);
    }
}

fn load_document(host: Rc<Host>, data: ResourceData) -> Result<Page> {
    let rt = Runtime::new()?;
    rt.set_memory_limit(64 * 1024 * 1024);
    rt.set_max_stack_size(2 * 1024 * 1024);
    let guard = host.clone();
    rt.set_interrupt_handler(Some(Box::new(move || guard.expired())));
    rt.set_loader(Imports(host.clone()), Imports(host.clone()));
    let context = Context::full(&rt)?;
    let document = Html::parse_document(&data.body);
    let allowed = data.media_policy.enabled();
    let provision = context.with(|ctx| -> Result<_> {
        let location = rquickjs::Object::new(ctx.clone())?;
        location.set("href", host.page.as_str())?;
        ctx.globals().set("location", location)?;
        mse::install(&ctx, &host)?;
        install_web(&ctx, &host)?;
        ctx.globals()
            .set("__capabilities", host.capabilities.as_str())?;
        let elements = elements(&document)?;
        ctx.globals().set("__elements", elements)?;
        data.media_policy.clone().install(&ctx)?;
        ctx.eval::<(), _>(include_str!("browser.js"))?;
        socket::install(&ctx, &host)?;
        ctx.eval::<(), _>(include_str!("timers.js"))?;
        ctx.eval::<(), _>(include_str!("fetch.js"))?;
        ctx.eval::<(), _>(include_str!("messaging.js"))?;
        frame::install(&ctx, host.clone(), data.media_policy)?;
        let secure = secure_context(&host.page);
        if secure {
            let scripts = host.clone();
            ctx.globals().set(
                "__serviceScript",
                Function::new(ctx.clone(), move |src: String| {
                    let url = scripts.page.join(&src).ok()?;
                    scripts.read(url, Resource::ServiceWorker).ok()
                })?,
            )?;
        }
        ctx.eval::<(), _>(include_str!("service.js"))?;
        ctx.eval::<(), _>(include_str!("dedicated.js"))?;
        ctx.eval::<(), _>(include_str!("events.js"))?;
        ctx.eval::<(), _>(include_str!("stats.js"))?;
        ctx.eval::<(), _>(include_str!("tracks.js"))?;
        ctx.eval::<(), _>(include_str!("breaks.js"))?;
        ctx.eval::<(), _>(include_str!("queue.js"))?;
        ctx.eval::<(), _>(include_str!("media_tracks.js"))?;
        ctx.eval::<(), _>(include_str!("text_tracks.js"))?;
        ctx.eval::<(), _>(include_str!("managed_mse.js"))?;
        ctx.eval::<(), _>(include_str!("chunks.js"))?;
        ctx.eval::<(), _>(include_str!("mse.js"))?;
        let fire: Function = ctx.globals().get("__fireEvent")?;
        let decoder = host.decoder.clone();
        ctx.globals().set(
            "__codecSupport",
            Function::new(ctx.clone(), move |codec: String, video: bool| {
                decoder.supports_media_codec(&codec, video)
            })?,
        )?;
        ctx.globals()
            .set("__trackMime", Function::new(ctx.clone(), track_mime)?)?;
        ctx.eval::<(), _>(include_str!("media_capabilities.js"))?;
        let provide: Function = ctx.eval(include_str!("receiver.js"))?;
        if secure {
            eme::install(&ctx, &host, fire, allowed, None)?;
        }
        ctx.globals().remove("__exposeMedia")?;
        ctx.globals().remove("__mediaBytes")?;
        Ok(Persistent::save(&ctx, provide))
    })?;
    let page = Page {
        provision,
        context,
        host: host.clone(),
        workers: Default::default(),
        location: host.page.clone(),
    };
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
            if url.host_str() == Some("www.gstatic.com") && url.path().starts_with("/cast/sdk/") {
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
            page.run(|ctx| {
                Module::evaluate(ctx.clone(), url.as_str(), source)
                    .map_err(|_| Error::Startup(i + 1))
            })?;
        } else {
            let mut options = rquickjs::context::EvalOptions::default();
            options.strict = false;
            page.context
                .with(|ctx| ctx.eval_with_options::<(), _>(source, options))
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
            page.context.with(|ctx| ctx.eval::<(), _>(script))?;
        }
    }
    page.run(|ctx| Ok(ctx.eval("__loaded()")?))?;
    page.context
        .with(|ctx| ctx.drain_jobs().map_err(|_| Error::Script))?;
    Ok(page)
}

fn initialize(host: Rc<Host>, document: ResourceData) -> Result<Page> {
    let mut page = load_document(host.clone(), document)?;
    // Network chunks have arbitrary sizes. Bound bootstrap by the launch
    // deadline and byte budget, not by the number of callback events.
    while !host.expired() {
        let done = page.context.with(|ctx| -> Result<bool> {
            Ok(
                ctx.eval::<bool, _>("__started() || location.href!==document.URL")?
                    || (!host.xhr.active()
                        && !host.sockets.active()
                        && !ctx.eval::<bool, _>(
                            "globalThis.__emePending?.() || globalThis.__framePending?.() || false",
                        )?
                        && ctx
                            .eval::<Option<u64>, _>("__delay()")?
                            .is_none_or(|ms| ms > 2000)),
            )
        })?;
        if done {
            break;
        }
        page.tick()?;
    }
    if page
        .context
        .with(|ctx| ctx.eval::<bool, _>("location.href === document.URL"))?
    {
        page.run(|ctx| Ok(ctx.eval("__ready()")?))?;
    } else {
        let href: String = page.context.with(|ctx| ctx.eval("location.href"))?;
        page.location = host.page.join(&href).map_err(|_| Error::Invalid)?;
    }
    Ok(page)
}

/// Media Capabilities describes one track per dictionary, unlike a muxed
/// SourceBuffer. Use the same WHATWG MIME parser as EME.
fn parse_track_mime(content_type: &str, kind: &str) -> Option<data_url::mime::Mime> {
    if content_type.trim_end().ends_with(';') {
        return None;
    }
    let media: data_url::mime::Mime = content_type.parse().ok()?;
    if media.type_ != kind && media.type_ != "application" {
        return None;
    }
    if matches!(
        media.subtype.as_str(),
        "mp4" | "webm" | "ogg" | "x-matroska"
    ) {
        let codec = media.get_parameter("codecs")?.trim();
        if media.parameters.len() != 1 || codec.is_empty() || codec.contains(',') {
            return None;
        }
        // A video container can hold audio, but this query asks about
        // exactly one track. Its codec must match the requested kind.
        let family = codec.split('.').next()?.to_ascii_lowercase();
        match family.as_str() {
            "mp4a" | "opus" | "vorbis" | "flac" | "ac-3" | "ec-3" | "iamf" | "mp3"
                if kind != "audio" =>
            {
                return None
            }
            "avc1" | "avc3" | "hev1" | "hvc1" | "vp8" | "vp9" | "vp08" | "vp09" | "av01"
            | "theora"
                if kind != "video" =>
            {
                return None
            }
            _ => {}
        }
    } else if !media.parameters.is_empty() {
        return None;
    }
    Some(media)
}

fn track_mime(content_type: String, kind: String) -> Option<Vec<String>> {
    let media = parse_track_mime(&content_type, &kind)?;
    let codec = media
        .get_parameter("codecs")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    Some(vec![media.to_string(), codec])
}
