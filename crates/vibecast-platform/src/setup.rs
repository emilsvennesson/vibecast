//! Short-lived, write-only certificate setup, independent of the player bridge.

use std::io::{self, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Html;
use axum::routing::{get, post};
use axum::Router;
use axum_server::{tls_rustls::RustlsConfig, Handle};
use cast_security::{CertResolver, CertificateStore, SecurityError};
use tokio::time::Instant;

const LIFETIME: Duration = Duration::from_secs(300);
const MAX_SIZE: usize = 2 * 1024 * 1024;

struct Upload {
    destination: PathBuf,
    origin: String,
    server: Handle<SocketAddr>,
    gate: Mutex<Gate>,
}

enum Gate {
    Open {
        code: String,
        deadline: Instant,
        attempts: u8,
    },
    Installed,
    Closed,
}

impl Gate {
    fn open(lifetime: Duration) -> Self {
        Self::Open {
            code: format!("{:08}", uuid::Uuid::new_v4().as_u128() % 100_000_000),
            deadline: Instant::now() + lifetime,
            attempts: 5,
        }
    }
}

/// A single setup window. Dropping it invalidates even in-flight requests.
pub struct Setup {
    upload: Arc<Upload>,
    task: tokio::task::JoinHandle<io::Result<()>>,
}

impl Setup {
    /// Bind one ephemeral port on loopback or a specific private LAN address.
    pub async fn start(ip: Ipv4Addr, destination: PathBuf) -> io::Result<Self> {
        if !ip.is_private() && !ip.is_loopback() {
            return Err(io::Error::other("setup needs a private address"));
        }
        let certificate = if ip.is_loopback() {
            None
        } else {
            Some(
                rcgen::generate_simple_self_signed(vec![ip.to_string()])
                    .map_err(io::Error::other)?,
            )
        };
        Self::listen(ip, destination, certificate, LIFETIME).await
    }

    async fn listen(
        ip: Ipv4Addr,
        destination: PathBuf,
        certificate: Option<rcgen::CertifiedKey<rcgen::KeyPair>>,
        lifetime: Duration,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind((ip, 0))?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let scheme = if certificate.is_some() {
            "https"
        } else {
            "http"
        };
        let upload = Arc::new(Upload {
            destination,
            origin: format!("{scheme}://{addr}"),
            server: Handle::new(),
            gate: Mutex::new(Gate::open(lifetime)),
        });
        let app = Router::new()
            .route("/", get(page))
            .route("/install", post(install))
            .with_state(upload.clone())
            .into_make_service();
        let handle = upload.server.clone();
        let refresh = certificate.is_some();
        let task = if let Some(pair) = certificate {
            crate::install_default_crypto_provider();
            let der = pair.cert.der().to_vec();
            let tls = RustlsConfig::from_der(vec![der], pair.signing_key.serialize_der()).await?;
            let server = axum_server::from_tcp_rustls(listener, tls)?.handle(handle);
            tokio::spawn(server.serve(app))
        } else {
            let server = axum_server::from_tcp(listener)?.handle(handle);
            tokio::spawn(server.serve(app))
        };
        upload
            .server
            .listening()
            .await
            .ok_or_else(|| io::Error::other("setup did not start"))?;
        let timer = Arc::downgrade(&upload);
        tokio::spawn(async move {
            loop {
                let Some(upload) = timer.upgrade() else { break };
                let deadline = match *upload.gate.lock().unwrap() {
                    Gate::Open { deadline, .. } => deadline,
                    _ => break,
                };
                drop(upload);
                tokio::time::sleep_until(deadline).await;
                let Some(upload) = timer.upgrade() else { break };
                if !refresh {
                    upload.close();
                    break;
                }
                // The TV keeps the same address and TLS certificate while visible.
                let mut gate = upload.gate.lock().unwrap();
                if matches!(*gate, Gate::Open { .. }) {
                    *gate = Gate::open(lifetime);
                }
            }
        });
        Ok(Self { upload, task })
    }

    pub fn url(&self) -> &str {
        &self.upload.origin
    }

    pub fn code(&self) -> String {
        match &*self.upload.gate.lock().unwrap() {
            Gate::Open { code, .. } => code.clone(),
            _ => String::new(),
        }
    }

    /// Wait for the upload response to drain, the code to expire, or a server failure.
    pub async fn wait(&mut self) -> io::Result<bool> {
        (&mut self.task).await.map_err(io::Error::other)??;
        Ok(self.installed())
    }

    pub fn finished(&self) -> bool {
        self.task.is_finished()
    }

    pub fn installed(&self) -> bool {
        matches!(*self.upload.gate.lock().unwrap(), Gate::Installed)
    }

    /// Stop accepting uploads and return whether a file was committed.
    pub fn close(&self) -> bool {
        self.upload.close();
        self.installed()
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        self.close();
    }
}

impl Upload {
    fn close(&self) {
        let mut gate = self.gate.lock().unwrap();
        if let Gate::Open { .. } = *gate {
            *gate = Gate::Closed;
        }
        self.server.shutdown();
    }

    fn finish(&self) {
        self.server.graceful_shutdown(Some(Duration::from_secs(2)));
    }
}

async fn page() -> impl axum::response::IntoResponse {
    ([
        ("cache-control", "no-store"),
        ("referrer-policy", "same-origin"),
        ("content-security-policy", "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"),
    ], Html(include_str!("setup.html")))
}

type Reply = (StatusCode, &'static str);

async fn install(
    State(upload): State<Arc<Upload>>,
    headers: HeaderMap,
    body: axum::body::Body,
) -> Reply {
    if headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) != Some(&upload.origin) {
        return (StatusCode::FORBIDDEN, "Open the link shown by vibecast.");
    }
    let authorized_until = {
        let mut gate = upload.gate.lock().unwrap();
        let Gate::Open {
            code,
            deadline,
            attempts,
        } = &mut *gate
        else {
            return CLOSED;
        };
        if headers.get("x-setup-code").and_then(|v| v.to_str().ok()) != Some(code.as_str()) {
            *attempts -= 1;
            if *attempts == 0 {
                *gate = Gate::Closed;
                upload.finish();
                return CLOSED;
            }
            return (StatusCode::UNAUTHORIZED, "Check the code and try again.");
        }
        *deadline
    };
    let Ok(body) = axum::body::to_bytes(body, MAX_SIZE).await else {
        return (StatusCode::PAYLOAD_TOO_LARGE, "Choose a file up to 2 MB.");
    };
    tokio::task::spawn_blocking(move || save(&upload, &body, authorized_until))
        .await
        .unwrap_or(FAILED)
}

const CLOSED: Reply = (
    StatusCode::GONE,
    "Setup closed. Start a new session in vibecast.",
);
const FAILED: Reply = (
    StatusCode::INTERNAL_SERVER_ERROR,
    "Could not save certificates. Check storage and permissions.",
);
const INVALID: Reply = (
    StatusCode::UNPROCESSABLE_ENTITY,
    "Invalid certificate file. Choose a valid certs.json.",
);

fn save(upload: &Upload, body: &[u8], authorized_until: Instant) -> Reply {
    let Ok(json) = std::str::from_utf8(body) else {
        return INVALID;
    };
    let store = match CertificateStore::from_manifest_str(json) {
        Ok(store) => store,
        Err(SecurityError::NoValidCert) => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                "No certificate is valid today. Check the device clock or choose a newer file.",
            )
        }
        Err(_) => return INVALID,
    };
    if store
        .bundles()
        .iter()
        .any(|bundle| CertResolver::validate_key_pair(bundle).is_err())
    {
        return INVALID;
    }
    let path = &upload.destination;
    let Some(parent) = path.parent() else {
        return FAILED;
    };
    let Ok(mut file) = tempfile::NamedTempFile::new_in(parent) else {
        return FAILED;
    };
    if file
        .write_all(body)
        .and_then(|_| file.as_file().sync_all())
        .is_err()
    {
        return FAILED;
    }
    // Serialize the atomic rename with cancellation, expiry and competing uploads.
    let mut gate = upload.gate.lock().unwrap();
    if !matches!(*gate, Gate::Open { .. }) || Instant::now() >= authorized_until {
        return CLOSED;
    }
    if file.persist(path).is_err() {
        return FAILED;
    }
    *gate = Gate::Installed;
    upload.finish();
    (
        StatusCode::OK,
        "Certificates installed. You can close this page.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::Client;

    fn manifest(expired: bool, mismatched: bool) -> String {
        let key = rcgen::KeyPair::generate().unwrap();
        let mut params = rcgen::CertificateParams::new(vec!["localhost".to_string()]).unwrap();
        if expired {
            params.not_after = rcgen::date_time_ymd(2001, 1, 1);
        }
        let pem = params.self_signed(&key).unwrap().pem();
        let key = if mismatched {
            rcgen::KeyPair::generate().unwrap()
        } else {
            key
        };
        serde_json::json!({"cpu":pem,"ica":pem,"certs":[{"pu":pem,"pr":key.serialize_pem(),"sig_sha1":"AA==","sig_sha256":"AA=="}]}).to_string()
    }

    async fn start() -> (tempfile::TempDir, Setup) {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("certs.json");
        std::fs::write(&path, "original").unwrap();
        let setup = Setup::start(Ipv4Addr::LOCALHOST, path).await.unwrap();
        (tmp, setup)
    }

    fn upload(s: &Setup) -> reqwest::RequestBuilder {
        Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("{}/install", s.url()))
            .header("origin", s.url())
            .header("x-setup-code", s.code())
    }

    #[tokio::test]
    async fn invalid_upload_preserves_existing_file_until_one_valid_install() {
        let (tmp, mut s) = start().await;
        let path = tmp.path().join("certs.json");
        for bad in [
            "not json".into(),
            manifest(true, false),
            manifest(false, true),
        ] {
            let response = upload(&s).body(bad).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
            assert!(!response.text().await.unwrap().contains("PRIVATE KEY"));
        }
        assert_eq!(
            upload(&s)
                .body(vec![0; MAX_SIZE + 1])
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "original");
        let body = manifest(false, false);
        let response = upload(&s).body(body.clone()).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(s.wait().await.unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
        assert!(upload(&s).send().await.is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
    }

    #[tokio::test]
    async fn incorrect_codes_close_setup_without_changing_certs() {
        let (tmp, mut s) = start().await;
        let url = format!("{}/install", s.url());
        let client = Client::builder().no_proxy().build().unwrap();
        let wrong_origin = client
            .post(&url)
            .header("x-setup-code", s.code())
            .body(manifest(false, false))
            .send()
            .await
            .unwrap();
        assert_eq!(wrong_origin.status(), StatusCode::FORBIDDEN);
        for attempt in 1..=5 {
            let status = client
                .post(&url)
                .header("origin", s.url())
                .header("x-setup-code", "wrong")
                .send()
                .await
                .unwrap()
                .status();
            assert_eq!(
                status,
                if attempt < 5 {
                    StatusCode::UNAUTHORIZED
                } else {
                    StatusCode::GONE
                }
            );
        }
        assert!(!s.wait().await.unwrap());
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("certs.json")).unwrap(),
            "original"
        );
    }

    #[tokio::test]
    async fn cancelled_session_rejects_an_in_flight_commit() {
        let (tmp, mut s) = start().await;
        let pending = s.upload.clone();
        assert!(!s.close());
        assert!(!s.wait().await.unwrap());
        assert_eq!(
            save(
                &pending,
                manifest(false, false).as_bytes(),
                Instant::now() + LIFETIME
            ),
            CLOSED
        );
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("certs.json")).unwrap(),
            "original"
        );
        assert_eq!(tmp.path().read_dir().unwrap().count(), 1);
    }

    #[tokio::test]
    async fn https_setup_serves_the_temporary_certificate_and_installs_once() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("certs.json");
        let pair = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let der = pair.cert.der().to_vec();
        let mut s = Setup::listen(Ipv4Addr::LOCALHOST, path, Some(pair), LIFETIME)
            .await
            .unwrap();
        let client = Client::builder()
            .no_proxy()
            .add_root_certificate(reqwest::Certificate::from_der(&der).unwrap())
            .build()
            .unwrap();
        let page = client.get(s.url()).send().await.unwrap();
        assert_eq!(page.headers()["cache-control"], "no-store");
        assert!(page
            .text()
            .await
            .unwrap()
            .contains("Install device certificates"));
        let response = client
            .post(format!("{}/install", s.url()))
            .header("origin", s.url())
            .header("x-setup-code", s.code())
            .body(manifest(false, false))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(s.wait().await.unwrap());
    }

    #[tokio::test]
    async fn tv_rotates_code_without_changing_the_link() {
        let tmp = tempfile::tempdir().unwrap();
        let pair = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let client = Client::builder()
            .no_proxy()
            .add_root_certificate(reqwest::Certificate::from_der(pair.cert.der()).unwrap())
            .build()
            .unwrap();
        let s = Setup::listen(
            Ipv4Addr::LOCALHOST,
            tmp.path().join("certs.json"),
            Some(pair),
            Duration::from_secs(1),
        )
        .await
        .unwrap();
        let old = s.code();
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let send = |code| {
            client
                .post(format!("{}/install", s.url()))
                .header("origin", s.url())
                .header("x-setup-code", code)
                .body(manifest(false, false))
                .send()
        };
        assert_eq!(send(old).await.unwrap().status(), StatusCode::UNAUTHORIZED);
        assert!(send(s.code()).await.unwrap().status().is_success());
    }

    #[tokio::test]
    async fn timeout_closes_listener_and_public_binds_are_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("certs.json");
        assert!(Setup::start(Ipv4Addr::UNSPECIFIED, path.clone())
            .await
            .is_err());
        let mut s = Setup::listen(
            Ipv4Addr::LOCALHOST,
            path.clone(),
            None,
            Duration::from_millis(20),
        )
        .await
        .unwrap();
        assert!(!s.wait().await.unwrap());
        assert!(!path.exists());
        assert!(upload(&s).send().await.is_err());
    }
}
