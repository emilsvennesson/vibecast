//! Direct CDM control for one receiver document. Binary inputs are opaque
//! base64 strings. Do not derive Debug for commands carrying binary data.
use crate::{Configuration, Profile};
use serde::{Deserialize, Serialize};

/// A media element with an acknowledged MediaKeys attachment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    pub document_id: String,
    pub element_id: u32,
    pub keys_id: u32,
}

/// A player can offer direct sessions independently of its license proxy.
pub trait Backend: Send + Sync {
    fn profiles(&self) -> &[Profile];
    fn open(&self, origin: &str) -> Option<Box<dyn Connection>>;
}

/// The connection owns the document's handles. Dropping it releases them.
/// Receiving must be cancellation safe, including when a timer wins a race.
#[async_trait::async_trait]
pub trait Connection {
    /// Local to this player's transport. Used to correlate media loads.
    fn document_id(&self) -> &str;
    fn send(&self, request_id: u32, operation: Operation) -> bool;
    async fn next(&self) -> Option<Reply>;
}

#[derive(Serialize, Deserialize)]
#[serde(
    tag = "name",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Operation {
    GenerateRequest {
        keys_id: u32,
        handle: u32,
        session_type: SessionType,
        init_data_type: String,
        init_data: String,
    },
    Load {
        keys_id: u32,
        handle: u32,
        session_id: String,
    },
    Update {
        handle: u32,
        response: String,
    },
    Close {
        handle: u32,
    },
    Remove {
        handle: u32,
    },
    CreateMediaKeys {
        keys_id: u32,
        key_system: String,
        configuration: Configuration,
    },
    SetMediaKeys {
        element_id: u32,
        keys_id: Option<u32>,
    },
    SetServerCertificate {
        keys_id: u32,
        certificate: String,
    },
    GetStatusForPolicy {
        keys_id: u32,
        min_hdcp_version: String,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reply {
    pub request_id: u32,
    pub result: Outcome,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "camelCase")]
pub enum Outcome {
    Done,
    Session(String),
    Loaded(bool),
    /// Unsolicited events use request ID zero, never a command ID.
    Event(SessionEvent),
    Certificate(bool),
    Policy(KeyStatus),
    Error(Failure),
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KeyStatus {
    Usable,
    OutputRestricted,
    OutputDownscaled,
    StatusPending,
    InternalError,
    Expired,
    Released,
    UsableInFuture,
}

#[derive(Serialize, Deserialize)]
pub enum Failure {
    NotSupportedError,
    InvalidStateError,
    QuotaExceededError,
    TypeError,
    NotAllowedError,
    AbortError,
    OperationError,
}

impl std::fmt::Debug for Reply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reply")
            .field("request_id", &self.request_id)
            .finish_non_exhaustive()
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionType {
    Temporary,
    PersistentLicense,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MessageType {
    LicenseRequest,
    LicenseRenewal,
    LicenseRelease,
    IndividualizationRequest,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CloseReason {
    InternalError,
    ClosedByApplication,
    ReleaseAcknowledged,
    HardwareContextReset,
    ResourceEvicted,
}

#[derive(Serialize, Deserialize)]
#[serde(
    tag = "name",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum SessionEvent {
    /// The decoder needs a key. Unlike a session message this targets the element.
    WaitingForKey {
        element_id: u32,
        keys_id: u32,
        has_current_data: bool,
    },
    Message {
        handle: u32,
        message_type: MessageType,
        message: String,
    },
    Statuses {
        handle: u32,
        entries: Vec<(String, KeyStatus)>,
    },
    Expiration {
        handle: u32,
        expiration: Option<f64>,
    },
    Closed {
        handle: u32,
        reason: CloseReason,
    },
}
