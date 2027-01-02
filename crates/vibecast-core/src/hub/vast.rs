//! Resolve client-stitched templates off the hub. Templates and wrapper URLs
//! stay private. A missing or malformed response leaves the programme playable.
use cast_messages::{AdSchedule, PlayerState};
use roxmltree::{Document, Node, ParsingOptions};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use vibecast_sdk::{PlaybackMedia, PlaybackStream, PlayerCapabilities};

const MAX_XML: usize = 1024 * 1024;
pub(super) const MAX_ADS: usize = 64;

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

// IAB VAST 4.3 section 2.3.6.3. Never include a native player message,
// media URL or network diagnostic in an error beacon.
#[derive(Clone, Copy, Debug)]
enum Failure {
    Xml = 100,
    Schema = 101,
    Wrapper = 300,
    Timeout = 301,
    Limit = 302,
    NoAd = 303,
    Unsupported = 403,
    Playback = 405,
}

impl From<reqwest::Error> for Failure {
    fn from(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::Timeout
        } else {
            Self::Wrapper
        }
    }
}

#[derive(Clone, Default)]
struct Errors(Vec<String>);

impl Errors {
    fn collect(&mut self, node: Node<'_, '_>, content_time: f64) {
        let remaining = 32 - self.0.len();
        self.0.extend(
            node.children()
                .filter(|n| n.tag_name().name() == "Error")
                .filter_map(|n| n.text().map(str::trim))
                .filter(|url| valid_url(url))
                .take(remaining)
                .map(|url| content_url(url, content_time)),
        );
    }

    fn report(self, failure: Failure, out: &mut Vec<String>) {
        let code = (failure as u16).to_string();
        out.extend(
            self.0
                .into_iter()
                .take(32usize.saturating_sub(out.len()))
                .map(|url| url.replace("[ERRORCODE]", &code)),
        );
    }
}

fn request_macros(mut url: String) -> String {
    if url.contains("[CACHEBUSTING]") {
        let nonce = fastrand::u32(10_000_000..=99_999_999);
        url = url.replace("[CACHEBUSTING]", &nonce.to_string());
    }
    if url.contains("[TIMESTAMP]") {
        let now = time::OffsetDateTime::now_utc();
        if let Ok(stamp) = now.format(&time::format_description::well_known::Rfc3339) {
            url = url.replace("[TIMESTAMP]", &stamp.replace(':', "%3A"));
        }
    }
    url
}

