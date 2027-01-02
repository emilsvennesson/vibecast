//! The per-player orchestrator.
//!
//! The [`PlayerManager`] consumes [`PlayerEvent`]s from the shared player bridge
//! and, for each player that registers, spins up a dedicated Cast receiver with
//! its own identity (`<name> [vibecast]`), stable installation-scoped device id,
//! dynamically-assigned ports, and the player's reported capabilities. When a
//! player disconnects its receiver is torn down (ephemeral lifecycle). The
//! manager also owns the single certificate-rotation loop, hot-swapping every
//! live receiver on rotation.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use cast_discovery::{DeviceCapabilities, EurekaIdentity};
use cast_messages::Volume;
use cast_receiver::{spawn as spawn_receiver, ReceiverParams, RunningReceiver as ReceiverInstance};
use cast_security::{CertResolver, CertificateStore};
use cast_transport::AuthMaterial;
use vibecast_bridge::{PlayerBridge, PlayerEvent, PlayerRegistration};
use vibecast_core::{AppRegistry, DeviceIdentity};
use vibecast_player_api::{Player, PlayerCapabilitiesPayload, PlayerReport};
use vibecast_sdk::{
    DrmCapability, DrmSecurityLevel, DrmSystem, Platform, PlayerCapabilities, Resolution,
};
use vibecast_settings::PlayerSettings;

/// Facts about a player's receiver, reported to a frontend that owns discovery
/// (e.g. Android `NsdManager`) so it can advertise the service per player.
pub struct PlayerStarted {
    /// The player's stable id (from its registration).
    pub player_id: String,
    /// The advertised friendly name (`<reported name> [vibecast]`).
    pub name: String,
    /// mDNS service instance label.
    pub instance_name: String,
    /// CastV2 TLS port bound for this player's receiver.
    pub cast_port: u16,
    /// Eureka HTTP port bound for this player's receiver.
    pub eureka_http_port: u16,
    /// Cast TXT record key/value pairs.
    pub txt: Vec<(String, String)>,
}

/// Per-player lifecycle callbacks for a frontend that owns discovery
/// registration. Desktop advertises from Rust and can ignore these.
pub trait PlayerObserver: Send + Sync {
    /// A player's receiver started and (unless Rust advertises) needs registering.
    fn on_player_started(&self, _started: PlayerStarted) {}
    /// A player's receiver stopped and should be unregistered.
    fn on_player_stopped(&self, _player_id: &str) {}
}

/// Eureka identity fields shared across every per-player receiver.
pub(crate) struct EurekaConfig {
    pub manufacturer: String,
    pub locale: String,
    pub country_code: String,
    pub build_version: String,
    pub build_revision: String,
    pub capabilities: DeviceCapabilities,
}

/// Everything the manager needs to compose per-player receivers.
pub(crate) struct ManagerConfig {
    pub bridge: Arc<PlayerBridge>,
    pub registry: AppRegistry,
    pub installation_id: uuid::Uuid,
    pub http: reqwest::Client,
    pub data_dir: PathBuf,
    pub model: String,
    pub volume: Volume,
    pub user_agent: String,
    pub cast_device_capabilities: String,
    pub resolver: Arc<CertResolver>,
    pub store: CertificateStore,
    pub crl: Option<Vec<u8>>,
    pub bind_host: String,
    pub local_ip: String,
    pub eureka: EurekaConfig,
    pub advertise_mdns: bool,
    pub cert_rotation_poll: f64,
    pub observer: Option<Arc<dyn PlayerObserver>>,
}

/// A live per-player receiver tagged with the epoch of the connection that
/// spawned it. The epoch lets a stale/duplicate connection's `Disconnected`
/// (two browser tabs, or an overlapping reconnect) be ignored so it can't tear
/// down the newer receiver that replaced it.
struct TrackedReceiver {
    epoch: u64,
    receiver: ReceiverInstance,
}

pub(crate) struct PlayerManager {
    config: ManagerConfig,
    bundle: cast_security::CertificateBundle,
    receivers: HashMap<String, TrackedReceiver>,
}

impl PlayerManager {
    pub(crate) fn new(config: ManagerConfig, bundle: cast_security::CertificateBundle) -> Self {
        Self {
            config,
            bundle,
            receivers: HashMap::new(),
        }
    }

