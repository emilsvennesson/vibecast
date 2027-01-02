//! One connection per secure document. CDM completions share the worker's
//! normal event pump, including while a receiver callback awaits a promise.
use super::{Ctx, Function, Host, Result};
use std::cell::{Cell, OnceCell};
use std::rc::Rc;
use vibecast_eme::backend::{Connection, Operation};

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

impl Host {
    pub(super) async fn next_event(&self) -> (String, Option<Vec<u8>>) {
        let Some(connection) = self
            .eme
            .connection
            .get()
            .filter(|_| !self.eme.disconnected.get())
        else {
            return self.xhr.next().await;
        };
        tokio::select! {
            event = self.xhr.next() => event,
            reply = connection.next() => {
                if reply.is_none() {
                    self.eme.disconnected.set(true);
                }
                self.eme.response.set(serde_json::to_string(&reply).ok());
                (r#"{"type":"eme"}"#.into(),None)
            }
        }
    }
}

pub(super) fn install<'js>(
    ctx: &Ctx<'js>,
    host: &Rc<Host>,
    fire: Function<'js>,
    allowed: bool,
) -> Result<()> {
    let owner = host.clone();
    let send = Function::new(ctx.clone(), move |id: u32, data: String| {
        if !allowed || owner.expired() || owner.eme.disconnected.get() || data.len() > super::MAX {
            return false;
        }
        let Ok(operation) = serde_json::from_str::<Operation>(&data) else {
            return false;
        };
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
        let connection = &owner.eme.connection;
        if connection.get().is_none() {
            let Some(port) = owner
                .backend
                .as_ref()
                .and_then(|b| b.open(&owner.page.origin().ascii_serialization()))
            else {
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
    let owner = host.clone();
    let receive = Function::new(ctx.clone(), move || owner.eme.response.take())?;
    let sessions: Function = ctx.eval(include_str!("../eme-session.js"))?;
    let create: Function = install.call((
        send,
        receive,
        sessions,
        fire,
        allowed && host.backend.is_some(),
    ))?;
    install_access(ctx, host, allowed, Some(create))
}

pub(super) fn install_access<'js>(
    ctx: &Ctx<'js>,
    host: &Host,
    allowed: bool,
    create: Option<Function<'js>>,
) -> Result<()> {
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