fn clock(position: f64) -> String {
    let ms = (position * 1000.).round() as u64;
    format!(
        "{:02}%3A{:02}%3A{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

fn content_url(url: &str, position: f64) -> String {
    if url.contains("[CONTENTPLAYHEAD]") {
        url.replace("[CONTENTPLAYHEAD]", &clock(position))
    } else {
        url.to_owned()
    }
}

fn playhead(urls: &mut [String], position: f64) {
    for url in urls.iter_mut().filter(|url| url.contains("[ADPLAYHEAD]")) {
        *url = url.replace("[ADPLAYHEAD]", &clock(position));
    }
}

async fn response(request: &Value, content_time: f64) -> Result<String, Failure> {
    if let Some(xml) = request["adsResponse"].as_str() {
        return (xml.len() <= MAX_XML)
            .then(|| xml.to_owned())
            .ok_or(Failure::Xml);
    }
    let url = request["adTagUrl"]
        .as_str()
        .filter(|s| valid_url(s))
        .ok_or(Failure::Wrapper)?;
    // Do not share provider cookies with third-party ad servers.
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::limited(3))
        .timeout(Duration::from_secs(4))
        .build()?;
    let url = request_macros(content_url(url, content_time));
    if !valid_url(&url) {
        return Err(Failure::Wrapper);
    }
    let mut res = client.get(url).send().await?.error_for_status()?;
    let mut bytes = vec![];
    while let Some(chunk) = res.chunk().await? {
        if chunk.len() > MAX_XML - bytes.len() {
            return Err(Failure::Xml);
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).map_err(|_| Failure::Xml)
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

// Only public identifiers and timing survive into the hub. Each occurrence
// starts with the original clip IDs, so resolving a wrapper for one break
// cannot replace the ad source or watched state of another.
struct Slot {
    id: String,
    keys: Vec<String>,
    position: f64,
    relative: bool,
    repeat: Option<f64>,
}

impl Slot {
    fn at(&self, id: &str, position: f64) -> Value {
        json!({"id":id,"position":position,"breakClipIds":self.keys,"isWatched":false})
    }
}

#[derive(Default)]
pub(super) struct Deferred(Vec<Slot>);

impl Deferred {
    pub(super) fn pending(&self) -> bool {
        !self.0.is_empty()
    }

    pub(super) fn expand(&mut self, ads: &mut AdSchedule, duration: Option<f64>) -> bool {
        let Some(end) = duration.filter(|n| n.is_finite() && *n > 0.) else {
            return false;
        };
        if !self.pending() {
            return false;
        }
        let mut slots = std::mem::take(&mut self.0);
        // Reserve explicit breaks before filling the remaining schedule.
        for slot in &mut slots {
            if slot.relative {
                slot.position *= end;
                let position = if slot.position == end {
                    -1.
                } else {
                    slot.position
                };
                ads.breaks.push(slot.at(&slot.id, position));
            }
        }
        // A schedule holds at most MAX_ADS breaks. Even when every source
        // repeats we need at most that many candidates per source. Sort only
        // times and indices, so a large inline VAST is never duplicated.
        let mut candidates = Vec::new();
        for (i, slot) in slots.iter().enumerate() {
            let Some(interval) = slot.repeat else {
                continue;
            };
            for n in 1..MAX_ADS {
                let time = slot.position + interval * n as f64;
                if time >= end {
                    break;
                }
                candidates.push((time, i));
            }
        }
        candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut next = 0;
        for (time, i) in candidates {
            if ads.breaks.len() >= MAX_ADS {
                break;
            }
            // VMAP clock offsets have millisecond precision.
            if ads
                .breaks
                .iter()
                .filter_map(|b| b["position"].as_f64())
                .any(|p| (p - time).abs() < 0.0005)
            {
                continue;
            }
            let id = loop {
                let id = format!("VMAP_REPEAT:{next}");
                next += 1;
                if !ads.breaks.iter().any(|b| b["id"] == id) {
                    break id;
                }
            };
            ads.breaks.push(slots[i].at(&id, time));
        }
        ads.breaks.sort_by(|a, b| {
            let time = |br: &Value| {
                br["position"]
                    .as_f64()
                    .filter(|n| *n >= 0.)
                    .unwrap_or(f64::INFINITY)
            };
            time(a).total_cmp(&time(b))
        });
        true
    }
}

pub(super) async fn schedule(media: &mut PlaybackMedia) -> Deferred {
    let Some(ads) = &mut media.ads else {
        return Deferred::default();
    };
    let Some(request) = ads.vmap_ads_request.take() else {
        return Deferred::default();
    };
    if !ads.breaks.is_empty() || !ads.break_clips.is_empty() {
        return Deferred::default();
    }
    let Ok(xml) = response(&request, media.start_time).await else {
        return Deferred::default();
    };
    vmap(&xml, media.duration, ads)
}

fn vmap(xml: &str, duration: Option<f64>, ads: &mut AdSchedule) -> Deferred {
    let mut deferred = Deferred::default();
    let Some(doc) = parse(xml) else {
        return deferred;
    };
    let root = doc.root_element();
    if root.tag_name().name() != "VMAP" {
        return deferred;
    }
    for (i, br) in root
        .children()
        .filter(|n| n.tag_name().name() == "AdBreak")
        .take(MAX_ADS)
        .enumerate()
    {
        let Some(raw) = br.attribute("timeOffset") else {
            continue;
        };
        let position = match raw {
            "start" => 0.,
            "end" => -1.,
            t => match offset(t, Some(1.)) {
                Some(pos) => pos,
                None => continue,
            },
        };
        let id = br
            .attribute("breakId")
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("VMAP:{i}"));
        if ads.breaks.iter().any(|b| b["id"] == id) || deferred.0.iter().any(|s| s.id == id) {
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
        if keys.is_empty() {
            continue;
        }
        let repeat = br
            .attribute("repeatAfter")
            .and_then(|v| offset(v, None))
            .filter(|n| *n >= 0.001 && position >= 0.);
        let relative = raw.ends_with('%') && position > 0.;
        let slot = Slot {
            id,
            keys,
            position,
            relative,
            repeat,
        };
        if !relative {
            ads.breaks.push(slot.at(&slot.id, position));
        }
        if relative || repeat.is_some() {
            deferred.0.push(slot);
        }
    }
    deferred.expand(ads, duration);
    deferred
}

fn number(n: Node<'_, '_>, key: &str) -> u32 {
    n.attribute(key)
        .and_then(|v| v.parse().ok())
        .unwrap_or_default()
}

pub(super) struct Ad {
    pub reserves: Reserves,
    pub clip: Value,
    pub creative: Value,
    pub tracking: Tracking,
    pub alternatives: Vec<PlaybackStream>,
}

#[derive(Clone, Copy, PartialEq)]
enum Cue {
    Impression,
    Seconds(f64),
    Fraction(f64),
    Complete,
    Skip,
    Pause,
    Resume,
}

impl Cue {
    fn parse(node: Node<'_, '_>) -> Option<Self> {
        if node.tag_name().name() == "Impression" {
            return Some(Self::Impression);
        }
        Some(match node.attribute("event")? {
            "start" => Self::Seconds(0.),
            "firstQuartile" => Self::Fraction(0.25),
            "midpoint" => Self::Fraction(0.5),
            "thirdQuartile" => Self::Fraction(0.75),
            "progress" => {
                // A wrapper has no duration until its inline creative is selected.
                let raw = node.attribute("offset")?.trim();
                if raw.ends_with('%') {
                    Self::Fraction(offset(raw, Some(1.))?)
                } else {
                    Self::Seconds(offset(raw, None)?)
                }
            }
            "complete" => Self::Complete,
            "skip" => Self::Skip,
            "pause" => Self::Pause,
            "resume" => Self::Resume,
            _ => return None,
        })
    }
}

#[derive(Clone, Default)]
pub(super) struct Tracking {
    errors: Errors,
    content_time: f64,
    events: Vec<(Cue, String, u32)>,
    group: Option<uuid::Uuid>,
    duration: f64,
    last_state: Option<PlayerState>,
    position: f64,
}

impl Tracking {
    fn collect(&mut self, ad: Node<'_, '_>, linear: Option<Node<'_, '_>>) {
        for node in ad
            .children()
            .filter(|n| n.tag_name().name() == "Impression")
        {
            self.add(node, 0);
        }
        if let Some(linear) = linear {
            self.collect_linear(linear, 0);
        } else {
            for (sequence, linear) in creatives(ad) {
                self.collect_linear(linear, sequence);
            }
        }
    }

    fn collect_linear(&mut self, linear: Node<'_, '_>, sequence: u32) {
        if let Some(events) = child(linear, "TrackingEvents") {
            for node in events
                .children()
                .filter(|n| n.tag_name().name() == "Tracking")
            {
                self.add(node, sequence);
            }
        }
    }

    fn add(&mut self, node: Node<'_, '_>, sequence: u32) {
        if self.events.len() >= 32 {
            return;
        }
        if let Some(url) = node.text().map(str::trim).filter(|s| valid_url(s)) {
            if let Some(cue) = Cue::parse(node) {
                self.events
                    .push((cue, content_url(url, self.content_time), sequence));
            }
        }
    }

    // Only confirmed playback consumes the impression. A later creative
    // can still report it if the first never opened.
    pub(super) fn started(&mut self, seen: &mut std::collections::HashSet<uuid::Uuid>) {
        if self.group.take().is_some_and(|id| !seen.insert(id)) {
            self.events.retain(|(cue, ..)| *cue != Cue::Impression);
        }
    }

    fn take(&mut self, matches: impl Fn(Cue) -> bool) -> Vec<String> {
        let mut urls = vec![];
        self.events.retain_mut(|(cue, url, _)| {
            if !matches(*cue) {
                return true;
            }
            urls.push(std::mem::take(url));
            false
        });
        urls
    }

    pub(super) fn playback_failed(self) -> Vec<String> {
        let mut urls = vec![];
        self.errors.report(Failure::Playback, &mut urls);
        playhead(&mut urls, self.position);
        urls
    }

    pub(super) fn skip(&mut self) -> Vec<String> {
        let mut urls = self.take(|cue| cue == Cue::Skip);
        playhead(&mut urls, self.position);
        urls
    }

    // Player reports can repeat or pass through buffering. Only a change
    // between confirmed playing and paused states counts as an interaction.
    pub(super) fn report(
        &mut self,
        state: PlayerState,
        elapsed: f64,
        finished: bool,
    ) -> Vec<String> {
        use PlayerState::{Paused, Playing};
        let interaction = if finished {
            if self.last_state.take().is_none() {
                return vec![];
            }
            None
        } else {
            let change = match (self.last_state, state) {
                (Some(Playing), Paused) => Some(Cue::Pause),
                (Some(Paused), Playing) => Some(Cue::Resume),
                (_, Playing) => None,
                _ => return vec![],
            };
            self.last_state = Some(state);
            change
        };
        let duration = self.duration;
        let position = if finished {
            duration
        } else {
            elapsed.min(duration)
        };
        let mut urls = self.take(|cue| match cue {
            Cue::Impression => true,
            Cue::Seconds(t) => position >= t,
            Cue::Fraction(f) => position >= f * duration,
            _ => false,
        });
        if let Some(event) = interaction {
            urls.extend(
                self.events
                    .iter()
                    .filter(|(cue, ..)| *cue == event)
                    .map(|(_, url, _)| url.clone()),
            );
        }
        if finished {
            urls.extend(self.take(|cue| cue == Cue::Complete));
        }
        self.position = position;
        playhead(&mut urls, position);
        urls
    }
}

pub(super) async fn send(urls: Vec<String>) {
    use futures_util::{stream, StreamExt};
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .redirect(reqwest::redirect::Policy::limited(3))
        .build()
    else {
        return;
    };
    stream::iter(urls)
        .for_each_concurrent(4, |url| {
            let client = &client;
            async move {
                let url = request_macros(url);
                if valid_url(&url) {
                    let _ = client.get(url).send().await;
                }
            }
        })
        .await;
}

fn supported_codecs(file: Node<'_, '_>, caps: &PlayerCapabilities) -> bool {
    let Some(list) = file.attribute("codec").or_else(|| file.attribute("codecs")) else {
        return true;
    };
    list.split(',').all(|codec| {
        let lower = codec.trim().to_ascii_lowercase();
        let name = match lower.split('.').next().unwrap_or_default() {
            "avc1" | "avc3" | "h264" => "h264",
            "hvc1" | "hev1" | "h265" => "hevc",
            "vp09" => "vp9",
            "av01" => "av1",
            "mp4a" if lower.starts_with("mp4a.a5") => "ac3",
            "mp4a" if lower.starts_with("mp4a.a6") => "eac3",
            "mp4a" => "aac",
            "ac-3" => "ac3",
            "ec-3" => "eac3",
            "" => return true,
            other => other,
        };
        caps.audio_codecs.iter().any(|c| c == name)
            || (file
                .attribute("type")
                .is_some_and(|t| !t.starts_with("audio/"))
                && caps.supports_video_codec(name))
    })
}

fn creatives<'a, 'b: 'a>(ad: Node<'a, 'b>) -> impl Iterator<Item = (u32, Node<'a, 'b>)> {
    child(ad, "Creatives")
        .into_iter()
        .flat_map(|c| c.children())
        .filter(|n| n.tag_name().name() == "Creative")
        .filter_map(|n| Some((number(n, "sequence"), child(n, "Linear")?)))
        .take(MAX_ADS)
}

fn linear_ads(
    ad: Node<'_, '_>,
    caps: &PlayerCapabilities,
    wrappers: &Tracking,
    limit: usize,
) -> Result<Vec<Ad>, Failure> {
    let mut parts: Vec<_> = creatives(ad).collect();
    parts.sort_by_key(|(sequence, _)| *sequence);
    let sequenced = parts.last().is_some_and(|(sequence, _)| *sequence > 0);
    let mut clips = vec![];
    let mut failure = Failure::Schema;
    let mut selected = None;
    for (sequence, linear) in parts {
        if clips.len() == limit {
            break;
        }
        if (sequence == 0 && sequenced) || selected == Some(sequence) {
            continue;
        }
        match linear_ad(ad, linear, caps, wrappers) {
            Ok(clip) => {
                clips.push(clip);
                selected = Some(sequence);
            }
            Err(Failure::Unsupported) => failure = Failure::Unsupported,
            Err(_) => {}
        }
    }
    if clips.is_empty() {
        return Err(failure);
    }
    if clips.len() > 1 {
        let group = uuid::Uuid::new_v4();
        for clip in &mut clips {
            clip.tracking.group = Some(group);
        }
    }
    Ok(clips)
}

fn linear_ad(
    ad: Node<'_, '_>,
    linear: Node<'_, '_>,
    caps: &PlayerCapabilities,
    wrappers: &Tracking,
) -> Result<Ad, Failure> {
    let duration = offset(text(linear, "Duration").ok_or(Failure::Schema)?, None)
        .filter(|v| *v > 0.)
        .ok_or(Failure::Schema)?;
    let max = &caps.max_resolution;
    let mut files: Vec<_> = child(linear, "MediaFiles")
        .ok_or(Failure::Schema)?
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
                && supported_codecs(*n, caps)
                && number(*n, "width") <= max.width
                && number(*n, "height") <= max.height
        })
        .collect();
    files.sort_by_cached_key(|n| {
        std::cmp::Reverse((
            number(*n, "height"),
            number(*n, "width"),
            number(*n, "bitrate"),
        ))
    });
    let (file, rest) = files.split_first().ok_or(Failure::Unsupported)?;
    let alternatives = rest
        .iter()
        .take(7)
        .filter_map(|n| Some(PlaybackStream::url(n.text()?.trim(), n.attribute("type")?)))
        .collect();
    let mut clip = json!({
        "contentId": file.text().ok_or(Failure::Schema)?.trim(),
        "contentType": file.attribute("type").ok_or(Failure::Schema)?,
        "duration": duration,
    });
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
    let creative = linear.parent().ok_or(Failure::Schema)?;
    let mut info = json!({});
    if let Some(id) = creative.attribute("id") {
        info["creativeId"] = id.into();
    }
    if let Some(id) = creative
        .attribute("adId")
        .or_else(|| creative.attribute("AdID"))
    {
        info["creativeAdId"] = id.into();
    }
    let ids: Vec<_> = creative
        .children()
        .filter(|n| n.tag_name().name() == "UniversalAdId")
        .filter_map(|n| {
            Some(json!({"idRegistry":n.attribute("idRegistry"),"value":n.text()?.trim()}))
        })
        .collect();
    if !ids.is_empty() {
        info["universalAdIds"] = ids.into();
    }
    let mut tracking = wrappers.clone();
    let sequence = number(creative, "sequence");
    tracking
        .events
        .retain(|(_, _, scope)| *scope == 0 || *scope == sequence);
    tracking.errors.collect(ad, tracking.content_time);
    tracking.duration = duration;
    tracking.collect(ad, Some(linear));
    Ok(Ad {
        reserves: Reserves::default(),
        alternatives,
        clip,
        creative: info,
        tracking,
    })
}

