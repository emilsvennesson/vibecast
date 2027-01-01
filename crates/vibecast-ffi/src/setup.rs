//! Own the temporary setup runtime only while the TV is showing the pairing screen.
use crate::ReceiverError;
use qrcode::{Color, QrCode};
use vibecast_platform::setup::Setup;

#[derive(uniffi::Object)]
pub struct CertificateSetup {
    session: Setup,
    _runtime: tokio::runtime::Runtime,
}

#[derive(uniffi::Record)]
pub struct SetupInfo {
    pub url: String,
    pub code: String,
    pub fingerprint: String,
    pub width: u32,
    pub modules: Vec<u8>,
}

#[uniffi::export]
impl CertificateSetup {
    #[uniffi::constructor]
    fn new(ip: String, data_dir: String) -> Result<Self, ReceiverError> {
        let failed = || ReceiverError::Other {
            reason: "Cannot start certificate setup".into(),
        };
        let ip: std::net::Ipv4Addr = ip.parse().map_err(|_| failed())?;
        if !ip.is_private() {
            return Err(failed());
        }
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|_| failed())?;
        let path = std::path::Path::new(&data_dir).join("certs.json");
        let session = runtime
            .block_on(Setup::start(ip, path))
            .map_err(|_| failed())?;
        Ok(Self {
            session,
            _runtime: runtime,
        })
    }

    fn info(&self) -> SetupInfo {
        let url = self.session.url().to_owned();
        let code = self.session.code().to_owned();
        let qr = QrCode::new(format!("{url}/#{code}")).expect("bounded IPv4 setup URL");
        SetupInfo {
            url,
            code,
            fingerprint: self
                .session
                .fingerprint
                .clone()
                .expect("private IP uses TLS"),
            width: qr.width() as u32,
            modules: qr
                .to_colors()
                .iter()
                .map(|c| u8::from(*c == Color::Dark))
                .collect(),
        }
    }

    fn finished(&self) -> bool {
        self.session.finished()
    }

    fn cancel(&self) -> bool {
        self.session.close()
    }
}