    /// Run the manager loop until `shutdown` is cancelled, then tear down all
    /// receivers.
    pub(crate) async fn run(
        mut self,
        mut events: mpsc::Receiver<PlayerEvent>,
        shutdown: CancellationToken,
    ) {
        let period = Duration::from_secs_f64(self.config.cert_rotation_poll.max(1.0));
        let mut ticker = tokio::time::interval(period);
        ticker.tick().await; // consume the immediate first tick

        let mut subtypes = None;
        let mut packet = vec![0; 9000];
        if self.config.advertise_mdns || cfg!(target_os = "android") {
            if let Ok(ip) = self.config.local_ip.parse::<std::net::Ipv4Addr>() {
                if !ip.is_loopback() {
                    match crate::subtypes::listen(ip) {
                        Ok(socket) => subtypes = Some(socket),
                        Err(error) => tracing::warn!(%error,"Cast subtype discovery unavailable"),
                    }
                }
            }
        }
        loop {
            tokio::select! {
                question = crate::subtypes::receive(&subtypes,&mut packet) => match question {
                    Ok(n) if n>0 && !self.receivers.is_empty() => {
                        if let Some(socket) = &subtypes {
                            let instances = self.receivers.values().map(|r| r.receiver.instance_name.as_str());
                            crate::subtypes::respond(socket,&packet[..n],instances,|id| self.config.registry.supports(id));
                        }
                    }
                    Ok(_) => {}
                    Err(error) => {
                        tracing::warn!(%error,"Cast subtype discovery stopped");
                        subtypes = None;
                    }
                },
                () = shutdown.cancelled() => break,
                _ = ticker.tick() => self.rotate_certificates().await,
                event = events.recv() => match event {
                    Some(PlayerEvent::Registered {
                        registration,
                        player,
                        reports,
                        settings,
                        epoch,
                    }) => {
                        self.on_registered(epoch, *registration, player, reports, settings).await;
                    }
                    Some(PlayerEvent::Disconnected { player_id, epoch }) => {
                        self.on_disconnected(&player_id, epoch).await;
                    }
                    None => break,
                },
            }
        }

        for (player_id, tracked) in self.receivers.drain() {
            tracked.receiver.shutdown().await;
            if let Some(observer) = &self.config.observer {
                observer.on_player_stopped(&player_id);
            }
        }
    }

    async fn on_registered(
        &mut self,
        epoch: u64,
        registration: PlayerRegistration,
        player: Arc<dyn Player>,
        reports: mpsc::Receiver<PlayerReport>,
        settings: PlayerSettings,
    ) {
        let player_id = registration.player_id.clone();

        // Reconnect / duplicate id: replace the previous receiver.
        if let Some(existing) = self.receivers.remove(&player_id) {
            existing.receiver.shutdown().await;
        }

        let device_id = player_device_id(&self.config.installation_id, &player_id);
        let friendly_name = format!("{} [vibecast]", registration.name);
        let eureka_identity = self.eureka_identity(&friendly_name, &device_id);

        let identity =
            DeviceIdentity::new(friendly_name.clone(), self.config.model.clone(), device_id);
        let host = vibecast_core::DeviceHub::new(
            vibecast_core::HubConfig {
                identity: identity.clone(),
                registry: self.config.registry.clone(),
                player,
                proxy: self.config.bridge.clone(),
                http: self.config.http.clone(),
                data_dir: self.config.data_dir.clone(),
                user_agent: self.config.user_agent.clone(),
                cast_device_capabilities: self.config.cast_device_capabilities.clone(),
                capabilities: player_capabilities(registration.capabilities),
                player_settings: settings,
            },
            reports,
        );
        let params = ReceiverParams {
            identity,
            eureka_identity,
            volume: self.config.volume.clone(),
            resolver: self.config.resolver.clone(),
            bundle: self.bundle.clone(),
            crl: self.config.crl.clone(),
            bind_host: self.config.bind_host.clone(),
            // Dynamic ports: each per-player receiver binds OS-assigned ports.
            cast_port: 0,
            eureka_http_port: 0,
            eureka_https_port: 0,
            advertise_mdns: self.config.advertise_mdns,
        };

        let receiver = match spawn_receiver(params, host).await {
            Ok(receiver) => receiver,
            Err(error) => {
                tracing::error!(%error, player_id = %player_id, "failed to start receiver for player");
                return;
            }
        };

        tracing::info!(
            player_id = %player_id,
            name = %friendly_name,
            cast_port = receiver.cast_port,
            instance = %receiver.instance_name,
            "started receiver for player"
        );

        if let Some(observer) = &self.config.observer {
            observer.on_player_started(PlayerStarted {
                player_id: player_id.clone(),
                name: friendly_name,
                instance_name: receiver.instance_name.clone(),
                cast_port: receiver.cast_port,
                eureka_http_port: receiver.eureka_http_port,
                txt: receiver.txt.clone(),
            });
        }

        self.receivers
            .insert(player_id, TrackedReceiver { epoch, receiver });
    }