fn flag(node: Node<'_, '_>, name: &str, default: bool) -> bool {
    match node.attribute(name) {
        Some("true" | "1") => true,
        Some("false" | "0") => false,
        _ => default,
    }
}

#[derive(Clone, Copy)]
struct Rules {
    depth: u8,
    multiple: bool,
    follow: bool,
}

// A pod shares its unused standalones. A nested pod can exhaust its own
// choices before falling back to an outer pod. Never fetch unused wrappers.
struct Pool {
    entries: Mutex<std::vec::IntoIter<String>>,
    tracking: Tracking,
    rules: Rules,
}

#[derive(Clone, Default)]
pub(super) struct Reserves(Vec<Arc<Pool>>);

impl Reserves {
    pub fn available(&self) -> bool {
        self.0
            .iter()
            .any(|pool| pool.entries.lock().unwrap().len() > 0)
    }
}

// All sources in a break share one deadline and bounded work, including
// failed wrappers that yield no clips. Tracking belongs to one branch only.
pub(super) struct Resolver<'a> {
    caps: &'a PlayerCapabilities,
    failures: &'a mut Vec<String>,
    deadline: tokio::time::Instant,
    requests: usize,
    remaining: usize,
    reserve_bytes: usize,
}

impl<'a> Resolver<'a> {
    pub(super) fn new(caps: &'a PlayerCapabilities, failures: &'a mut Vec<String>) -> Self {
        Self {
            caps,
            failures,
            deadline: tokio::time::Instant::now() + Duration::from_secs(8),
            requests: MAX_ADS,
            remaining: MAX_ADS,
            reserve_bytes: MAX_XML,
        }
    }

