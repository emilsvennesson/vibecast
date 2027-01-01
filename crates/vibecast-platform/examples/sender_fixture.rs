//! Loopback-only receiver for tools/sender. Closing stdin stops it.
#![forbid(unsafe_code)]
use std::sync::Arc;
use vibecast_platform::{Config, PlatformInputs, PlayerObserver, PlayerStarted};

struct Ports;
impl PlayerObserver for Ports {
    fn on_player_started(&self, player: PlayerStarted) {
        println!("cast {}", player.cast_port);
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    vibecast_platform::install_default_crypto_provider();
    let dir = tempfile::tempdir()?;
    let key = rcgen::KeyPair::generate()?;
    let pem = rcgen::CertificateParams::new(vec!["localhost".to_string()])?
        .self_signed(&key)?
        .pem();
    let certs_path = dir.path().join("test.json");
    std::fs::write(
        &certs_path,
        serde_json::to_vec(&serde_json::json!({
            "cpu":pem,"ica":pem,"crl":"AA==",
            "certs":[{"pu":pem,"pr":key.serialize_pem(),"sig_sha1":"AA==","sig_sha256":"AA=="}]
        }))?,
    )?;
    let mut config = match std::env::var_os("VIBECAST_FIXTURE_CONFIG_DIR") {
        Some(dir) => Config::load(std::path::Path::new(&dir))?,
        None => Config::default(),
    };
    config.network.bind_host = "127.0.0.1".into();
    config.network.player_port = 0;
    let inputs = PlatformInputs {
        data_dir: dir.path().to_owned(),
        certs_path,
        advertise_mdns: false,
        local_ip: Some("127.0.0.1".into()),
    };
    let observer: Option<Arc<dyn PlayerObserver>> = Some(Arc::new(Ports));
    let receiver = if let Some(port) = std::env::args().nth(1) {
        // No bundled providers: a successful launch must come from this catalog.
        let mut registry = vibecast_core::AppRegistry::new(vec![])?;
        let mut resolver = if port == "--live" {
            config.web_resolver()
        } else {
            vibecast_runtime::Resolver::loopback(port.parse()?)
        };
        resolver.profile.mse_dash = std::env::args().nth(2).as_deref() == Some("--dash");
        registry.set_resolver(Arc::new(resolver), true);
        vibecast_platform::run_with_registry(config, inputs, observer, registry).await?
    } else {
        vibecast_platform::run(config, inputs, observer).await?
    };
    println!("player {}", receiver.player_port);
    tokio::task::spawn_blocking(|| std::io::stdin().read_line(&mut String::new())).await??;
    receiver.shutdown().await;
    Ok(())
}
