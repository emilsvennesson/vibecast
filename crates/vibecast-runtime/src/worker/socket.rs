//! Document-owned WebSockets. The JS thread never waits for a socket write.
use super::{charge, snapshot, Host, Result, TIME};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use rquickjs::{Ctx, Function, TypedArray};
use serde_json::json;
use std::{cell::RefCell, collections::HashMap, rc::Rc};
use tokio::{
    sync::{mpsc, Mutex},
    task::JoinHandle,
    time::timeout,
};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{
        client::IntoClientRequest,
        protocol::{CloseFrame, WebSocketConfig},
        Message,
    },
};
use url::Url;

const LIMIT: usize = 512 * 1024;
type Event = (String, Option<Bytes>);

struct Connection {
    send: mpsc::Sender<Message>,
    task: JoinHandle<()>,
}
impl Drop for Connection {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(super) struct Sockets {
    open: RefCell<HashMap<u32, Connection>>,
    events: mpsc::Sender<Event>,
    incoming: Mutex<mpsc::Receiver<Event>>,
}

impl Default for Sockets {
    fn default() -> Self {
        let (events, incoming) = mpsc::channel(8);
        Self {
            open: Default::default(),
            events,
            incoming: Mutex::new(incoming),
        }
    }
}

impl Sockets {
    pub(super) fn active(&self) -> bool {
        !self.open.borrow().is_empty()
    }

    pub(super) async fn next(&self) -> Event {
        self.incoming
            .lock()
            .await
            .recv()
            .await
            .expect("host owns sender")
    }

    fn start(&self, host: &Host, id: u32, raw: String, protocols: String) -> bool {
        let mut open = self.open.borrow_mut();
        if open.len() >= 4
            || open.contains_key(&id)
            || raw.len() > 8192
            || protocols.len() > 1024
            || host.expired()
            || charge(&host.requests.borrow(), 1).is_err()
        {
            return false;
        }
        let Ok(url) = Url::parse(&raw) else {
            return false;
        };
        if !matches!(url.scheme(), "ws" | "wss")
            || url.fragment().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
            || (host.page.scheme() == "https" && url.scheme() == "ws")
        {
            return false;
        }
        let Ok(mut request) = url.as_str().into_client_request() else {
            return false;
        };
        let Ok(origin) = host.page.origin().ascii_serialization().parse() else {
            return false;
        };
        request.headers_mut().insert(http::header::ORIGIN, origin);
        if let Ok(profile) = serde_json::from_str::<serde_json::Value>(&host.capabilities) {
            if let Some(agent) = profile["userAgent"].as_str().and_then(|s| s.parse().ok()) {
                request
                    .headers_mut()
                    .insert(http::header::USER_AGENT, agent);
            }
        }
        if !protocols.is_empty() {
            let Ok(value) = protocols.parse() else {
                return false;
            };
            request
                .headers_mut()
                .insert(http::header::SEC_WEBSOCKET_PROTOCOL, value);
        }
        let (send, mut recv) = mpsc::channel::<Message>(8);
        let events = self.events.clone();
        let task = host.handle.spawn(async move {
            let result = exchange(id, request, &events, &mut recv).await;
            let clean = result.is_some();
            let (code, reason) = result
                .flatten()
                .map(|f| (u16::from(f.code), f.reason.to_string()))
                .unwrap_or((if clean { 1005 } else { 1006 }, String::new()));
            let event = json!({"type":"socket","id":id,"kind":"close",
                "code":code,"reason":reason,"wasClean":clean});
            let _ = events.send((event.to_string(), None)).await;
        });
        open.insert(id, Connection { send, task });
        true
    }

    fn send(&self, id: u32, message: Message) -> bool {
        self.open
            .borrow()
            .get(&id)
            .is_some_and(|c| c.send.try_send(message).is_ok())
    }
}

// None means abnormal closure. A normal peer close may omit the close frame payload.
async fn exchange(
    id: u32,
    request: http::Request<()>,
    events: &mpsc::Sender<Event>,
    recv: &mut mpsc::Receiver<Message>,
) -> Option<Option<CloseFrame>> {
    let config = WebSocketConfig::default()
        .read_buffer_size(8192)
        .write_buffer_size(8192)
        .max_message_size(Some(LIMIT))
        .max_frame_size(Some(LIMIT));
    let connect = connect_async_with_config(request, Some(config), false);
    let (mut socket, response) = timeout(TIME, connect).await.ok()?.ok()?;
    let protocol = response
        .headers()
        .get(http::header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let open = json!({"type":"socket","id":id,"kind":"open","protocol":protocol});
    events.send((open.to_string(), None)).await.ok()?;
    let mut closing = None;
    loop {
        let event = tokio::select! {
            outgoing = recv.recv(), if closing.is_none() => {
                let msg = outgoing?;
                let size = msg.len();
                let close = msg.is_close();
                timeout(TIME, socket.send(msg)).await.ok()?.ok()?;
                if close {
                    closing = Some(tokio::time::Instant::now() + TIME);
                    continue;
                }
                (json!({"type":"socket","id":id,"sent":size}), None)
            },
            incoming = socket.next() => match incoming?.ok()? {
                Message::Text(text) =>
                    (json!({"type":"socket","id":id,"kind":"text"}), Some(text.into())),
                Message::Binary(bytes) =>
                    (json!({"type":"socket","id":id,"kind":"binary"}), Some(bytes)),
                Message::Close(frame) => {
                    // Tungstenite queues the peer's close acknowledgement.
                    let _ = timeout(TIME, socket.flush()).await;
                    return Some(frame);
                }
                Message::Ping(_) => {
                    timeout(TIME, socket.flush()).await.ok()?.ok()?;
                    continue;
                }
                _ => continue,
            },
            _ = async { tokio::time::sleep_until(closing?).await; Some(()) },
                if closing.is_some() => return None,
        };
        events.send((event.0.to_string(), event.1)).await.ok()?;
    }
}

pub(super) fn install(ctx: &Ctx<'_>, host: &Rc<Host>) -> Result<()> {
    let h = host.clone();
    let connect = Function::new(
        ctx.clone(),
        move |id: u32, url: String, protocols: String| h.sockets.start(&h, id, url, protocols),
    )?;
    let h = host.clone();
    let send = Function::new(
        ctx.clone(),
        move |id: u32, view: TypedArray<'_, u8>, binary: bool| {
            let Ok(bytes) = snapshot::bounded(&view, LIMIT) else {
                return false;
            };
            let message = if binary {
                Message::Binary(bytes.into())
            } else {
                let Ok(text) = String::from_utf8(bytes) else {
                    return false;
                };
                Message::Text(text.into())
            };
            h.sockets.send(id, message)
        },
    )?;
    let h = host.clone();
    let close = Function::new(ctx.clone(), move |id: u32, code: u16, reason: String| {
        let frame = (code != 0).then(|| CloseFrame {
            code: code.into(),
            reason: reason.into(),
        });
        h.sockets.send(id, Message::Close(frame))
    })?;
    let h = host.clone();
    let release = Function::new(ctx.clone(), move |id: u32| {
        h.sockets.open.borrow_mut().remove(&id);
    })?;
    let install: Function = ctx.eval(include_str!("socket.js"))?;
    install.call::<_, ()>((connect, send, close, release))?;
    Ok(())
}