    pub(super) async fn resolve(&mut self, request: Value, content_time: f64) -> Vec<Ad> {
        self.document(
            request,
            Tracking {
                content_time,
                ..Default::default()
            },
            Rules {
                depth: 0,
                multiple: true,
                follow: true,
            },
        )
        .await
    }

    pub(super) async fn substitute(&mut self, reserves: &Reserves, limit: usize) -> Vec<Ad> {
        self.remaining = self.remaining.min(limit);
        if self.remaining == 0 {
            return vec![];
        }
        for pool in &reserves.0 {
            while tokio::time::Instant::now() < self.deadline {
                // Release the queue lock before parsing XML or awaiting HTTP.
                let Some(xml) = pool.entries.lock().unwrap().next() else {
                    break;
                };
                let Some(doc) = parse(&xml) else { continue };
                let mut selected = self
                    .entry(doc.root_element(), &pool.tracking, pool.rules)
                    .await;
                if !selected.is_empty() {
                    for clip in &mut selected {
                        clip.reserves.0.extend(reserves.0.iter().cloned());
                    }
                    return selected;
                }
            }
        }
        vec![]
    }

    async fn document(&mut self, request: Value, mut tracking: Tracking, rules: Rules) -> Vec<Ad> {
        if self.remaining == 0 || self.requests == 0 || tokio::time::Instant::now() >= self.deadline
        {
            return vec![];
        }
        self.requests -= 1;
        let xml =
            match tokio::time::timeout_at(self.deadline, response(&request, tracking.content_time))
                .await
                .unwrap_or(Err(Failure::Timeout))
            {
                Ok(xml) => xml,
                Err(code) => {
                    tracking.errors.report(code, self.failures);
                    return vec![];
                }
            };
        let Some(doc) = parse(&xml) else {
            let code = if xml.trim().is_empty() {
                Failure::NoAd
            } else {
                Failure::Xml
            };
            tracking.errors.report(code, self.failures);
            return vec![];
        };
        let root = doc.root_element();
        if root.tag_name().name() != "VAST" {
            tracking.errors.report(Failure::Schema, self.failures);
            return vec![];
        }
        let mut pod = vec![];
        let mut singles = vec![];
        for ad in root
            .children()
            .filter(|n| n.tag_name().name() == "Ad")
            .take(MAX_ADS)
        {
            if !rules.follow && child(ad, "Wrapper").is_some() {
                continue;
            }
            if ad.attribute("sequence").is_none() {
                singles.push(ad);
            } else if rules.multiple && number(ad, "sequence") > 0 {
                pod.push(ad);
            }
        }
        if pod.is_empty() && singles.is_empty() {
            tracking.errors.collect(root, tracking.content_time);
            tracking.errors.report(Failure::NoAd, self.failures);
            return vec![];
        }
        let mut singles = singles.into_iter();
        if pod.is_empty() {
            for ad in singles {
                let clips = self.entry(ad, &tracking, rules).await;
                if !clips.is_empty() || !rules.multiple {
                    return clips;
                }
            }
            return vec![];
        }
        pod.sort_by_key(|ad| number(*ad, "sequence"));
        pod.dedup_by_key(|ad| number(*ad, "sequence"));
        let mut clips = vec![];
        for ad in pod {
            if self.remaining == 0 || tokio::time::Instant::now() >= self.deadline {
                break;
            }
            let mut selected = self.entry(ad, &tracking, rules).await;
            if selected.is_empty()
                && child(ad, "Wrapper").is_none_or(|w| flag(w, "fallbackOnNoAd", false))
            {
                for fallback in singles.by_ref() {
                    selected = self.entry(fallback, &tracking, rules).await;
                    if !selected.is_empty() {
                        break;
                    }
                }
            }
            clips.extend(selected);
        }
        if !clips.is_empty() && singles.len() > 0 {
            let mut entries = Vec::new();
            for node in singles {
                let raw = &xml[node.range()];
                if raw.len() > self.reserve_bytes {
                    break;
                }
                self.reserve_bytes -= raw.len();
                entries.push(raw.to_owned());
            }
            let pool = Arc::new(Pool {
                entries: Mutex::new(entries.into_iter()),
                tracking,
                rules,
            });
            for clip in &mut clips {
                clip.reserves.0.push(pool.clone());
            }
        }
        clips
    }

