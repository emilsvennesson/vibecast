//! Generic Cast receiver composition.
//!
//! [`spawn`] assembles and supervises **one** Cast receiver instance — the
//! device hub, the CastV2 TLS server, the eureka HTTP/HTTPS endpoints, and the
//! mDNS advertisement. The host supplies a [Handler] for session behavior.
//!
//! Multiple receivers can be spawned on one host (each with its own identity and
//! ports); certificate rotation is intentionally *not* owned here (the active
//! certificate is shared across receivers) — instead each receiver exposes a
//! [`RotationHandle`] so a single external rotation loop can hot-swap the
//! device-auth material of every receiver.

#![forbid(unsafe_code)]

mod identity;
mod router;
pub use async_trait::async_trait;
pub use identity::DeviceIdentity;
pub use router::*;
use std::sync::Arc;
use std::time::Duration;
pub use vibecast_cast::namespace;
pub use vibecast_messages as messages;

use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use vibecast_cast::{AuthMaterial, CastServer};
use vibecast_discovery::{CastAdvertisement, DiscoveryError, EurekaIdentity, EurekaServer};
use vibecast_messages::Volume;
use vibecast_security::CertificateStore;
use vibecast_security::{server_config, CertResolver, CertificateBundle, SecurityError};

/// Everything needed to compose one receiver instance.
pub struct ReceiverParams {
    /// Cast device identity (friendly name, model, device id).
    pub identity: DeviceIdentity,
    /// Eureka `/setup/eureka_info` identity.
    pub eureka_identity: EurekaIdentity,
    pub volume: Volume,
    /// Shared TLS cert resolver (rotation updates this once for all receivers).
    pub resolver: Arc<CertResolver>,
    /// Active certificate bundle (device-auth material + digest source).
    pub bundle: CertificateBundle,
    /// Device-auth CRL, if any.
    pub crl: Option<Vec<u8>>,
    /// Host to bind listeners on.
    pub bind_host: String,
    /// CastV2 TLS port (`0` binds an OS-assigned port).
    pub cast_port: u16,
    /// Eureka HTTP port (`0` binds an OS-assigned port).
    pub eureka_http_port: u16,
    /// Eureka HTTPS port (`0` binds an OS-assigned port).
    pub eureka_https_port: u16,
    /// Advertise over mDNS from Rust (desktop `true`; frontend-owned discovery `false`).
    pub advertise_mdns: bool,
}

