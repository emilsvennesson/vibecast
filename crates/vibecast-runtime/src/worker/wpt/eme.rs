//! Test-only EME control endpoint. Only the WPT player handles public Clear Key fixtures.
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine as _,
};
use tokio::sync::{mpsc, Mutex};
use vibecast_eme::{
    backend::{
        Backend, CloseReason, Connection, Failure, KeyStatus, Operation, Outcome, Reply,
        SessionEvent,
    },
    Profile,
};

use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex as Lock},
};

type Keys = BTreeMap<Vec<u8>, [u8; 16]>;

#[derive(Default)]
struct State {
    attachments: BTreeMap<u32, u32>,
    sessions: BTreeMap<u32, (u32, Keys)>,
    sender: Option<mpsc::WeakSender<Reply>>,
}

pub(super) struct Player {
    profiles: Vec<Profile>,
    state: Arc<Lock<State>>,
}

impl Player {
    pub fn new(profiles: Vec<Profile>) -> Self {
        Self {
            profiles,
            state: Default::default(),
        }
    }

    pub fn ready(&self) -> bool {
        self.state
            .lock()
            .unwrap()
            .sender
            .as_ref()
            .and_then(mpsc::WeakSender::upgrade)
            .is_some_and(|tx| tx.capacity() < tx.max_capacity())
    }

    pub fn waiting(&self, attachment: &Value, has_current_data: bool) -> Option<()> {
        let [element_id, keys_id]: [u32; 2] = serde_json::from_value(attachment.clone()).ok()?;
        let state = self.state.lock().unwrap();
        if state.attachments.get(&element_id) != Some(&keys_id) {
            return None;
        }
        state
            .sender
            .as_ref()?
            .upgrade()?
            .try_send(Reply {
                request_id: 0,
                result: Outcome::Event(SessionEvent::WaitingForKey {
                    element_id,
                    keys_id,
                    has_current_data,
                }),
            })
            .ok()
    }

    pub fn key(&self, attachment: &Value, id: uuid::Uuid) -> Option<[u8; 16]> {
        let [element, owner]: [u32; 2] = serde_json::from_value(attachment.clone()).ok()?;
        let state = self.state.lock().unwrap();
        if state.attachments.get(&element) != Some(&owner) {
            return None;
        }
        state
            .sessions
            .values()
            .filter(|(keys_id, _)| *keys_id == owner)
            .find_map(|(_, keys)| keys.get(id.as_bytes().as_slice()).copied())
    }
}

fn license(response: &str) -> Option<Keys> {
    // Bound the synthetic CDM's temporary license input.
    let bytes = STANDARD.decode(response).ok()?;
    if bytes.len() > 64 * 1024 {
        return None;
    }
    let json: Value = serde_json::from_slice(&bytes).ok()?;
    let entries = json.get("keys")?.as_array()?;
    if entries.is_empty() || json.get("type").is_some_and(|t| t != "temporary") {
        return None;
    }
    let mut keys = Keys::new();
    for entry in entries {
        if entry["kty"] != "oct" {
            return None;
        }
        let id = URL_SAFE_NO_PAD.decode(entry["kid"].as_str()?).ok()?;
        if id.is_empty() || id.len() > 512 {
            return None;
        }
        let key = URL_SAFE_NO_PAD.decode(entry["k"].as_str()?).ok()?;
        keys.insert(id, key.try_into().ok()?);
    }
    Some(keys)
}

impl Backend for Player {
    fn profiles(&self) -> &[Profile] {
        &self.profiles
    }

    fn open(&self, _: &str) -> Option<Box<dyn Connection>> {
        let (tx, rx) = mpsc::channel(64);
        self.state.lock().unwrap().sender = Some(tx.downgrade());
        Some(Box::new(Port {
            state: self.state.clone(),
            tx,
            rx: Mutex::new(rx),
        }))
    }
}

struct Port {
    state: Arc<Lock<State>>,
    tx: mpsc::Sender<Reply>,
    rx: Mutex<mpsc::Receiver<Reply>>,
}

// Clear Key uses the Common SystemID in version 1 PSSH boxes.
fn common_ids(mut data: &[u8]) -> Option<Vec<String>> {
    use mp4_atom::{Decode, Header};
    const COMMON: u128 = 0x1077efec_c0b2_4d02_ace3_3c1e52e2fb4b;
    let mut ids = Vec::new();
    while !data.is_empty() {
        let header = Header::decode(&mut data).ok()?;
        if <[u8; 4]>::from(header.kind) != *b"pssh" {
            return None;
        }
        let (mut body, rest) = data.split_at_checked(header.size?)?;
        data = rest;
        let version = u32::decode(&mut body).ok()?;
        let system = <[u8; 16]>::decode(&mut body).ok()?;
        if u128::from_be_bytes(system) != COMMON || version != 0x01000000 || !ids.is_empty() {
            continue;
        }
        let count = u32::decode(&mut body).ok()? as usize;
        let (kids, mut tail) = body.split_at_checked(count.checked_mul(16)?)?;
        let size = u32::decode(&mut tail).ok()? as usize;
        if size != tail.len() {
            return None;
        }
        ids.extend(kids.chunks_exact(16).map(|id| URL_SAFE_NO_PAD.encode(id)));
    }
    Some(ids)
}