    async fn entry(&mut self, ad: Node<'_, '_>, parent: &Tracking, rules: Rules) -> Vec<Ad> {
        if let Some(inline) = child(ad, "InLine") {
            match linear_ads(inline, self.caps, parent, self.remaining) {
                Ok(clips) => {
                    self.remaining -= clips.len();
                    return clips;
                }
                Err(err) => {
                    let mut errors = parent.errors.clone();
                    errors.collect(inline, parent.content_time);
                    errors.report(err, self.failures);
                }
            }
        } else if let Some(w) = child(ad, "Wrapper") {
            let mut tracking = parent.clone();
            tracking.errors.collect(w, tracking.content_time);
            if rules.depth == 5 {
                tracking.errors.report(Failure::Limit, self.failures);
            } else if let Some(url) = text(w, "VASTAdTagURI") {
                tracking.collect(w, None);
                let next = Rules {
                    depth: rules.depth + 1,
                    multiple: flag(w, "allowMultipleAds", false),
                    follow: flag(w, "followAdditionalWrappers", true),
                };
                return Box::pin(self.document(json!({"adTagUrl":url}), tracking, next)).await;
            } else {
                tracking.errors.report(Failure::Wrapper, self.failures);
            }
        }
        vec![]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cast_messages::StreamType;

    async fn resolve_fixture(request: Value, caps: &PlayerCapabilities) -> (Vec<Ad>, Vec<String>) {
        let mut errors = vec![];
        let clips = Resolver::new(caps, &mut errors).resolve(request, 0.).await;
        (clips, errors)
    }

    const VAST: &str = r#"<VAST><Ad><InLine><AdTitle>Spot</AdTitle>
        <Creatives><Creative><Linear skipoffset="25%">
        <Duration>00:00:10.500</Duration>
        <VideoClicks><ClickThrough>https://example.org/click</ClickThrough></VideoClicks>
        <MediaFiles>
        <MediaFile type="video/mp4" height="2160" codec="av01.0.12M.08">https://example.org/uhd</MediaFile>
        <MediaFile type="video/mp4" height="1080" bitrate="8000" codec="avc1.640028,mp4a.40.2">https://example.org/hd</MediaFile>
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
        let (clips, errors) = resolve_fixture(request.clone(), &caps).await;
        assert!(errors.is_empty());
        assert_eq!(clips.len(), 1);
        assert_eq!(
            clips[0].alternatives,
            vec![PlaybackStream::url("https://example.org/low", "video/mp4")]
        );
        assert_eq!(clips[0].clip["contentId"], "https://example.org/hd");
        assert_eq!(
            clips[0].clip["clickThroughUrl"],
            "https://example.org/click"
        );
        assert_eq!(clips[0].clip["whenSkippable"], 2.625);
        caps.max_resolution = vibecast_sdk::Resolution::new(3840, 2160);
        assert_eq!(
            resolve_fixture(request.clone(), &caps).await.0[0].clip["contentId"],
            "https://example.org/hd"
        );
        caps.video_codecs.push("av1".into());
        assert_eq!(
            resolve_fixture(request.clone(), &caps).await.0[0].clip["contentId"],
            "https://example.org/uhd"
        );
    }

