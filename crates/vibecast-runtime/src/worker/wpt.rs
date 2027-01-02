//! Run each upstream WPT document in a fresh production receiver realm.
//! The local fixture in tools/wpt supplies the upstream scripts and report hook.
use super::*;

mod decode;

#[test]
#[ignore = "requires the WPT fixture server (python3 tools/wpt/mse.py)"]
fn media_source() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let port: u16 = std::env::var("WPT_PORT").unwrap().parse().unwrap();
    let base = Url::parse(&format!("http://127.0.0.1:{port}/media-source/")).unwrap();
    let mut failed = 0;
    for name in std::env::var("WPT_PAGES").unwrap().lines() {
        let host = Rc::new(Host {
            page: base.join(name).unwrap(),
            capabilities: serde_json::json!({
                "device": {}, "hdr": [], "audio":["aac","opus","vorbis","mp3","flac","heaac","aac-mpeg2"], "video":["h264","vp8","vp9"],
                "width":1920, "height":1080, "frameRates":[60], "language":"en"
            })
            .to_string(),
            cookies: Default::default(),
            xhr: Default::default(),
            scripts: Default::default(),
            presentations: Default::default(),
            client: Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap(),
            handle: rt.handle().clone(),
            cancelled: Default::default(),
            deadline: Cell::new(Instant::now() + TIME),
            requests: Default::default(),
        });
        let result =
            run_page(host).unwrap_or_else(|e| serde_json::json!({"error":format!("{e:?}")}));
        if result["ok"] != true {
            failed += 1;
        }
        println!("WPT {name} {result}");
    }
    assert_eq!(failed, 0, "WPT pages with failures or incomplete results");
}

fn run_page(host: Rc<Host>) -> Result<Value> {
    let html = host.read(host.page.clone(), Resource::Document)?;
    let page = initialize(host.clone(), &html)?;
    // Receiver bootstrap returns when the next timer is over two seconds
    // away. WPT also uses longer timers to check for unexpected events.
    // Let them run before reporting, unless playback needs the next turn.
    page.context.with(|ctx| -> Result<()> {
        while !host.expired()
            && ctx.eval::<bool, _>(
                "!!globalThis.wptReport && !wptReport.complete && !JSON.parse(__take()).actions.length",
            )?
        {
            let Some(ms) = ctx.eval::<Option<u64>, _>("__delay()")? else {
                break;
            };
            let remaining = host.deadline.get().saturating_duration_since(Instant::now());
            if Duration::from_millis(ms) >= remaining {
                break;
            }
            tick(&ctx, &host)?;
        }
        Ok(())
    })?;
    let frames = if std::env::var("WPT_DECODE").as_deref() == Ok("1") {
        page.context.with(|ctx| decode::play(&ctx, &host))?
    } else {
        None
    };
    let report: String = page
        .context
        .with(|ctx| ctx.eval("JSON.stringify(globalThis.wptReport || null)"))?;
    let mut report: Value = serde_json::from_str(&report).map_err(|_| Error::Invalid)?;
    if let Some(count) = frames {
        report["decodedFrames"] = count.into();
    }
    Ok(report)
}