    async fn on_disconnected(&mut self, player_id: &str, epoch: u64) {
        // A stale/duplicate connection's disconnect must not tear down a newer
        // receiver that already replaced it: only remove when the epoch matches
        // the currently-tracked connection.
        if self.receivers.get(player_id).map(|t| t.epoch) != Some(epoch) {
            return;
        }
        if let Some(tracked) = self.receivers.remove(player_id) {
            tracked.receiver.shutdown().await;
            tracing::info!(player_id = %player_id, "stopped receiver for player");
            if let Some(observer) = &self.config.observer {
                observer.on_player_stopped(player_id);
            }
        }
    }

    async fn rotate_certificates(&mut self) {
        let rotated = match self.config.store.rotate_if_needed(unix_now()) {
            Ok(Some(bundle)) => bundle.clone(),
            Ok(None) => return,
            Err(error) => {
                tracing::error!(%error, "certificate rotation check failed");
                return;
            }
        };
        if let Err(error) = self.config.resolver.update(&rotated) {
            tracing::error!(%error, "failed to hot-swap TLS certificate");
            return;
        }
        // New receivers registered after this point use the rotated bundle.
        self.bundle = rotated.clone();
        let crl = rotated.crl.clone().or_else(|| self.config.crl.clone());
        for tracked in self.receivers.values() {
            tracked
                .receiver
                .rotation_handle()
                .update_auth(AuthMaterial {
                    bundle: rotated.clone(),
                    crl: crl.clone(),
                });
        }
        tracing::info!("rotated active certificate (TLS + device-auth)");
    }

    fn eureka_identity(&self, friendly_name: &str, device_id: &str) -> EurekaIdentity {
        let mut identity = EurekaIdentity::new(
            friendly_name.to_string(),
            self.config.model.clone(),
            device_id.to_string(),
            self.config.local_ip.clone(),
        );
        identity.manufacturer = self.config.eureka.manufacturer.clone();
        identity.locale = self.config.eureka.locale.clone();
        identity.country_code = self.config.eureka.country_code.clone();
        identity.build_version = self.config.eureka.build_version.clone();
        identity.build_revision = self.config.eureka.build_revision.clone();
        identity.capabilities = Some(self.config.eureka.capabilities.clone());
        identity
    }
}