    #[tokio::test]
    async fn wrapper_policy_controls_nested_pods_and_tracking_scope() {
        use wiremock::{matchers::path, Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        let base = server.uri();
        let body = format!(
            r#"<VAST>
            <Ad sequence="2"><InLine><AdTitle>B</AdTitle><Creatives><Creative><Linear>
              <Duration>00:00:02</Duration><MediaFiles><MediaFile type="audio/wav">{base}/b</MediaFile></MediaFiles>
            </Linear></Creative></Creatives></InLine></Ad>
            <Ad sequence="1"><Wrapper><VASTAdTagURI>{base}/nested</VASTAdTagURI></Wrapper></Ad>
            <Ad><InLine><AdTitle>C</AdTitle><Creatives><Creative><Linear>
              <Duration>00:00:02</Duration><MediaFiles><MediaFile type="audio/wav">{base}/c</MediaFile></MediaFiles>
            </Linear></Creative></Creatives></InLine></Ad>
        </VAST>"#
        );
        Mock::given(path("/pod"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .expect(3)
            .mount(&server)
            .await;
        Mock::given(path("/nested"))
            .respond_with(ResponseTemplate::new(200).set_body_string(VAST))
            .expect(1)
            .mount(&server)
            .await;
        for (attr, expected) in [
            ("", vec!["C"]),
            (r#"allowMultipleAds="true""#, vec!["Spot", "B"]),
            (
                r#"allowMultipleAds="1" followAdditionalWrappers="0""#,
                vec!["B"],
            ),
        ] {
            let xml = format!(
                r#"<VAST><Ad><Wrapper {attr}>
              <Impression>{base}/seen</Impression><VASTAdTagURI>{base}/pod</VASTAdTagURI>
            </Wrapper></Ad></VAST>"#
            );
            let (mut clips, errors) =
                resolve_fixture(json!({"adsResponse": xml}), &PlayerCapabilities::default()).await;
            assert!(errors.is_empty());
            assert_eq!(
                clips
                    .iter()
                    .map(|ad| ad.clip["title"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                expected
            );
            for ad in &mut clips {
                assert_eq!(
                    ad.tracking.report(PlayerState::Playing, 0., false),
                    [format!("{base}/seen")]
                );
                assert!(ad
                    .tracking
                    .report(PlayerState::Playing, 0., false)
                    .is_empty());
            }
        }
        server.verify().await;
    }

    #[tokio::test]
    async fn fallback_is_consumed_once_and_only_when_permitted() {
        let single = VAST
            .strip_prefix("<VAST>")
            .unwrap()
            .strip_suffix("</VAST>")
            .unwrap();
        let xml = format!(
            r#"<VAST>
            <Ad sequence="1"><Wrapper fallbackOnNoAd="false"><Error>https://example.org/a</Error></Wrapper></Ad>
            <Ad sequence="2"><Wrapper fallbackOnNoAd="true"><Error>https://example.org/b</Error></Wrapper></Ad>
            <Ad sequence="3"><InLine><Error>https://example.org/c</Error></InLine></Ad>
            {single}
        </VAST>"#
        );
        let (clips, errors) =
            resolve_fixture(json!({"adsResponse":xml}), &PlayerCapabilities::default()).await;
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].clip["title"], "Spot");
        assert_eq!(
            errors,
            [
                "https://example.org/a",
                "https://example.org/b",
                "https://example.org/c"
            ]
        );
    }

    #[tokio::test]
    async fn playback_reserves_are_shared_by_the_pod_and_consumed_once() {
        let single = VAST
            .strip_prefix("<VAST>")
            .unwrap()
            .strip_suffix("</VAST>")
            .unwrap();
        let xml = format!(
            "<VAST>{}{}{}{}{}</VAST>",
            single.replace("<Ad>", r#"<Ad sequence="1">"#),
            single.replace("<Ad>", r#"<Ad sequence="2">"#),
            "<Ad><InLine><Error>https://example.org/[ERRORCODE]</Error></InLine></Ad>",
            single.replace("Spot", "First reserve"),
            single.replace("Spot", "Second reserve")
        );
        let caps = PlayerCapabilities::default();
        let mut errors = vec![];
        let mut resolver = Resolver::new(&caps, &mut errors);
        let clips = resolver.resolve(json!({"adsResponse": xml}), 0.).await;
        assert_eq!(clips.len(), 2);
        assert!(clips[0].reserves.available());
        let mut failures = vec![];
        let mut retry = Resolver::new(&caps, &mut failures);
        assert!(retry.substitute(&clips[0].reserves, 0).await.is_empty());
        let first = Resolver::new(&caps, &mut failures)
            .substitute(&clips[0].reserves, 2)
            .await;
        assert_eq!(first[0].clip["title"], "First reserve");
        assert_eq!(failures, ["https://example.org/101"]);
        let second = Resolver::new(&caps, &mut failures)
            .substitute(&clips[1].reserves, 1)
            .await;
        assert_eq!(second[0].clip["title"], "Second reserve");
        assert!(!first[0].reserves.available());
        assert!(!clips[0].reserves.available());
        assert!(errors.is_empty());
    }

    #[test]
    fn late_duration_preserves_resolved_breaks_and_explicit_positions() {
        let src = "<AdSource><AdTagURI>https://example.org/ad</AdTagURI></AdSource>";
        let xml = format!(
            r#"<VMAP>
            <AdBreak timeOffset="start" repeatAfter="00:00:10" breakId="intro">{src}</AdBreak>
            <AdBreak timeOffset="25%" repeatAfter="00:00:05" breakId="middle">{src}</AdBreak>
            <AdBreak timeOffset="100%" breakId="outro">{src}</AdBreak>
        </VMAP>"#
        );
        let mut ads = AdSchedule::default();
        let mut plan = vmap(&xml, None, &mut ads);
        assert_eq!(ads.breaks.len(), 1);
        let original = ads.breaks[0]["breakClipIds"].clone();
        ads.breaks[0]["isWatched"] = true.into();
        ads.breaks[0]["breakClipIds"] = json!(["generated"]);
        let played = ads.breaks[0].clone();
        for duration in [0., f64::INFINITY, f64::NAN] {
            assert!(!plan.expand(&mut ads, Some(duration)));
        }
        assert!(plan.expand(&mut ads, Some(40.)));
        assert!(!plan.expand(&mut ads, Some(40.)));
        assert_eq!(ads.breaks[0], played);
        let positions: Vec<_> = ads
            .breaks
            .iter()
            .map(|b| b["position"].as_f64().unwrap())
            .collect();
        assert_eq!(positions, [0., 10., 15., 20., 25., 30., 35., -1.]);
        assert_eq!(ads.breaks[1]["id"], "middle");
        assert_eq!(ads.breaks[3]["breakClipIds"], original);
        assert_eq!(ads.breaks[3]["isWatched"], false);
        assert_eq!(ads.break_clips.len(), 3);
    }

    #[test]
    fn simultaneous_repeats_do_not_consume_the_schedule_budget() {
        let xml = r#"<VMAP>
            <AdBreak timeOffset="start" repeatAfter="00:00:02" breakId="VMAP_REPEAT:0">
              <AdSource><AdTagURI>https://example.org/a</AdTagURI></AdSource></AdBreak>
            <AdBreak timeOffset="00:00:01" repeatAfter="00:00:01">
              <AdSource><AdTagURI>https://example.org/b</AdTagURI></AdSource></AdBreak>
        </VMAP>"#;
        let mut ads = AdSchedule::default();
        vmap(xml, Some(100.), &mut ads);
        assert_eq!(ads.breaks.len(), MAX_ADS);
        for (i, br) in ads.breaks.iter().enumerate() {
            assert_eq!(br["position"], i as f64);
            assert!(ads.breaks[..i].iter().all(|other| other["id"] != br["id"]));
        }
    }

    #[test]
    fn repeated_breaks_respect_the_schedule_limit_and_reject_invalid_intervals() {
        for (interval, count) in [
            ("00:00:00.001", MAX_ADS),
            ("00:00:00", 1),
            ("10%", 1),
            ("00:99:00", 1),
        ] {
            let xml = format!(
                r#"<VMAP><AdBreak timeOffset="start" repeatAfter="{interval}">
                <AdSource><AdTagURI>https://example.org/ad</AdTagURI></AdSource></AdBreak></VMAP>"#
            );
            let mut ads = AdSchedule::default();
            let plan = vmap(&xml, Some(86400.), &mut ads);
            assert!(!plan.pending());
            assert_eq!(ads.breaks.len(), count);
            assert_eq!(ads.break_clips.len(), 1);
        }
    }

    #[test]
    fn creative_sequence_scopes_wrapper_events_and_shares_impressions() {
        let wrapper = parse(
            r#"<Wrapper><Impression>https://example.org/ad</Impression><Creatives>
          <Creative sequence="2"><Linear><TrackingEvents>
            <Tracking event="start">https://example.org/second</Tracking>
          </TrackingEvents></Linear></Creative>
        </Creatives></Wrapper>"#,
        )
        .unwrap();
        let mut tracking = Tracking::default();
        tracking.collect(wrapper.root_element(), None);
        let part = |n| {
            format!(
                r#"<Creative sequence="{n}"><Linear><Duration>00:00:01</Duration>
            <MediaFiles><MediaFile type="audio/mp4">https://example.org/{n}</MediaFile></MediaFiles>
            </Linear></Creative>"#
            )
        };
        let xml = format!(
            "<InLine><Creatives>{}{}{}{}</Creatives></InLine>",
            part(10),
            part(2),
            part(1),
            part(1)
        );
        let doc = parse(&xml).unwrap();
        let clips = linear_ads(
            doc.root_element(),
            &PlayerCapabilities::default(),
            &tracking,
            2,
        )
        .unwrap();
        assert_eq!(clips.len(), 2);
        assert_eq!(clips[0].clip["contentId"], "https://example.org/1");
        assert_eq!(clips[1].clip["contentId"], "https://example.org/2");
        let mut seen = std::collections::HashSet::new();
        let mut play = |index: usize| {
            let mut t = clips[index].tracking.clone();
            t.started(&mut seen);
            t.report(PlayerState::Playing, 0., false)
        };
        // The first clip fails to open, then the second starts.
        assert_eq!(
            play(1),
            ["https://example.org/ad", "https://example.org/second"]
        );
        assert!(play(0).is_empty());
    }

    #[test]
    fn unsequenced_creatives_choose_one_supported_alternative() {
        let xml = VAST.replace("<Creative>", r#"<Creative><Linear><Duration>00:00:01</Duration>
            <MediaFiles><MediaFile type="image/png">https://example.org/image</MediaFile></MediaFiles>
            </Linear></Creative><Creative id="chosen">"#).replace("</Creatives>", r#"
            <Creative><Linear><Duration>00:00:01</Duration>
            <MediaFiles><MediaFile type="audio/mp4">https://example.org/audio</MediaFile></MediaFiles>
            </Linear></Creative></Creatives>"#);
        let doc = parse(&xml).unwrap();
        let inline = doc
            .descendants()
            .find(|n| n.has_tag_name("InLine"))
            .unwrap();
        let clips = linear_ads(
            inline,
            &PlayerCapabilities::default(),
            &Tracking::default(),
            MAX_ADS,
        )
        .unwrap();
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].creative["creativeId"], "chosen");
    }

    #[test]
    fn tracking_uses_current_ad_time_on_pause_skip_and_error() {
        let doc = parse(
            r#"<Linear><TrackingEvents>
            <Tracking event="pause">https://example.org/pause/[ADPLAYHEAD]</Tracking>
            <Tracking event="skip">https://example.org/skip/[ADPLAYHEAD]</Tracking>
            </TrackingEvents><Error>https://example.org/[ERRORCODE]/[ADPLAYHEAD]</Error></Linear>"#,
        )
        .unwrap();
        let mut t = Tracking {
            duration: 4000.,
            ..Default::default()
        };
        t.collect_linear(doc.root_element(), 0);
        t.errors.collect(doc.root_element(), 0.);
        t.report(PlayerState::Playing, 1., false);
        assert_eq!(
            t.report(PlayerState::Paused, 3723.004, false),
            ["https://example.org/pause/01%3A02%3A03.004"]
        );
        assert_eq!(t.skip(), ["https://example.org/skip/01%3A02%3A03.004"]);
        assert_eq!(
            t.playback_failed(),
            ["https://example.org/405/01%3A02%3A03.004"]
        );
    }

    #[tokio::test]
    async fn wrapper_and_tracking_requests_expand_time_and_cache_macros() {
        use wiremock::{matchers::path_regex, Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(path_regex(
            r"^/[0-9]{8}/[0-9-]+T[0-9]{2}%3A[0-9]{2}%3A[0-9.]+Z$",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_string(VAST))
        .expect(2)
        .mount(&server)
        .await;
        let url = format!("{}/[CACHEBUSTING]/[TIMESTAMP]", server.uri());
        let (ads, _) =
            resolve_fixture(json!({"adTagUrl":url}), &PlayerCapabilities::default()).await;
        assert_eq!(ads.len(), 1);
        send(vec![url]).await;
    }

    #[test]
    fn tracking_follows_playback_once_even_with_sparse_reports() {
        let mut t = Tracking {
            duration: 12.,
            events: vec![
                (Cue::Seconds(0.), "start".into(), 0),
                (Cue::Fraction(0.25), "firstQuartile".into(), 0),
                (Cue::Fraction(0.5), "midpoint".into(), 0),
                (Cue::Fraction(0.75), "thirdQuartile".into(), 0),
                (Cue::Complete, "complete".into(), 0),
            ],
            ..Default::default()
        };
        assert!(t.report(PlayerState::Idle, 0., true).is_empty());
        assert_eq!(t.report(PlayerState::Playing, 0., false), ["start"]);
        assert!(t.report(PlayerState::Playing, 2., false).is_empty());
        assert_eq!(
            t.report(PlayerState::Playing, 8., false),
            ["firstQuartile", "midpoint"]
        );
        assert!(t.report(PlayerState::Playing, 8., false).is_empty());
        assert_eq!(
            t.report(PlayerState::Idle, 9., true),
            ["thirdQuartile", "complete"]
        );
        assert!(t.report(PlayerState::Idle, 12., true).is_empty());
    }

    #[test]
    fn tracking_resolves_wrapper_offsets_and_repeated_pause_cycles() {
        let xml = r#"<Linear><TrackingEvents>
            <Tracking event="progress" offset="00:00:01.250">https://example.org/time</Tracking>
            <Tracking event="progress" offset="60%">https://example.org/percent</Tracking>
            <Tracking event="progress" offset="101%">https://example.org/invalid</Tracking>
            <Tracking event="progress">https://example.org/missing</Tracking>
            <Tracking event="pause">https://example.org/pause</Tracking>
            <Tracking event="resume">https://example.org/resume</Tracking>
        </TrackingEvents></Linear>"#;
        let doc = parse(xml).unwrap();
        let mut t = Tracking::default();
        t.collect(doc.root_element(), Some(doc.root_element()));
        t.duration = 10.;
        assert!(t.report(PlayerState::Paused, 1.25, false).is_empty());
        assert!(t.report(PlayerState::Playing, 1., false).is_empty());

        for i in 0..2 {
            let mut expected = vec!["https://example.org/pause"];
            if i == 0 {
                expected.insert(0, "https://example.org/time");
            }
            assert_eq!(t.report(PlayerState::Paused, 1.25, false), expected);
            assert!(t.report(PlayerState::Buffering, 1.25, false).is_empty());
            assert!(t.report(PlayerState::Paused, 1.25, false).is_empty());
            assert_eq!(
                t.report(PlayerState::Playing, 1.25, false),
                ["https://example.org/resume"]
            );
            assert!(t.report(PlayerState::Playing, 1.25, false).is_empty());
        }
        assert_eq!(
            t.report(PlayerState::Playing, 6., false),
            ["https://example.org/percent"]
        );
        assert!(t.report(PlayerState::Idle, 10., true).is_empty());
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
    async fn error_beacons_use_the_relevant_ad_scope_and_valid_urls() {
        let tag = r#"<Error>https://example.org/error/[ERRORCODE]</Error>
            <Error>file:///invalid</Error><Error>https://user@example.org/invalid</Error>"#;
        for (ad, code) in [
            (format!("<InLine>{tag}</InLine>"), 101),
            (format!("<Wrapper>{tag}</Wrapper>"), 300),
            (
                format!(
                    r#"<InLine>{tag}<Creatives><Creative><Linear>
                <Duration>00:00:02</Duration><MediaFiles>
                <MediaFile type="video/mp4" codec="unknown">https://example.org/media</MediaFile>
                </MediaFiles></Linear></Creative></Creatives></InLine>"#
                ),
                403,
            ),
        ] {
            let xml =
                format!("<VAST><Error>https://example.org/no-fill</Error><Ad>{ad}</Ad></VAST>");
            let (clips, errors) =
                resolve_fixture(json!({"adsResponse":xml}), &PlayerCapabilities::default()).await;
            assert!(clips.is_empty());
            assert_eq!(errors, [format!("https://example.org/error/{code}")]);
        }
        let xml = format!("<VAST>{}</VAST>", tag.repeat(40));
        let (_, errors) =
            resolve_fixture(json!({"adsResponse":xml}), &PlayerCapabilities::default()).await;
        assert_eq!(errors, vec!["https://example.org/error/303"; 32]);
    }

    #[tokio::test]
    async fn malformed_and_oversized_templates_yield_no_clips() {
        for xml in [
            "<VAST>".to_owned(),
            format!("<!DOCTYPE VAST>{VAST}"),
            format!("{}{VAST}", " ".repeat(MAX_XML)),
        ] {
            assert!(
                resolve_fixture(json!({"adsResponse":xml}), &PlayerCapabilities::default())
                    .await
                    .0
                    .is_empty()
            );
        }
    }
}