/// Errors composing or starting a receiver.
#[derive(Debug, thiserror::Error)]
pub enum ReceiverError {
    /// Building the TLS server config failed.
    #[error("certificate/TLS setup failed")]
    Certs(#[from] SecurityError),
    /// Building the eureka server or starting mDNS failed.
    #[error("discovery setup failed")]
    Discovery(#[from] DiscoveryError),
    /// Binding a listening socket failed.
    #[error("binding {what} on port {port}")]
    Bind {
        /// Which listener failed to bind.
        what: &'static str,
        /// The requested port.
        port: u16,
        /// Underlying IO error.
        #[source]
        source: std::io::Error,
    },
}

/// The optional live mDNS responder advertising this receiver.
///
/// The responder exists only when this build both compiles the `mdns` feature
/// and was asked to advertise from Rust; otherwise a frontend that owns
/// discovery registers the reported instance/TXT itself.
struct Advertiser {
    #[cfg(feature = "mdns")]
    responder: Option<vibecast_discovery::MdnsResponder>,
}

impl Advertiser {
    /// Stop advertising (a no-op without a live responder).
    fn stop(&mut self) {
        #[cfg(feature = "mdns")]
        if let Some(responder) = &mut self.responder {
            responder.stop();
        }
    }
}

/// A cheaply-cloneable handle for pushing certificate-rotation updates into a
/// running receiver from an external rotation loop.
#[derive(Clone)]
pub struct RotationHandle {
    cast_server: Arc<CastServer>,
}

impl RotationHandle {
    /// Hot-swap the device-auth material for future connections.
    pub fn update_auth(&self, auth: AuthMaterial) {
        self.cast_server.update_auth(auth);
    }
}

/// A running receiver instance and the discovery facts a frontend needs.
pub struct RunningReceiver {
    shutdown: tokio_util::sync::DropGuard,
    tasks: TaskTracker,
    hub_stop: tokio::sync::oneshot::Sender<()>,
    hub: tokio::task::JoinHandle<()>,
    cast_server: Arc<CastServer>,
    advertiser: Arc<tokio::sync::Mutex<Advertiser>>,
    /// CastV2 TLS port actually bound.
    pub cast_port: u16,
    /// Eureka HTTP port actually bound.
    pub eureka_http_port: u16,
    /// Eureka HTTPS port actually bound.
    pub eureka_https_port: u16,
    /// mDNS service instance label, for frontend-owned registration.
    pub instance_name: String,
    /// Cast TXT record key/value pairs, for frontend-owned registration.
    pub txt: Vec<(String, String)>,
}

impl RunningReceiver {
    /// A handle for applying certificate-rotation updates to this receiver.
    #[must_use]
    pub fn rotation_handle(&self) -> RotationHandle {
        RotationHandle {
            cast_server: self.cast_server.clone(),
        }
    }

    /// Cooperatively tear this receiver down: stop advertising, stop app
    /// sessions cleanly, then cancel and await the supervised tasks.
    pub async fn shutdown(mut self) {
        self.advertiser.lock().await.stop();
        let _ = self.hub_stop.send(());
        if tokio::time::timeout(Duration::from_secs(5), &mut self.hub)
            .await
            .is_err()
        {
            self.hub.abort();
        }
        drop(self.shutdown);
        self.tasks.close();
        if tokio::time::timeout(Duration::from_secs(5), self.tasks.wait())
            .await
            .is_err()
        {
            tracing::warn!("receiver background tasks did not stop within 5s; exiting anyway");
        }
    }
}

/// Assemble and start one receiver instance. Returns once every listener is
/// bound and (when `advertise_mdns`) advertising has started.
pub async fn spawn(
    params: ReceiverParams,
    host: impl Handler,
) -> Result<RunningReceiver, ReceiverError> {
    let ReceiverParams {
        identity,
        eureka_identity,
        volume,
        resolver,
        bundle,
        crl,
        bind_host,
        cast_port,
        eureka_http_port,
        eureka_https_port,
        advertise_mdns,
    } = params;

    // Advertisement identity strings, captured before `identity` moves into the hub.
    let adv_name = identity.friendly_name.clone();
    let adv_model = identity.device_model.clone();
    let adv_id = identity.device_id.clone();

    // TLS configs backed by the shared resolver, so a single rotation updates all.
    let cast_tls = server_config(resolver.clone())?;
    let eureka_tls = server_config(resolver)?;

    // Bind all listeners up front (before spawning tasks). A `0` port binds an
    // OS-assigned port, read back so the advertisement announces the real port.
    let cast_listener = TcpListener::bind((bind_host.as_str(), cast_port))
        .await
        .map_err(|source| ReceiverError::Bind {
            what: "cast",
            port: cast_port,
            source,
        })?;
    let cast_port = local_port(&cast_listener, cast_port);

    let eureka = Arc::new(EurekaServer::new(&bundle, eureka_identity)?);
    let eureka_http_listener = TcpListener::bind((bind_host.as_str(), eureka_http_port))
        .await
        .map_err(|source| ReceiverError::Bind {
            what: "eureka http",
            port: eureka_http_port,
            source,
        })?;
    let eureka_http_port = local_port(&eureka_http_listener, eureka_http_port);
    let eureka_https_listener =
        std::net::TcpListener::bind((bind_host.as_str(), eureka_https_port)).map_err(|source| {
            ReceiverError::Bind {
                what: "eureka https",
                port: eureka_https_port,
                source,
            }
        })?;
    eureka_https_listener
        .set_nonblocking(true)
        .map_err(|source| ReceiverError::Bind {
            what: "eureka https",
            port: eureka_https_port,
            source,
        })?;
    let eureka_https_port = eureka_https_listener
        .local_addr()
        .map(|addr| addr.port())
        .unwrap_or(eureka_https_port);

    // Advertisement identity is always computed (its instance/TXT are reported
    // to a frontend that owns discovery). The mDNS responder is only started
    // when this build compiles the `mdns` feature and was asked to advertise.
    let advertisement = CastAdvertisement::new(&adv_name, &adv_model, &adv_id, cast_port);

    #[cfg(feature = "mdns")]
    let responder = if advertise_mdns {
        Some(vibecast_discovery::MdnsResponder::start(&advertisement)?)
    } else {
        None
    };
    #[cfg(not(feature = "mdns"))]
    if advertise_mdns {
        tracing::debug!(
            "advertise_mdns is set but the `mdns` feature is not compiled in; \
             relying on frontend-owned discovery"
        );
    }

    let instance_name = advertisement.instance().to_string();
    let txt = txt_pairs(&advertisement);
    let advertiser = Arc::new(tokio::sync::Mutex::new(Advertiser {
        #[cfg(feature = "mdns")]
        responder,
    }));

    let shutdown = CancellationToken::new();
    let tasks = TaskTracker::new();
    let (hub_stop, stop) = tokio::sync::oneshot::channel();
    // CastV2 TLS server.
    let (events_tx, events_rx) = mpsc::channel(64);
    let auth = AuthMaterial {
        bundle: bundle.clone(),
        crl,
    };
    let cast_server = Arc::new(CastServer::new(cast_tls, auth, events_tx));
    let hub = tasks.spawn(run(identity, volume, host, events_rx, stop));
    {
        let cast_server = cast_server.clone();
        let shutdown = shutdown.clone();
        tasks.spawn(async move {
            tokio::select! {
                () = shutdown.cancelled() => {}
                result = cast_server.serve(cast_listener) => {
                    if let Err(error) = result {
                        tracing::error!(%error, "cast server stopped");
                    }
                }
            }
        });
    }

    // Eureka HTTP + HTTPS.
    {
        let eureka = eureka.clone();
        let shutdown = shutdown.clone();
        tasks.spawn(async move {
            tokio::select! {
                () = shutdown.cancelled() => {}
                result = eureka.serve_http(eureka_http_listener) => {
                    if let Err(error) = result {
                        tracing::error!(%error, "eureka http stopped");
                    }
                }
            }
        });
    }
    {
        let eureka = eureka.clone();
        let shutdown = shutdown.clone();
        tasks.spawn(async move {
            tokio::select! {
                () = shutdown.cancelled() => {}
                result = eureka.serve_https(eureka_https_listener, eureka_tls) => {
                    if let Err(error) = result {
                        tracing::error!(%error, "eureka https stopped");
                    }
                }
            }
        });
    }

    Ok(RunningReceiver {
        shutdown: shutdown.drop_guard(),
        tasks,
        hub_stop,
        hub,
        cast_server,
        advertiser,
        cast_port,
        eureka_http_port,
        eureka_https_port,
        instance_name,
        txt,
    })
}

fn local_port(listener: &TcpListener, fallback: u16) -> u16 {
    listener
        .local_addr()
        .map(|addr| addr.port())
        .unwrap_or(fallback)
}

/// The advertised Cast TXT record as owned key/value pairs.
fn txt_pairs(advertisement: &CastAdvertisement) -> Vec<(String, String)> {
    advertisement
        .txt()
        .pairs()
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect()
}

impl ReceiverParams {
    /// Start with dynamic ports and a caller-provided device certificate manifest.
    pub fn from_manifest(
        identity: DeviceIdentity,
        local_ip: String,
        path: &std::path::Path,
    ) -> Result<Self, ReceiverError> {
        let bundle = CertificateStore::from_manifest_path(path)?
            .active_bundle()
            .clone();
        Ok(Self {
            eureka_identity: EurekaIdentity::new(
                identity.friendly_name.clone(),
                identity.device_model.clone(),
                identity.device_id.clone(),
                local_ip,
            ),
            identity,
            volume: Volume::default(),
            resolver: CertResolver::new(&bundle)?,
            crl: bundle.crl.clone(),
            bundle,
            bind_host: "0.0.0.0".into(),
            cast_port: 0,
            eureka_http_port: 0,
            eureka_https_port: 0,
            advertise_mdns: cfg!(feature = "mdns"),
        })
    }
}