fn player_capabilities(payload: PlayerCapabilitiesPayload) -> PlayerCapabilities {
    let default = PlayerCapabilities::default();
    PlayerCapabilities {
        playback_rate_range: payload.playback_rate_range,
        track_control: payload.track_control,
        platform: payload.platform.map_or(default.platform, parse_platform),
        drm: payload
            .drm
            .into_iter()
            .filter_map(|drm| {
                let system = match drm.system.as_str() {
                    "com.widevine.alpha" => DrmSystem::Widevine,
                    "com.microsoft.playready" => DrmSystem::PlayReady,
                    "org.w3.clearkey" => DrmSystem::ClearKey,
                    "com.apple.fps" | "com.apple.fps.1_0" => DrmSystem::FairPlay,
                    _ => return None,
                };
                let security_level = drm.security_level.as_deref().and_then(|level| match level {
                    "L1" => Some(DrmSecurityLevel::L1),
                    "L2" => Some(DrmSecurityLevel::L2),
                    "L3" => Some(DrmSecurityLevel::L3),
                    _ => None,
                });
                Some(DrmCapability::new(system, security_level))
            })
            .collect(),
        max_avc_level_idc: payload.max_avc_level_idc,
        max_hevc_level_idc: payload.max_hevc_level_idc,
        max_vp9_level: payload.max_vp9_level,
        max_av1_level_idx: payload.max_av1_level_idx,
        video_codecs: non_empty_or(payload.video_codecs, default.video_codecs),
        audio_codecs: non_empty_or(payload.audio_codecs, default.audio_codecs),
        max_resolution: payload
            .max_resolution
            .map_or(default.max_resolution, |resolution| {
                Resolution::new(resolution.width, resolution.height)
            }),
        hdr_formats: payload.hdr_formats,
        hdr_video_codecs: payload.hdr_video_codecs,
        frame_rates: non_empty_or(payload.frame_rates, default.frame_rates),
        video_decoding: payload
            .video_decoding
            .into_iter()
            .filter(|probe| probe.codec.len() <= 64 && probe.framerate > 0)
            .take(64)
            .map(|probe| vibecast_sdk::VideoDecoding {
                codec: probe.codec.to_ascii_lowercase(),
                width: probe.width,
                height: probe.height,
                framerate: probe.framerate,
                bitrate: probe.bitrate,
                supported: probe.supported,
                smooth: probe.smooth,
                power_efficient: probe.power_efficient,
            })
            .collect(),
        subtitle_formats: payload.subtitle_formats,
        hdcp_level: payload.hdcp_level,
    }
}

fn parse_platform(raw: String) -> Platform {
    match raw.as_str() {
        "android" => Platform::Android,
        "linux" => Platform::Linux,
        "macos" => Platform::MacOs,
        "windows" => Platform::Windows,
        "browser" => Platform::Browser,
        _ => Platform::Other(raw),
    }
}

fn non_empty_or<T>(value: Vec<T>, fallback: Vec<T>) -> Vec<T> {
    if value.is_empty() {
        fallback
    } else {
        value
    }
}

fn player_device_id(installation_id: &uuid::Uuid, player_id: &str) -> String {
    uuid::Uuid::new_v5(installation_id, player_id.as_bytes()).to_string()
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vibecast_player_api::{DrmCapabilityPayload, ResolutionPayload};

    #[test]
    fn player_device_ids_are_stable_and_installation_scoped() {
        let installation_a = uuid::Uuid::parse_str("8ae23d30-9c4a-4f7b-a0ca-e775e40472bb").unwrap();
        let installation_b = uuid::Uuid::parse_str("af67ff60-6f9b-4338-bfe2-ae77f13fe615").unwrap();

        let first = player_device_id(&installation_a, "browser-deadbeef");
        assert_eq!(first, player_device_id(&installation_a, "browser-deadbeef"));
        assert_ne!(first, player_device_id(&installation_a, "kodi-deadbeef"));
        assert_ne!(first, player_device_id(&installation_b, "browser-deadbeef"));

        let parsed = uuid::Uuid::parse_str(&first).unwrap();
        assert_eq!(parsed.get_version(), Some(uuid::Version::Sha1));
        assert_eq!(parsed.to_string(), first);
    }

    #[test]
    fn capability_payload_uses_bridge_mapping_and_fallbacks() {
        let capabilities = player_capabilities(PlayerCapabilitiesPayload {
            platform: Some("android".to_owned()),
            drm: vec![
                DrmCapabilityPayload {
                    system: "com.widevine.alpha".to_owned(),
                    security_level: Some("L1".to_owned()),
                },
                DrmCapabilityPayload {
                    system: "unknown".to_owned(),
                    security_level: None,
                },
            ],
            max_resolution: Some(ResolutionPayload {
                width: 3840,
                height: 2160,
            }),
            ..PlayerCapabilitiesPayload::default()
        });

        assert_eq!(capabilities.platform, Platform::Android);
        assert_eq!(capabilities.drm.len(), 1);
        assert_eq!(
            capabilities.drm_level(DrmSystem::Widevine),
            Some(DrmSecurityLevel::L1)
        );
        assert_eq!(capabilities.video_codecs, ["h264", "hevc"]);
        assert_eq!(capabilities.audio_codecs, ["aac"]);
        assert_eq!(capabilities.max_resolution, Resolution::new(3840, 2160));
        assert_eq!(capabilities.frame_rates, [24, 25, 30, 50, 60]);
    }
}
