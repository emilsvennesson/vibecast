//! Run each upstream WPT document in a fresh production receiver realm.
//! The local fixture in tools/wpt supplies the upstream scripts and report hook.
use super::*;

mod decode;
mod eme;
mod frames;

#[test]
#[ignore = "requires the WPT fixture server (python3 tools/wpt/mse.py)"]
fn media_source() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let port: u16 = std::env::var("WPT_PORT").unwrap().parse().unwrap();
    let suite = std::env::var("WPT_SUITE").unwrap_or_else(|_| "media-source".into());
    let base = Url::parse(&format!("http://127.0.0.1:{port}/{suite}/")).unwrap();
    let mut failed = 0;
    for name in std::env::var("WPT_PAGES").unwrap().lines() {
        let profiles = vec![serde_json::from_value(serde_json::json!({
                "keySystem":"org.w3.clearkey",
                "configuration":{
                    "initDataTypes":["keyids","cenc"],
                    "audioCapabilities":[{"contentType":"audio/mp4; codecs=mp4a.40.2","encryptionScheme":"cenc"}],
                    "videoCapabilities":[
                        {"contentType":"video/mp4; codecs=avc1.4d401e","encryptionScheme":"cenc"},
                        {"contentType":"video/mp4; codecs=vp09.00.10.08","encryptionScheme":"cenc"}
                    ],
                    "persistentState":"not-allowed","distinctiveIdentifier":"not-allowed"
                }
            })).unwrap()];
        let player = Arc::new(eme::Player::new(profiles.clone()));
        let decoder = PlayerCapabilities {
            audio_codecs: [
                "aac",
                "opus",
                "vorbis",
                "mp3",
                "flac",
                "iamf.000.000.opus",
                "heaac",
                "aac-mpeg2",
            ]
            .map(String::from)
            .into(),
            video_codecs: ["h264", "vp8", "vp9"].map(String::from).into(),
            ..Default::default()
        };
        let mut page = base.join(name).unwrap();
        // HTTP on loopback is trustworthy. Give explicit insecure-context
        // tests a non-loopback origin while keeping every request local.
        if name.ends_with(".http.html") {
            page.set_host(Some("insecure.test")).unwrap();
        }
        let host = Rc::new(Host {
            page,
            capabilities: serde_json::json!({
                "userAgent":crate::DeviceProfile::default().user_agent,
                "device": {}, "hdr": [], "audio":decoder.audio_codecs, "video":decoder.video_codecs,
                "width":1920, "height":1080, "frameRates":[60], "language":"en"
            })
            .to_string(),
            decoder: Rc::new(decoder),
            backend: Some(player.clone()),
            eme: Default::default(),
            eme_profiles: profiles,
            cookies: Default::default(),
            xhr: Default::default(),
            sockets: Default::default(),
            scripts: Default::default(),
            presentations: Default::default(),
            client: Client::builder()
                .no_proxy()
                .resolve("insecure.test", ([127, 0, 0, 1], port).into())
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            handle: rt.handle().clone(),
            cancelled: Default::default(),
            deadline: Cell::new(Instant::now() + TIME),
            requests: Default::default(),
        });
        let result = run_page(host, &player)
            .unwrap_or_else(|e| serde_json::json!({"error":format!("{e:?}")}));
        if result["ok"] != true {
            failed += 1;
        }
        println!("WPT {name} {result}");
    }
    assert_eq!(failed, 0, "WPT pages with failures or incomplete results");
}

fn run_page(host: Rc<Host>, player: &eme::Player) -> Result<Value> {
    let document = host.fetch(host.page.clone(), Resource::Document)?;
    // WPT documents do not start CAF. Service the first player command
    // directly instead of accumulating loads while waiting for CAF startup.
    let page = load_document(host.clone(), document)?;
    while !host.expired() {
        let delay = page.context.with(|ctx| -> Result<Option<u64>> {
            if !ctx.eval::<bool, _>(
                "!!globalThis.wptReport && !wptReport.complete &&
                 !JSON.parse(__take()).actions.some(a=>a.type!=='information')",
            )? {
                return Ok(None);
            }
            if host.xhr.active() || player.ready() {
                return Ok(Some(0));
            }
            Ok(ctx.eval("__delay()")?)
        })?;
        let Some(ms) = delay else {
            break;
        };
        let remaining = host
            .deadline
            .get()
            .saturating_duration_since(Instant::now());
        if Duration::from_millis(ms) >= remaining {
            break;
        }
        page.tick()?;
    }
    let frames = if std::env::var("WPT_DECODE").as_deref() == Ok("1") {
        decode::play(&page, player)?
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
