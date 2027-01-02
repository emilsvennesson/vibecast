//! Dedicated workers have separate QuickJS globals but share the receiver's
//! execution deadline, memory ceiling, request limits and event loop.
use super::{install_web, Error, Page, Result};
use rquickjs::{Context, Ctx, Function, Persistent};

impl Page {
    // Creating a QuickJS context takes the runtime lock. Allocate between
    // turns, only after the window has requested a worker.
    pub(super) fn prepare_worker(&self) -> Result<()> {
        let needed = self
            .context
            .with(|ctx| self.provision.clone().restore(&ctx)?.call::<_, bool>(()))?;
        if !needed {
            return Ok(());
        }
        let mut realms = self.workers.borrow_mut();
        if realms.len() >= 64 {
            return Err(Error::Limit);
        }
        let index = realms.len() + 1;
        let realm = Context::full(self.context.runtime())?;
        let host = self.host.clone();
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
                    ctx.eval::<(), _>(include_str!("../media_capabilities.js"))?;
                    ctx.eval::<(), _>(include_str!("../managed_mse.js"))?;
                    ctx.eval::<(), _>(include_str!("../chunks.js"))?;
                    ctx.eval::<(), _>(include_str!("media.js"))
                })?,
            )?;
            ctx.eval::<(), _>(include_str!("../messaging.js"))?;
            let factory: Function = ctx.eval(include_str!("scope.js"))?;
            Ok(Persistent::save(&ctx, factory))
        })?;
        realms.push(realm);
        self.context.with(|ctx| {
            let provide = self.provision.clone().restore(&ctx)?;
            provide.call::<_, ()>((start.restore(&ctx)?,))
        })?;
        Ok(())
    }
}

fn run_script(ctx: Ctx<'_>, source: String) -> rquickjs::Result<()> {
    let mut options = rquickjs::context::EvalOptions::default();
    options.strict = false;
    ctx.eval_with_options(source, options)
}
