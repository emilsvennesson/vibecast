//! Isolated child documents. Keep them off the parent's
//! module loader and CDM connection. Only serialized messages cross heaps.
use super::{
    elements, eme, install_primitives, media_url, policy::MediaPolicy, secure_context, Context,
    Ctx, Error, Function, Host, Html, Resource, Result, Runtime, Selector, Url,
};
use std::{cell::RefCell, collections::HashMap, rc::Rc};

pub(super) const LIMIT: usize = 256 * 1024;

pub(super) fn install(ctx: &Ctx<'_>, host: Rc<Host>, policy: MediaPolicy) -> rquickjs::Result<()> {
    let frames = RefCell::new(HashMap::<u32, Context>::new());
    let channel = Function::new(
        ctx.clone(),
        move |id: u32, op: String, data: String, allow: String, opaque: bool| -> Option<String> {
            let mut frames = frames.borrow_mut();
            if data.len() > LIMIT || allow.len() > LIMIT || host.expired() {
                return None;
            }
            match op.as_str() {
                "allows" => {
                    let child = media_url(&data)?;
                    return Some(
                        (!opaque && policy.delegates(&host.page, &child, &allow)).to_string(),
                    );
                }
                "open" | "navigate" if frames.len() < 4 => {
                    let (url, body, mut child_policy) = if op == "navigate" {
                        let url = media_url(&data)?;
                        let document = host.fetch(url.clone(), Resource::Frame).ok()?;
                        (url, document.body, document.media_policy)
                    } else {
                        (host.page.clone(), data.clone(), policy.clone())
                    };
                    if opaque || !policy.delegates(&host.page, &url, &allow) {
                        child_policy = MediaPolicy::default();
                    }
                    let frame = open(
                        &host,
                        id,
                        &body,
                        (op == "navigate").then_some(&url),
                        child_policy,
                        opaque,
                    )
                    .ok()?;
                    frames.insert(id, frame);
                }
                "close" => {
                    frames.remove(&id);
                    return Some("[]".into());
                }
                "message" | "timer" | "eme" => (),
                _ => return None,
            }
            frames
                .get(&id)?
                .with(|ctx| -> Result<String> {
                    if op == "message" {
                        let receive: Function = ctx.globals().get("__receive")?;
                        receive.call::<_, ()>((data,))?;
                    } else if op == "timer" || op == "eme" {
                        let name = if op == "timer" {
                            "__runTimers"
                        } else {
                            "__emeEvent"
                        };
                        let run: Function = ctx.globals().get(name)?;
                        run.call::<_, ()>(())?;
                    }
                    ctx.drain_jobs().map_err(|_| Error::Script)?;
                    let flush: Function = ctx.globals().get("__flush")?;
                    Ok(flush.call(())?)
                })
                .ok()
                .filter(|s| s.len() <= LIMIT)
        },
    )?;
    ctx.globals().set("__frameChannel", channel)?;
    ctx.eval::<(), _>(include_str!("../frames.js"))
}

fn open(
    host: &Rc<Host>,
    id: u32,
    source: &str,
    page: Option<&Url>,
    policy: MediaPolicy,
    opaque: bool,
) -> Result<Context> {
    let rt = Runtime::new()?;
    rt.set_memory_limit(4 * 1024 * 1024);
    rt.set_max_stack_size(512 * 1024);
    let guard = host.clone();
    rt.set_interrupt_handler(Some(Box::new(move || guard.expired())));
    let frame = Context::full(&rt)?;
    let document = Html::parse_document(source);
    frame.with(|ctx| -> Result<()> {
        let secure = secure_context(&host.page) && page.is_none_or(secure_context);
        install_primitives(&ctx, secure)?;
        let allowed = policy.enabled();
        policy.install(&ctx)?;
        ctx.globals().set("__elements", elements(&document)?)?;
        ctx.globals()
            .set("__parentOrigin", host.page.origin().ascii_serialization())?;
        let location = rquickjs::Object::new(ctx.clone())?;
        location.set("href", page.map_or("about:srcdoc", Url::as_str))?;
        ctx.globals().set("location", location)?;
        let origin = if opaque {
            "null".into()
        } else {
            page.unwrap_or(&host.page).origin().ascii_serialization()
        };
        ctx.globals().set("origin", origin.clone())?;
        ctx.eval::<(), _>(include_str!("../browser.js"))?;
        ctx.eval::<(), _>(include_str!("../timers.js"))?;
        ctx.eval::<(), _>(include_str!("../messaging.js"))?;
        ctx.eval::<(), _>(include_str!("frame.js"))?;
        if secure {
            let fire = ctx.globals().get("__fireEvent")?;
            eme::install(&ctx, host, fire, allowed, Some((id, origin)))?;
        }
        ctx.globals().remove("__exposeMedia")?;
        ctx.globals().remove("__mediaBytes")?;
        let selector = Selector::parse("script").map_err(|_| Error::Invalid)?;
        for tag in document.select(&selector) {
            if !matches!(
                tag.value().attr("type").unwrap_or(""),
                "" | "text/javascript" | "application/javascript"
            ) {
                continue;
            }
            let mut options = rquickjs::context::EvalOptions::default();
            options.strict = false;
            let script = if let Some(src) = tag.value().attr("src") {
                let Some(page) = page else { continue };
                let url = page.join(src).map_err(|_| Error::Invalid)?;
                if url.origin() != page.origin() || tag.value().attr("integrity").is_some() {
                    return Err(Error::ScriptOrigin);
                }
                host.read(url, Resource::FrameScript)?
            } else {
                tag.text().collect::<String>()
            };
            ctx.eval_with_options::<(), _>(script, options)?;
            ctx.drain_jobs().map_err(|_| Error::Script)?;
        }
        Ok(())
    })?;
    Ok(frame)
}
