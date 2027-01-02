//! Dedicated workers have separate QuickJS globals but share the receiver's
//! execution deadline, memory ceiling, request limits and event loop.
use super::{install_web, Host};
use rquickjs::{Context, Ctx, Function, Persistent, Runtime};
use std::rc::Rc;

// Creating a context locks the runtime, so reserve the realms before entering
// the receiver. Load their web APIs only when a worker actually starts.
pub(super) fn install(
    rt: &Runtime,
    window: &Context,
    host: &Rc<Host>,
) -> rquickjs::Result<Vec<Context>> {
    let mut realms = Vec::new();
    for index in 1..=8 {
        let realm = Context::full(rt)?;
        let host = host.clone();
        let start = realm.with(|ctx| -> rquickjs::Result<_> {
            ctx.globals().set("__workerIndex", index)?;
            ctx.globals().set(
                "__prepareWorker",
                Function::new(ctx.clone(), move |ctx: Ctx<'_>| {
                    install_web(&ctx, &host)?;
                    ctx.globals()
                        .set("__runScript", Function::new(ctx.clone(), run_script)?)?;
                    ctx.eval::<(), _>(include_str!("../browser.js"))?;
                    ctx.eval::<(), _>(include_str!("../fetch.js"))?;
                    ctx.eval::<(), _>(include_str!("../messaging.js"))?;
                    ctx.eval::<(), _>(include_str!("../managed_mse.js"))?;
                    ctx.eval::<(), _>(include_str!("media.js"))
                })?,
            )?;
            let factory: Function = ctx.eval(include_str!("scope.js"))?;
            Ok(Persistent::save(&ctx, factory))
        })?;
        window.with(|ctx| {
            let factories: rquickjs::Array = ctx.eval("globalThis.__workers ??= []")?;
            factories.set(index - 1, start.restore(&ctx)?)
        })?;
        realms.push(realm);
    }
    Ok(realms)
}

fn run_script(ctx: Ctx<'_>, source: String) -> rquickjs::Result<()> {
    let mut options = rquickjs::context::EvalOptions::default();
    options.strict = false;
    ctx.eval_with_options(source, options)
}
