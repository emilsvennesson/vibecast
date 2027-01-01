//! QuickJS bindings and player resource adapter for the independent MSE engine.
use super::Host;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use rquickjs::{Ctx, Function};
use std::{rc::Rc, sync::Arc};
use vibecast_sdk::{MediaBuffer, MediaResources};

pub(super) struct Files(pub Arc<vibecast_mse::Presentation>);

impl MediaResources for Files {
    fn entry(&self) -> &'static str {
        self.0.entry()
    }

    fn buffered(&self) -> Option<Vec<MediaBuffer>> {
        Some(
            self.0
                .buffered()?
                .into_iter()
                .map(|r| MediaBuffer {
                    start: r.start,
                    end: r.end,
                })
                .collect(),
        )
    }

    fn read(&self, name: &str) -> Option<(bytes::Bytes, &'static str)> {
        self.0.read(name)
    }
}

pub(super) fn install(ctx: &Ctx<'_>, host: &Rc<Host>) -> rquickjs::Result<()> {
    let owner = host.clone();
    ctx.globals().set(
        "__openMedia",
        Function::new(ctx.clone(), move || {
            let id = uuid::Uuid::new_v4().to_string();
            owner.presentation.replace(Some((
                id.clone(),
                Arc::new(vibecast_mse::Presentation::default()),
            )));
            id
        })?,
    )?;
    let owner = host.clone();
    ctx.globals().set(
        "__resetMedia",
        Function::new(ctx.clone(), move |id: String| {
            owner
                .presentation
                .borrow()
                .as_ref()
                .is_some_and(|(key, source)| key == &id && source.reset())
        })?,
    )?;
    let owner = host.clone();
    ctx.globals().set(
        "__mediaRanges",
        Function::new(ctx.clone(), move |id: String, kind: String| {
            let active = owner.presentation.borrow();
            let (_, source) = active.as_ref().filter(|(key, _)| key == &id)?;
            Some(source.ranges(&kind))
        })?,
    )?;
    let owner = host.clone();
    ctx.globals().set(
        "__removeMedia",
        Function::new(
            ctx.clone(),
            move |id: String, kind: String, start: f64, end: f64| {
                owner
                    .presentation
                    .borrow()
                    .as_ref()
                    .is_some_and(|(key, source)| key == &id && source.remove(&kind, start, end))
            },
        )?,
    )?;
    let owner = host.clone();
    ctx.globals().set(
        "__makeMediaRoom",
        Function::new(
            ctx.clone(),
            move |id: String, incoming: usize, position: f64| {
                let active = owner.presentation.borrow();
                let (_, source) = active.as_ref().filter(|(key, _)| key == &id)?;
                source.make_room(incoming, position)
            },
        )?,
    )?;
    let owner = host.clone();
    ctx.globals().set(
        "__appendMedia",
        Function::new(
            ctx.clone(),
            move |id: String, kind: String, data: Option<String>| {
                let active = owner.presentation.borrow();
                let (_, source) = active.as_ref().filter(|(key, _)| key == &id)?;
                let Some(data) = data else {
                    source.abort(&kind);
                    return Some(true);
                };
                if data.len() > (16 * 1024 * 1024usize).div_ceil(3) * 4 || owner.expired() {
                    return None;
                }
                source.append(&kind, &STANDARD.decode(data).ok()?)?;
                Some(true)
            },
        )?,
    )?;
    let owner = host.clone();
    ctx.globals().set(
        "__endMedia",
        Function::new(ctx.clone(), move |id: String, detach: bool| {
            let mut active = owner.presentation.borrow_mut();
            let Some((_, source)) = active.as_ref().filter(|(key, _)| key == &id) else {
                return false;
            };
            if detach {
                active.take();
                true
            } else {
                source.end()
            }
        })?,
    )?;
    Ok(())
}
