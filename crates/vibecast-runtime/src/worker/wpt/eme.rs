//! Test-only EME control endpoint. No key installation or decoding.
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

pub(super) struct Player(pub Vec<Profile>);

impl Backend for Player {
    fn profiles(&self) -> &[Profile] {
        &self.0
    }

    fn open(&self, _: &str) -> Option<Box<dyn Connection>> {
        let (tx, rx) = mpsc::channel(64);
        Some(Box::new(Port {
            tx,
            rx: Mutex::new(rx),
        }))
    }
}

struct Port {
    tx: mpsc::Sender<Reply>,
    rx: Mutex<mpsc::Receiver<Reply>>,
}

fn license_request(data: &str) -> Option<String> {
    let json: serde_json::Value = serde_json::from_slice(&STANDARD.decode(data).ok()?).ok()?;
    let kids = json.get("kids")?.as_array()?;
    if kids.is_empty() {
        return None;
    }
    for kid in kids {
        if URL_SAFE_NO_PAD.decode(kid.as_str()?).ok()?.is_empty() {
            return None;
        }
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
        let mut event = None;
        let result = match op {
            Operation::CreateMediaKeys { .. } | Operation::SetMediaKeys { .. } => Outcome::Done,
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
                init_data_type,
                init_data,
                ..
            } if init_data_type == "keyids" => {
                let Some(message) = license_request(&init_data) else {
                    return self
                        .tx
                        .try_send(Reply {
                            request_id,
                            result: Outcome::Error(Failure::TypeError),
                        })
                        .is_ok();
                };
                event = Some(SessionEvent::Message {
                    handle,
                    message_type: vibecast_eme::backend::MessageType::LicenseRequest,
                    message,
                });
                Outcome::Session(format!("fixture-{handle}"))
            }
            Operation::Close { handle } => {
                event = Some(SessionEvent::Closed {
                    handle,
                    reason: CloseReason::ClosedByApplication,
                });
                Outcome::Done
            }
            _ => Outcome::Error(Failure::NotSupportedError),
        };
        self.tx.try_send(Reply { request_id, result }).is_ok()
            && event.is_none_or(|event| {
                self.tx
                    .try_send(Reply {
                        request_id: 0,
                        result: Outcome::Event(event),
                    })
                    .is_ok()
            })
    }

    async fn next(&self) -> Option<Reply> {
        self.rx.lock().await.recv().await
    }
}
