//! Resolve client-stitched templates off the hub. Templates and wrapper URLs
//! stay private. A missing or malformed response leaves the programme playable.
use cast_messages::AdSchedule;
use roxmltree::{Document, Node, ParsingOptions};
use serde_json::{json, Value};
use std::time::Duration;
use vibecast_sdk::{PlaybackMedia, PlayerCapabilities};

const MAX_XML: usize = 1024 * 1024;
const MAX_ADS: usize = 64;

fn parse(xml: &str) -> Option<Document<'_>> {
    Document::parse_with_options(
        xml,
        ParsingOptions {
            nodes_limit: 16_384,
            allow_dtd: false,
            ..Default::default()
        },
    )
    .ok()
}

fn child<'a, 'b>(node: Node<'a, 'b>, name: &str) -> Option<Node<'a, 'b>> {
    node.children().find(|n| n.tag_name().name() == name)
}

fn text<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    child(node, name)?
        .text()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(super) fn valid_url(url: &str) -> bool {
    url.len() <= 8192
        && url::Url::parse(url).is_ok_and(|u| {
            matches!(u.scheme(), "http" | "https")
                && u.has_host()
                && u.username().is_empty()
                && u.password().is_none()
        })
}

async fn response(request: &Value) -> Option<String> {
    if let Some(xml) = request["adsResponse"].as_str() {
        return (xml.len() <= MAX_XML).then(|| xml.to_owned());
    }
    let url = request["adTagUrl"].as_str().filter(|s| valid_url(s))?;
    // Do not share provider cookies with third-party ad servers.
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::limited(3))
        .timeout(Duration::from_secs(4))
        .build()
        .ok()?;
    let mut res = client.get(url).send().await.ok()?.error_for_status().ok()?;
    let mut bytes = vec![];
    while let Some(chunk) = res.chunk().await.ok()? {
        if chunk.len() > MAX_XML - bytes.len() {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).ok()
}

fn offset(value: &str, duration: Option<f64>) -> Option<f64> {
    if let Some(percent) = value.strip_suffix('%') {
        let n = percent.parse::<f64>().ok()?;
        return (0.0..=100.0).contains(&n).then_some(duration? * n / 100.);
    }
    let mut parts = value.split(':');
    let h = parts.next()?.parse::<u32>().ok()?;
    let m = parts.next()?.parse::<u32>().ok()?;
    let s = parts.next()?.parse::<f64>().ok()?;
    (parts.next().is_none() && m < 60 && (0.0..60.).contains(&s))
        .then_some(f64::from(h) * 3600. + f64::from(m) * 60. + s)
}

pub(super) async fn schedule(media: &mut PlaybackMedia) {
    let Some(ads) = &mut media.ads else { return };
    let Some(request) = ads.vmap_ads_request.take() else {
        return;
    };
    if !ads.breaks.is_empty() || !ads.break_clips.is_empty() {
        return;
    }
    if let Some(xml) = response(&request).await {
        vmap(&xml, media.duration, ads);
    }
}

fn vmap(xml: &str, duration: Option<f64>, ads: &mut AdSchedule) {
    let Some(doc) = parse(xml) else { return };
    let root = doc.root_element();
    if root.tag_name().name() != "VMAP" {
        return;
    }
    for (i, br) in root
        .children()
        .filter(|n| n.tag_name().name() == "AdBreak")
        .take(MAX_ADS)
        .enumerate()
    {
        let position = match br.attribute("timeOffset") {
            Some("start") => 0.,
            Some("end") => -1.,
            Some(t) => match offset(t, duration) {
                Some(pos) => pos,
                None => continue,
            },
            None => continue,
        };
        let id = br
            .attribute("breakId")
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("VMAP:{i}"));
        if ads.breaks.iter().any(|b| b["id"] == id) {
            continue;
        }
        let mut keys = vec![];
        for source in br.children().filter(|n| n.tag_name().name() == "AdSource") {
            if ads.break_clips.len() >= MAX_ADS {
                break;
            }
            let request = if let Some(url) = text(source, "AdTagURI") {
                json!({"adTagUrl":url})
            } else if let Some(data) = child(source, "VASTAdData").and_then(|n| child(n, "VAST")) {
                json!({"adsResponse":&xml[data.range()]})
            } else {
                continue;
            };
            let key = format!("VMAP_CLIP:{}", ads.break_clips.len());
            ads.break_clips
                .push(json!({"id":key,"vastAdsRequest":request}));
            keys.push(key);
        }
        if !keys.is_empty() {
            ads.breaks
                .push(json!({"id":id,"position":position,"breakClipIds":keys,"isWatched":false}));
        }
    }
}

fn number(n: Node<'_, '_>, key: &str) -> u32 {
    n.attribute(key)
        .and_then(|v| v.parse().ok())
        .unwrap_or_default()
}