fn license_request(kind: &str, data: &str) -> Option<String> {
    let bytes = STANDARD.decode(data).ok()?;
    if bytes.len() > 64 * 1024 {
        return None;
    }
    let kids = match kind {
        "keyids" => {
            let json: Value = serde_json::from_slice(&bytes).ok()?;
            let ids: Vec<String> = serde_json::from_value(json.get("kids")?.clone()).ok()?;
            for kid in &ids {
                if !(1..=512).contains(&URL_SAFE_NO_PAD.decode(kid).ok()?.len()) {
                    return None;
                }
            }
            ids
        }
        "cenc" => common_ids(&bytes)?,
        _ => return None,
    };
    if kids.is_empty() {
        return None;
    }
    let request = serde_json::json!({"kids":kids,"type":"temporary"});
    Some(STANDARD.encode(request.to_string()))
}

#[async_trait::async_trait]
impl Connection for Port {
    fn document_id(&self) -> &str {
        "wpt"
    }

    fn send(&self, request_id: u32, op: Operation) -> bool {
        let mut state = self.state.lock().unwrap();
        let mut event = None;
        let result = match op {
            Operation::CreateMediaKeys { .. } => Outcome::Done,
            Operation::SetMediaKeys {
                element_id,
                keys_id,
            } => {
                if let Some(keys_id) = keys_id {
                    state.attachments.insert(element_id, keys_id);
                } else {
                    state.attachments.remove(&element_id);
                }
                Outcome::Done
            }
            Operation::SetServerCertificate { .. } => Outcome::Certificate(false),
            // The synthetic output has no HDCP capability.
            Operation::GetStatusForPolicy {
                min_hdcp_version, ..
            } => Outcome::Policy(if min_hdcp_version.is_empty() {
                KeyStatus::Usable
            } else {
                KeyStatus::OutputRestricted
            }),
            Operation::GenerateRequest {
                handle,
                keys_id,
                init_data_type,
                init_data,
                session_type: vibecast_eme::backend::SessionType::Temporary,
            } => {
                let Some(message) = license_request(&init_data_type, &init_data) else {
                    return self
                        .tx
                        .try_send(Reply {
                            request_id,
                            result: Outcome::Error(Failure::TypeError),
                        })
                        .is_ok();
                };
                state.sessions.insert(handle, (keys_id, Keys::new()));
                event = Some(SessionEvent::Message {
                    handle,
                    message_type: vibecast_eme::backend::MessageType::LicenseRequest,
                    message,
                });
                Outcome::Session(format!("fixture-{handle}"))
            }
            Operation::Update { handle, response } => {
                match (state.sessions.get_mut(&handle), license(&response)) {
                    (Some((_, keys)), Some(additions)) => {
                        keys.extend(additions);
                        event = Some(SessionEvent::Statuses {
                            handle,
                            entries: keys
                                .keys()
                                .map(|id| (STANDARD.encode(id), KeyStatus::Usable))
                                .collect(),
                        });
                        Outcome::Done
                    }
                    (None, _) => Outcome::Error(Failure::InvalidStateError),
                    _ => Outcome::Error(Failure::TypeError),
                }
            }
            Operation::Close { handle } => {
                state.sessions.remove(&handle);
                event = Some(SessionEvent::Closed {
                    handle,
                    reason: CloseReason::ClosedByApplication,
                });
                Outcome::Done
            }
            _ => Outcome::Error(Failure::NotSupportedError),
        };
        let reply = Reply { request_id, result };
        let Some(event) = event else {
            return self.tx.try_send(reply).is_ok();
        };
        // The key status map is observable as soon as update() resolves.
        // Session creation must resolve before its first message.
        let first = matches!(event, SessionEvent::Statuses { .. });
        let event = Reply {
            request_id: 0,
            result: Outcome::Event(event),
        };
        let ordered = if first {
            [event, reply]
        } else {
            [reply, event]
        };
        ordered
            .into_iter()
            .all(|item| self.tx.try_send(item).is_ok())
    }

    async fn next(&self) -> Option<Reply> {
        self.rx.lock().await.recv().await
    }
}

#[test]
fn fixture_keys_require_a_live_session_and_matching_attachment() {
    use serde_json::json;
    let player = Player::new(vec![]);
    let port = player.open("http://localhost").unwrap();
    let id = uuid::Uuid::nil();
    let kid = URL_SAFE_NO_PAD.encode(id.as_bytes());
    let attachment = json!([1, 2]);
    let attach = |keys_id| Operation::SetMediaKeys {
        element_id: 1,
        keys_id,
    };
    assert!(port.send(1, attach(Some(2))));
    assert!(port.send(
        2,
        Operation::GenerateRequest {
            handle: 3,
            keys_id: 2,
            session_type: vibecast_eme::backend::SessionType::Temporary,
            init_data_type: "keyids".into(),
            init_data: STANDARD.encode(json!({"kids":[kid]}).to_string()),
        }
    ));
    let entry = json!({"kid":kid,"kty":"oct","k":URL_SAFE_NO_PAD.encode([0;16])});
    let update = |keys: Value| Operation::Update {
        handle: 3,
        response: STANDARD.encode(json!({"keys":keys}).to_string()),
    };
    assert!(port.send(3, update(json!([entry, {}]))));
    assert!(player.key(&attachment, id).is_none());
    assert!(port.send(4, update(json!([entry]))));
    assert!(player.key(&attachment, id).is_some());
    assert!(player.key(&json!([4, 2]), id).is_none());
    assert!(port.send(5, attach(None)));
    assert!(player.key(&attachment, id).is_none());
    assert!(port.send(6, attach(Some(5))));
    assert!(player.key(&json!([1, 5]), id).is_none());
    assert!(port.send(7, attach(Some(2))));
    assert!(player.key(&attachment, id).is_some());
    assert!(port.send(8, Operation::Close { handle: 3 }));
    assert!(player.key(&attachment, id).is_none());
}
