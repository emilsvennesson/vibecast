//! One connection per secure document. CDM completions share the worker's
//! normal event pump, including while a receiver callback awaits a promise.
use super::{Ctx, Function, Host, Result};
use futures_util::{stream::FuturesUnordered, StreamExt};
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::{Rc, Weak};
use vibecast_eme::backend::{Connection, Operation};

// A display needs video support. A speaker can instead use an audio
// capability. A restricted 1:9 pattern does not imply general CBCS.
pub(super) fn supports_cbcs(
    profiles: &[vibecast_eme::Profile],
    decoder: &vibecast_sdk::PlayerCapabilities,
    display: bool,
) -> bool {
    profiles.iter().any(|profile| {
        let config = &profile.configuration;
        let (kind, tracks) = if display {
            ("video", &config.video_capabilities)
        } else {
            ("audio", &config.audio_capabilities)
        };
        !profile.key_system.is_empty()
            && config.session_types.iter().any(|s| s == "temporary")
            && tracks.iter().any(|track| {
                track.encryption_scheme.as_deref() == Some("cbcs")
                    && super::parse_track_mime(&track.content_type, kind).is_some_and(|media| {
                        media.type_ == kind
                            && media.subtype == "mp4"
                            && media
                                .get_parameter("codecs")
                                .is_some_and(|codec| decoder.supports_media_codec(codec, display))
                    })
            })
    })
}

#[derive(Default)]
pub(super) struct Port {
    connection: OnceCell<Box<dyn Connection>>,
    disconnected: Cell<bool>,
    response: Cell<Option<String>>,
}

impl Port {
    pub(super) fn attachment(
        &self,
        value: &serde_json::Value,
    ) -> Result<Option<vibecast_eme::backend::Attachment>> {
        if value.is_null() {
            return Ok(None);
        }
        let (element_id, keys_id) = serde_json::from_value::<(u32, u32)>(value.clone())
            .map_err(|_| super::Error::Invalid)?;
        let port = self
            .connection
            .get()
            .filter(|_| !self.disconnected.get())
            .ok_or(super::Error::Invalid)?;
        Ok(Some(vibecast_eme::backend::Attachment {
            document_id: port.document_id().to_owned(),
            element_id,
            keys_id,
        }))
    }
}

#[derive(Default)]
pub(super) struct Documents {
    pub(super) root: Rc<Port>,
    // Only the child heap keeps its connection alive across worker turns.
    frames: RefCell<Vec<(u32, Weak<Port>)>>,
}

impl Host {
    pub(super) async fn next_event(&self) -> (String, Option<bytes::Bytes>) {
        let frames = self
            .eme
            .frames
            .borrow()
            .iter()
            .filter_map(|(id, weak)| Some((Some(*id), weak.upgrade()?)))
            .collect::<Vec<_>>();
        let mut replies = std::iter::once((None, &self.eme.root))
            .chain(frames.iter().map(|(id, port)| (*id, port)))
            .filter_map(|(frame, port)| {
                let connection = port.connection.get().filter(|_| !port.disconnected.get())?;
                Some(async move { (frame, port, connection.next().await) })
            })
            .collect::<FuturesUnordered<_>>();
        if replies.is_empty() {
            return self.xhr.next().await;
        }
        tokio::select! {
            event = self.xhr.next() => event,
            Some((frame,port,reply)) = replies.next() => {
                if reply.is_none() {
                    port.disconnected.set(true);
                }
                port.response.set(serde_json::to_string(&reply).ok());
                (serde_json::json!({"type":"eme","frame":frame}).to_string(),None)
            }
        }
    }
}

pub(super) fn install<'js>(
    ctx: &Ctx<'js>,
    host: &Rc<Host>,
    fire: Function<'js>,
    allowed: bool,
    frame: Option<(u32, String)>,
) -> Result<()> {
    let child = frame.is_some();
    let (port, origin) = if let Some((id, origin)) = frame {
        let port = Rc::new(Port::default());
        let mut frames = host.eme.frames.borrow_mut();
        frames.retain(|(_, weak)| weak.strong_count() > 0);
        frames.push((id, Rc::downgrade(&port)));
        (port, origin)
    } else {
        (
            host.eme.root.clone(),
            host.page.origin().ascii_serialization(),
        )
    };
    let receive = Function::new(ctx.clone(), {
        let port = port.clone();
        move || port.response.take()
    })?;
    let owner = host.clone();
    let send = Function::new(ctx.clone(), move |id: u32, data: String| {
        if !allowed || owner.expired() || port.disconnected.get() || data.len() > super::MAX {
            return false;
        }
        let Ok(operation) = serde_json::from_str::<Operation>(&data) else {
            return false;
        };
        // The player has one playback surface, owned by the receiver.
        if child && matches!(operation, Operation::SetMediaKeys { .. }) {
            return false;
        }
        if let Operation::CreateMediaKeys {
            key_system,
            configuration,
            ..
        } = &operation
        {
            let selected = vibecast_eme::select(
                key_system,
                std::slice::from_ref(configuration),
                &owner.eme_profiles,
            );
            if selected.as_ref().ok() != Some(configuration) {
                return false;
            }
        }
        let connection = &port.connection;
        if connection.get().is_none() {
            let Some(port) = owner.backend.as_ref().and_then(|b| b.open(&origin)) else {
                return false;
            };
            if connection.set(port).is_err() {
                return false;
            }
        }
        connection
            .get()
            .is_some_and(|port| port.send(id, operation))
    })?;
    let install: Function = ctx.eval(include_str!("../eme.js"))?;

    let sessions: Function = ctx.eval(include_str!("../eme-session.js"))?;
    let create: Function = install.call((
        send,
        receive,
        sessions,
        fire,
        allowed && host.backend.is_some(),
    ))?;
    let profiles = host.eme_profiles.clone();
    let select = Function::new(ctx.clone(), move |system: String, json: String| {
        let candidates: Vec<vibecast_eme::Configuration> = serde_json::from_str(&json).ok()?;
        let supported = vibecast_eme::select(&system, &candidates, &profiles).ok()?;
        serde_json::to_string(&supported).ok()
    })?;
    let install: Function = ctx.eval(include_str!("../eme-access.js"))?;
    install.call::<_, ()>((select, allowed, create))?;
    Ok(())
}

#[test]
fn cbcs_requires_a_matching_temporary_mp4_profile() {
    let mut decoder = vibecast_sdk::PlayerCapabilities::default();
    let mut profiles: [vibecast_eme::Profile; 1] = serde_json::from_value(serde_json::json!([{
        "keySystem": "example.fixture",
        "configuration": {
            "audioCapabilities": [{"contentType":"audio/mp4; codecs=mp4a.40.2", "encryptionScheme":"cbcs"}],
            "videoCapabilities": [{"contentType":"video/mp4; codecs=avc1.42E01E", "encryptionScheme":"cbcs-1-9"}]
        }
    }])).unwrap();
    assert!(supports_cbcs(&profiles, &decoder, false));
    assert!(!supports_cbcs(&profiles, &decoder, true));
    profiles[0].configuration.video_capabilities[0].encryption_scheme = Some("cbcs".into());
    assert!(supports_cbcs(&profiles, &decoder, true));
    decoder.video_codecs.clear();
    assert!(!supports_cbcs(&profiles, &decoder, true));
    profiles[0].configuration.session_types = vec!["persistent-license".into()];
    assert!(!supports_cbcs(&profiles, &decoder, false));
}