fn linear(ad: Node<'_, '_>, caps: &PlayerCapabilities) -> Option<Value> {
    let creatives = child(ad, "Creatives")?;
    let linear = creatives
        .children()
        .filter_map(|n| child(n, "Linear"))
        .next()?;
    let duration = offset(text(linear, "Duration")?, None).filter(|v| *v > 0.)?;
    let max = &caps.max_resolution;
    let file = child(linear, "MediaFiles")?
        .children()
        .filter(|n| {
            n.tag_name().name() == "MediaFile"
                && n.attribute("apiFramework").is_none()
                && n.text().is_some_and(|s| valid_url(s.trim()))
                && n.attribute("type").is_some_and(|t| {
                    t.starts_with("audio/")
                        || t.starts_with("video/")
                        || matches!(
                            t,
                            "application/dash+xml"
                                | "application/x-mpegURL"
                                | "application/vnd.apple.mpegurl"
                        )
                })
                && number(*n, "width") <= max.width
                && number(*n, "height") <= max.height
        })
        .max_by_key(|n| {
            (
                number(*n, "height"),
                number(*n, "width"),
                number(*n, "bitrate"),
            )
        })?;
    let mut clip = json!({"contentId":file.text()?.trim(),"contentType":file.attribute("type")?,"duration":duration});
    if let Some(title) = text(ad, "AdTitle") {
        clip["title"] = title.into();
    }
    if let Some(skip) = linear
        .attribute("skipoffset")
        .and_then(|s| offset(s, Some(duration)))
    {
        clip["whenSkippable"] = skip.into();
    }
    if let Some(link) = child(linear, "VideoClicks")
        .and_then(|n| text(n, "ClickThrough"))
        .filter(|s| valid_url(s))
    {
        clip["clickThroughUrl"] = link.into();
    }
    Some(clip)
}

// Limit the entire chain, including nested wrappers and redirects.
pub(super) async fn resolve(mut request: Value, caps: &PlayerCapabilities) -> Vec<Value> {
    for _ in 0..=5 {
        let Some(xml) = response(&request).await else {
            break;
        };
        let Some(doc) = parse(&xml) else { break };
        let root = doc.root_element();
        if root.tag_name().name() != "VAST" {
            break;
        }
        let mut ads: Vec<_> = root
            .children()
            .filter(|n| n.tag_name().name() == "Ad")
            .take(MAX_ADS)
            .collect();
        ads.sort_by_key(|n| number(*n, "sequence"));
        let mut clips = vec![];
        let mut wrapper = None;
        for ad in ads {
            if let Some(clip) = child(ad, "InLine").and_then(|n| linear(n, caps)) {
                clips.push(clip);
                if ad.attribute("sequence").is_none() {
                    break;
                }
            } else if let Some(url) = child(ad, "Wrapper").and_then(|w| text(w, "VASTAdTagURI")) {
                wrapper.get_or_insert(url);
            }
        }
        if !clips.is_empty() {
            return clips;
        }
        let Some(url) = wrapper else { break };
        request = json!({"adTagUrl":url});
    }
    vec![]
}

#[cfg(test)]
mod tests {
    use super::*;
    use cast_messages::StreamType;

    const VAST: &str = r#"<VAST><Ad><InLine><AdTitle>Spot</AdTitle>
        <Creatives><Creative><Linear skipoffset="25%">
        <Duration>00:00:10.500</Duration>
        <VideoClicks><ClickThrough>https://example.org/click</ClickThrough></VideoClicks>
        <MediaFiles>
        <MediaFile type="video/mp4" height="2160">https://example.org/uhd</MediaFile>
        <MediaFile type="video/mp4" height="1080" bitrate="8000">https://example.org/hd</MediaFile>
        <MediaFile type="video/mp4" height="1080" bitrate="4000">https://example.org/low</MediaFile>
        <MediaFile type="video/mp4" height="1080" bitrate="9000">file:///invalid</MediaFile>
        </MediaFiles></Linear></Creative></Creatives></InLine></Ad></VAST>"#;

    #[tokio::test]
    async fn inline_vmap_selects_quality_and_translates_timing() {
        let xml = format!(
            r#"<VMAP><AdBreak timeOffset="50%"><AdSource><VASTAdData>{VAST}</VASTAdData></AdSource></AdBreak>
          <AdBreak timeOffset="end"><AdSource><AdTagURI>https://example.org/post</AdTagURI></AdSource></AdBreak>
          <AdBreak timeOffset="00:62:01"><AdSource><AdTagURI>https://example.org/bad</AdTagURI></AdSource></AdBreak></VMAP>"#
        );
        let mut ads = AdSchedule::default();
        vmap(&xml, Some(500.), &mut ads);
        assert_eq!(ads.breaks.len(), 2);
        assert_eq!(ads.breaks[0]["position"], 250.);
        assert_eq!(ads.breaks[1]["position"], -1.);
        let request = &ads.break_clips[0]["vastAdsRequest"];
        let mut caps = PlayerCapabilities::default();
        let clips = resolve(request.clone(), &caps).await;
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0]["contentId"], "https://example.org/hd");
        assert_eq!(clips[0]["clickThroughUrl"], "https://example.org/click");
        assert_eq!(clips[0]["whenSkippable"], 2.625);
        caps.max_resolution = vibecast_sdk::Resolution::new(3840, 2160);
        assert_eq!(
            resolve(request.clone(), &caps).await[0]["contentId"],
            "https://example.org/uhd"
        );
    }

    #[tokio::test]
    async fn manual_breaks_override_vmap() {
        let mut media = PlaybackMedia::new("one", vec![], StreamType::Buffered);
        media.ads = Some(AdSchedule {
            breaks: vec![json!({"id":"manual"})],
            vmap_ads_request: Some(json!({"adsResponse":"<VMAP/>"})),
            ..Default::default()
        });
        schedule(&mut media).await;
        let ads = media.ads.unwrap();
        assert_eq!(ads.breaks, vec![json!({"id":"manual"})]);
        assert!(ads.vmap_ads_request.is_none());
    }

    #[tokio::test]
    async fn malformed_and_oversized_templates_yield_no_clips() {
        for xml in [
            "<VAST>".to_owned(),
            format!("<!DOCTYPE VAST>{VAST}"),
            format!("{}{VAST}", " ".repeat(MAX_XML)),
        ] {
            assert!(
                resolve(json!({"adsResponse":xml}), &PlayerCapabilities::default())
                    .await
                    .is_empty()
            );
        }
    }
}
