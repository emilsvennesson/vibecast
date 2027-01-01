#![forbid(unsafe_code)]
uniffi::setup_scaffolding!();

use cast_media::{Command, MediaSession};
use cast_receiver::{
    async_trait,
    messages::{IdleReason, LaunchRequest, LoadRequest, PlayerState, Volume},
    namespace::MEDIA,
    Application, Channel, DeviceIdentity, Event, Handler, ReceiverParams, RunningReceiver, Sender,
    SessionError,
};
use serde_json::{json, Value};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use tokio::runtime::Runtime;

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum ReceiverError {
    #[error("could not load device certificate or configure TLS")]
    Certificate,
    #[error("could not start receiver")]
    Startup,
    #[error("invalid message or media state")]
    Invalid,
    #[error("session or connection closed")]
    Closed,
    #[error("consumer fell behind, event queue full")]
    Overflow,
}

#[derive(uniffi::Record)]
pub struct Config {
    pub name: String,
    pub device_id: String,
    pub certs: String,
    pub local_ip: String,
    pub bind_host: String,
    pub advertise: bool,
    pub app_id: String,
    pub namespaces: Vec<String>,
    pub media: bool,
}

fn load_data(load: &LoadRequest) -> Value {
    let mut data = json!({"type":"LOAD","requestId":load.request_id,"media":load.media,
        "autoplay":load.autoplay,"customData":load.custom_data,
        "activeTrackIds":load.active_track_ids, "playbackRate":load.playback_rate});
    if let Some(time) = load.current_time {
        data["currentTime"] = json!(cast_media::stream_time(&load.media.ads, time));
    }
    data
}

struct Session {
    channel: Channel,
    event_tx: mpsc::SyncSender<String>,
    media: Option<MediaSession>,
}
type Active = Arc<tokio::sync::Mutex<Option<Session>>>;

struct Host {
    config: Config,
    active: Active,
    events: mpsc::SyncSender<String>,
    overflow: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait]
impl Handler for Host {
    type Input = ();
    fn supports(&self, id: &str) -> bool {
        id == self.config.app_id
    }
    async fn launch(
        &mut self,
        req: &LaunchRequest,
        channel: Channel,
        volume: Volume,
    ) -> Result<Application, SessionError> {
        let mut namespaces = self.config.namespaces.clone();
        if self.config.media {
            namespaces.push(MEDIA.into());
        }
        self.events
            .try_send(json!({"kind":"launch","session":channel.id,"app":req.app_id}).to_string())
            .map_err(|_| SessionError::Busy)?;
        *self.active.lock().await = Some(Session {
            channel,
            event_tx: self.events.clone(),
            media: self.config.media.then(|| MediaSession::new(volume)),
        });
        Ok(Application {
            display_name: self.config.name.clone(),
            namespaces,
            icon_url: None,
        })
    }

    async fn event(&mut self, id: &str, event: Event) {
        let mut guard = self.active.lock().await;
        let Some(session) = guard.as_mut() else {
            return;
        };
        let mut record = json!({"session":id});
        let (kind, sender) = match event {
            Event::Connected(sender) => {
                if let Some(media) = &session.media {
                    let _ = session
                        .channel
                        .reply(&sender, MEDIA, &media.status_response(0))
                        .await;
                }
                ("connected", Some(sender))
            }
            Event::Disconnected(sender) => ("disconnected", Some(sender)),
            Event::Stopped => {
                *guard = None;
                ("stopped", None)
            }
            Event::Message {
                sender,
                namespace,
                mut data,
            } => {
                let kind = if namespace == MEDIA {
                    let Some(media) = &mut session.media else {
                        return;
                    };
                    let Some(cmd) = media.handle(&session.channel, &sender, data.clone()).await
                    else {
                        return;
                    };
                    match cmd {
                        Command::Load(load) => {
                            if data["type"] != "LOAD" || data["queueData"]["items"].is_array() {
                                data = load_data(&load);
                            } else if let Some(time) = load.current_time.filter(|t| *t != 0.) {
                                data["currentTime"] =
                                    json!(cast_media::stream_time(&load.media.ads, time));
                            }
                            media.current_media = Some(load.media);
                        }
                        Command::Stop(id) => data = json!({"type":"STOP","requestId":id}),
                        Command::Seek(id, time, resume) => {
                            data = json!({"type":"SEEK","requestId":id,"currentTime":time,
                                "resumeState":resume.map(|play| if play {"PLAYBACK_START"} else {"PLAYBACK_PAUSE"})})
                        }
                        Command::Volume(_) => return,
                        _ => {}
                    }
                    record["generation"] = json!(media.generation);
                    "media"
                } else {
                    "message"
                };
                record["namespace"] = Value::String(namespace);
                record["data"] = data;
                (kind, Some(sender))
            }
        };
        record["kind"] = json!(kind);
        if let Some(sender) = sender {
            record["connection"] = json!(sender.connection);
            record["sender"] = json!(sender.id);
        }
        if self.events.try_send(record.to_string()).is_err() {
            self.overflow
                .store(true, std::sync::atomic::Ordering::Release);
        }
    }
}

#[derive(uniffi::Object)]
pub struct Receiver {
    runtime: Runtime,
    running: Mutex<Option<RunningReceiver>>,
    active: Active,
    events: Mutex<mpsc::Receiver<String>>,
    overflow: Arc<std::sync::atomic::AtomicBool>,
}

