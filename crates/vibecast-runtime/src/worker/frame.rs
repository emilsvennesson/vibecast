//! Sandboxed srcdoc documents have opaque origins. Keep them off the page's
//! module loader and CDM connection. Only serialized messages cross heaps.
use super::{
    elements, install_primitives, secure_context, Context, Ctx, Error, Function, Host, Html,
    Result, Runtime, Selector,
};
use std::{cell::RefCell, collections::HashMap, rc::Rc};

const LIMIT: usize = 256 * 1024;

pub(super) fn install(ctx: &Ctx<'_>, host: Rc<Host>) -> rquickjs::Result<()> {
    let frames = RefCell::new(HashMap::<u32, Context>::new());
    let channel = Function::new(
        ctx.clone(),
        move |id: u32, op: String, data: String| -> Option<String> {
            let mut frames = frames.borrow_mut();
            if data.len() > LIMIT || host.expired() {
                return None;
            }
            match op.as_str() {
                "open" if frames.len() < 4 => {
                    let frame = open(&host, &data).ok()?;
                    frames.insert(id, frame);
                }
                "close" => {
                    frames.remove(&id);
                    return Some("[]".into());
                }
                "message" => (),
                _ => return None,
            }
            frames
                .get(&id)?
                .with(|ctx| -> Result<String> {
                    if op == "message" {
                        let receive: Function = ctx.globals().get("__receive")?;
                        receive.call::<_, ()>((data,))?;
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

fn open(host: &Rc<Host>, source: &str) -> Result<Context> {
    let rt = Runtime::new()?;
    rt.set_memory_limit(4 * 1024 * 1024);
    rt.set_max_stack_size(512 * 1024);
    let guard = host.clone();
    rt.set_interrupt_handler(Some(Box::new(move || guard.expired())));
    let frame = Context::full(&rt)?;
    let document = Html::parse_document(source);
    frame.with(|ctx| -> Result<()> {
        install_primitives(&ctx)?;
        ctx.globals().set("__elements", elements(&document)?)?;
        ctx.globals()
            .set("__parentOrigin", host.page.origin().ascii_serialization())?;
        ctx.globals()
            .set("isSecureContext", secure_context(&host.page))?;
        ctx.eval::<(), _>("globalThis.location = {href:'about:srcdoc'}")?;
        ctx.eval::<(), _>(include_str!("../browser.js"))?;
        ctx.eval::<(), _>(include_str!("../messaging.js"))?;
        ctx.eval::<(), _>(include_str!("frame.js"))?;
        let selector = Selector::parse("script").map_err(|_| Error::Invalid)?;
        for tag in document.select(&selector) {
            if tag.value().attr("src").is_some()
                || !matches!(
                    tag.value().attr("type").unwrap_or(""),
                    "" | "text/javascript" | "application/javascript"
                )
            {
                continue;
            }
            let mut options = rquickjs::context::EvalOptions::default();
            options.strict = false;
            ctx.eval_with_options::<(), _>(tag.text().collect::<String>(), options)?;
            ctx.drain_jobs().map_err(|_| Error::Script)?;
        }
        Ok(())
    })?;
    Ok(frame)
}
