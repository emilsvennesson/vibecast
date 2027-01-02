//! Each socket owns a disjoint namespace of document handles. CDM replies
//! must reach a waiting launch even before the Cast session becomes active.
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use vibecast_player_api::eme::{
    backend::{Backend, Connection, Operation, Reply},
    Profile,
};

type Routes = Arc<Mutex<HashMap<String, mpsc::Sender<Reply>>>>;

pub(super) struct Endpoint {
    profiles: Vec<Profile>,
    next_id: AtomicU64,
    routes: Routes,
    out: mpsc::WeakSender<String>,
}

impl Endpoint {
    pub fn new(profiles: Vec<Profile>, out: &mpsc::Sender<String>) -> Self {
        Self {
            profiles,
            next_id: AtomicU64::new(1),
            routes: Default::default(),
            out: out.downgrade(),
        }
    }

    pub fn deliver(&self, id: &str, reply: Reply) {
        let mut routes = self.routes.lock().unwrap();
        if let Some(tx) = routes.get(id) {
            // A stalled document must not block other socket traffic.
            if tx.try_send(reply).is_err() {
                routes.remove(id);
            }
        }
    }

    pub fn disconnect(&self) {
        self.routes.lock().unwrap().clear();
    }
}

impl Backend for Endpoint {
    fn profiles(&self) -> &[Profile] {
        &self.profiles
    }
    fn open(&self, origin: &str) -> Option<Box<dyn Connection>> {
        let out = self.out.upgrade()?;
        // Keep room for teardown even if playback traffic fills the socket queue.
        let release = out.clone().try_reserve_owned().ok()?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed).to_string();
        let (tx, rx) = mpsc::channel(32);
        self.routes.lock().unwrap().insert(id.clone(), tx);
        Some(Box::new(Document {
            id,
            origin: origin.to_owned(),
            out,
            release: Some(release),
            routes: self.routes.clone(),
            rx: tokio::sync::Mutex::new(rx),
        }))
    }
}

struct Document {
    id: String,
    origin: String,
    routes: Routes,
    out: mpsc::Sender<String>,
    release: Option<mpsc::OwnedPermit<String>>,
    rx: tokio::sync::Mutex<mpsc::Receiver<Reply>>,
}

#[async_trait::async_trait]
impl Connection for Document {
    fn document_id(&self) -> &str {
        &self.id
    }

    fn send(&self, request_id: u32, operation: Operation) -> bool {
        if !self.routes.lock().unwrap().contains_key(&self.id) {
            return false;
        }
        let message = serde_json::json!({"type":"eme","documentId":self.id,"origin":self.origin,
            "requestId":request_id,"operation":operation});
        self.out.try_send(message.to_string()).is_ok()
    }
    async fn next(&self) -> Option<Reply> {
        self.rx.lock().await.recv().await
    }
}

impl Drop for Document {
    fn drop(&mut self) {
        self.routes.lock().unwrap().remove(&self.id);
        let release = serde_json::json!({"type":"emeRelease","documentId":self.id});
        if let Some(permit) = self.release.take() {
            permit.send(release.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vibecast_player_api::eme::backend::Outcome;

    fn done(request_id: u32) -> Reply {
        Reply {
            request_id,
            result: Outcome::Done,
        }
    }

    #[tokio::test]
    async fn replies_are_isolated_by_socket_and_document() {
        let (out, _rx) = mpsc::channel(8);
        let first = Endpoint::new(vec![], &out);
        let second = Endpoint::new(vec![], &out);
        let a = first.open("https://example.org").unwrap();
        let b = first.open("https://example.org").unwrap();
        let c = second.open("https://example.org").unwrap();
        first.deliver("2", done(2));
        second.deliver("1", done(3));
        first.deliver("1", done(1));
        first.disconnect();
        second.disconnect();
        for (port, expected) in [(a, 1), (b, 2), (c, 3)] {
            assert_eq!(port.next().await.unwrap().request_id, expected);
            assert!(port.next().await.is_none());
        }
    }

    #[tokio::test]
    async fn release_survives_backpressure() {
        let (out, mut rx) = mpsc::channel(2);
        let endpoint = Endpoint::new(vec![], &out);
        let port = endpoint.open("https://example.org").unwrap();
        out.try_send("busy".into()).unwrap();
        assert_eq!(out.capacity(), 0);
        drop(port);
        assert_eq!(rx.recv().await.unwrap(), "busy");
        let release: serde_json::Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(
            release,
            serde_json::json!({"type":"emeRelease","documentId":"1"})
        );
    }
}