#[uniffi::export]
impl Receiver {
    #[uniffi::constructor]
    pub fn start(config: Config) -> Result<Arc<Self>, ReceiverError> {
        let identity = DeviceIdentity::new(
            config.name.clone(),
            "Chromecast".into(),
            config.device_id.clone(),
        );
        let mut params =
            ReceiverParams::from_manifest(identity, config.local_ip.clone(), config.certs.as_ref())
                .map_err(|_| ReceiverError::Certificate)?;
        params.bind_host = config.bind_host.clone();
        params.advertise_mdns = config.advertise;
        let runtime = Runtime::new().map_err(|_| ReceiverError::Startup)?;
        let (tx, rx) = mpsc::sync_channel(128);
        let active = Active::default();
        let overflow = Arc::default();
        let host = Host {
            config,
            events: tx,
            active: active.clone(),
            overflow: Arc::clone(&overflow),
        };
        let running = runtime
            .block_on(cast_receiver::spawn(params, host))
            .map_err(|_| ReceiverError::Startup)?;
        Ok(Arc::new(Self {
            runtime,
            running: Mutex::new(Some(running)),
            events: Mutex::new(rx),
            active,
            overflow,
        }))
    }
    pub fn port(&self) -> Result<u16, ReceiverError> {
        self.running
            .lock()
            .unwrap()
            .as_ref()
            .map(|r| r.cast_port)
            .ok_or(ReceiverError::Closed)
    }
    pub fn poll(&self) -> Result<Option<String>, ReceiverError> {
        if self
            .overflow
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            return Err(ReceiverError::Overflow);
        }
        match self
            .events
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_millis(100))
        {
            Ok(data) => Ok(Some(data)),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(_) => Err(ReceiverError::Closed),
        }
    }
    pub fn send(
        &self,
        session: String,
        connection: Option<u64>,
        sender: String,
        namespace: String,
        payload: String,
    ) -> Result<(), ReceiverError> {
        let data: Value = serde_json::from_str(&payload).map_err(|_| ReceiverError::Invalid)?;
        self.runtime.block_on(async {
            let guard = self.active.lock().await;
            let s = guard
                .as_ref()
                .filter(|s| s.channel.id == session)
                .ok_or(ReceiverError::Closed)?;
            match connection {
                Some(connection) => {
                    s.channel
                        .reply(
                            &Sender {
                                connection,
                                id: sender,
                            },
                            &namespace,
                            &data,
                        )
                        .await
                }
                None => s.channel.broadcast(&namespace, &data).await,
            }
            .map_err(|_| ReceiverError::Closed)
        })
    }
    pub fn report(&self, event: String, update: String) -> Result<(), ReceiverError> {
        let event: Value = serde_json::from_str(&event).map_err(|_| ReceiverError::Invalid)?;
        let update: Value = serde_json::from_str(&update).map_err(|_| ReceiverError::Invalid)?;
        self.runtime.block_on(async {
            let mut guard = self.active.lock().await;
            let s = guard
                .as_mut()
                .filter(|s| event["session"] == s.channel.id)
                .ok_or(ReceiverError::Closed)?;
            let media = s.media.as_mut().ok_or(ReceiverError::Invalid)?;
            if event["generation"] != media.generation {
                return Err(ReceiverError::Closed);
            }
            let request = if update["local"] == true {
                0
            } else {
                event["data"]["requestId"]
                    .as_i64()
                    .ok_or(ReceiverError::Invalid)?
            };
            let state = serde_json::from_value(update["state"].clone())
                .map_err(|_| ReceiverError::Invalid)?;
            let reason: Option<IdleReason> = serde_json::from_value(update["reason"].clone())
                .map_err(|_| ReceiverError::Invalid)?;
            if reason == Some(IdleReason::Error) {
                media.fail_pending(&s.channel).await;
            }
            let position = update["position"].as_f64().unwrap_or(media.current_time);
            if state == PlayerState::Playing {
                if let Some(target) = media.break_transition(position) {
                    let mut next = event.clone();
                    next["data"] = json!({"type":"SEEK","requestId":0,"currentTime":target});
                    return s
                        .event_tx
                        .try_send(next.to_string())
                        .map_err(|_| ReceiverError::Overflow);
                }
            }
            if state == PlayerState::Idle && reason == Some(IdleReason::Finished) {
                if let Some(load) = media.advance() {
                    let mut next = event.clone();
                    next["generation"] = json!(media.generation);
                    next["data"] = load_data(&load);
                    media.current_media = Some(load.media);
                    s.event_tx
                        .try_send(next.to_string())
                        .map_err(|_| ReceiverError::Overflow)?;
                    return s
                        .channel
                        .broadcast(MEDIA, &media.status_response(0))
                        .await
                        .map_err(|_| ReceiverError::Closed);
                }
            }
            let status = media.report(
                state,
                position,
                update["duration"].as_f64(),
                reason,
                request,
            );
            if reason.is_some() {
                media.clear_media();
            }
            s.channel
                .broadcast(MEDIA, &status)
                .await
                .map_err(|_| ReceiverError::Closed)
        })
    }
    pub fn stop(&self) {
        if let Some(running) = self.running.lock().unwrap().take() {
            self.runtime.block_on(running.shutdown());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_live_loads_preserve_absent_and_explicit_start() {
        let mut load: LoadRequest = serde_json::from_value(json!({
            "requestId":1, "media":{"contentId":"event","streamType":"LIVE"}
        }))
        .unwrap();
        assert!(load_data(&load).get("currentTime").is_none());
        load.current_time = Some(0.0);
        assert_eq!(load_data(&load)["currentTime"], 0.0);
    }
}
