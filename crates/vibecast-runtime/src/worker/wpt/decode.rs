//! Test-only player for DASH snapshots. Feed decoded timestamps
//! through the same player-state events as a connected player.
use super::*;
use std::collections::VecDeque;
use std::io::{Seek, Write};
use std::process::Command;
use vibecast_mse::Presentation;

pub(super) fn play(page: &Page, player: &eme::Player) -> Result<Option<usize>> {
    page.context
        .with(|ctx| ctx.drain_jobs().map_err(|_| Error::Script))?;
    let mut total = 0;
    let mut pending = VecDeque::new();
    // Allow replay and subsequent loads, bounding work for looping pages.
    let mut loads = 0;
    while loads < 32 && !page.host.expired() {
        if !page
            .context
            .with(|ctx| ctx.eval::<bool, _>("!!globalThis.wptReport && !wptReport.complete"))?
        {
            break;
        }
        playback_actions(page, &mut pending)?;
        let Some(load) = pending.pop_front() else {
            break;
        };
        if load["type"] == "stop" {
            page.dispatch(
                r#"{"type":"state","data":{"playerState":"IDLE","idleReason":"INTERRUPTED"}}"#
                    .into(),
                None,
            )?;
            settle(page, Some(player))?;
            continue;
        }
        loads += 1;
        // The same WPT page can issue clear and MediaKeys-bound loads.
        let attached = load["eme"].is_array().then_some(player);
        if let Some(count) = play_load(page, attached, &load, loads, &mut pending)? {
            total += count;
        }
    }
    Ok((total > 0).then_some(total))
}

fn play_load(
    page: &Page,
    player: Option<&eme::Player>,
    load: &Value,
    load_id: u32,
    pending: &mut VecDeque<Value>,
) -> Result<Option<usize>> {
    let host = &page.host;
    let Some(presentation) = load["presentation"].as_str() else {
        return Ok(None);
    };
    // Detach can release a queued presentation before a decoder is available.
    let Some(source) = host.presentations.borrow().get(presentation).cloned() else {
        return Ok(None);
    };
    let start = load["data"]["data"]["currentTime"]
        .as_f64()
        .unwrap_or_default();
    if player.is_some() {
        settle(page, player)?;
        playback_actions(page, pending)?;
    }
    let resolve = |id, current: Option<f64>| {
        let player = player?;
        let attachment = &load["eme"];
        if let Some(key) = player.key(attachment, id) {
            return Some(key);
        }
        // Hold the playhead at the last decoded frame during key acquisition.
        if let Some(time) = current {
            let input = serde_json::json!({"type":"state","presentation":presentation,"data":{
                "playerState":"BUFFERING","currentTime":time
            }});
            page.dispatch(input.to_string(), None).ok()?;
        }
        player.waiting(attachment, current.is_some())?;
        let (event, body) = host.handle.block_on(host.next_event());
        page.dispatch(event, body).ok()?;
        settle(page, Some(player)).ok()?;
        player.key(attachment, id)
    };
    let readback = frames::install(page)?;
    let decode = |position, current| {
        decode(
            &source,
            position,
            player.is_some(),
            readback.as_deref(),
            &|id| resolve(id, current),
        )
    };
    let Some((mut times, mut duration, mut sealed, mut next_period)) = decode(start, None) else {
        return Ok(None);
    };
    // A player report starts a new worker dispatch with its own request
    // budget. The driver runs in-process, outside the normal worker loop.
    host.requests.replace(Default::default());
    host.deadline.set(Instant::now() + TIME);
    times.sort_by(|a, b| a.pts.total_cmp(&b.pts));
    let mut index = times.partition_point(|t| t.pts < start);
    if index == times.len() {
        return Ok(None);
    }
    let mut count = times.len();
    let mut refreshes = 0;
    let mut next_update = start + 1.;
    // A replacement load transitions through BUFFERING, even when
    // the previous presentation was already playing.
    let loading = serde_json::json!({"type":"state","presentation":presentation,"data":{
        "playerState":"BUFFERING","currentTime":start
    }})
    .to_string();
    page.dispatch(loading, None)?;
    let mut seeks = 0;
    let mut video_frames = 0_u32;
    loop {
        let data = if let Some(frame) = times.get(index) {
            index += 1;
            // Count frames reached by the playhead, excluding audio, preroll
            // and frames re-decoded only to refresh a growing MPD.
            if frame.video {
                video_frames += 1;
            }
            serde_json::json!({"playerState":"PLAYING","currentTime":frame.pts,
                "duration":sealed.then_some(duration),
                "videoQuality":{"loadId":load_id,"totalVideoFrames":video_frames,"droppedVideoFrames":0}})
        } else if let Some(start) = next_period {
            let Some(snapshot) = decode(start, times.last().map(|t| t.pts)) else {
                break;
            };
            (times, duration, sealed, next_period) = snapshot;
            count += times.len();
            times.sort_by(|a, b| a.pts.total_cmp(&b.pts));
            index = 0;
            continue;
        } else if sealed {
            serde_json::json!({"playerState":"IDLE","idleReason":"FINISHED","currentTime":duration,"duration":duration})
        } else {
            // A dynamic MPD can publish more segments later.
            break;
        };
        let input =
            serde_json::json!({"type":"state","presentation":presentation,"data":data}).to_string();
        page.dispatch(input, None)?;
        settle(page, player)?;
        if page
            .context
            .with(|ctx| ctx.eval::<bool, _>("wptReport.complete"))?
            || data["playerState"] == "IDLE"
        {
            break;
        }
        // Reappend and endOfStream can seal an unchanged duration.
        // Poll at the generated MPD's one-second update interval and EOF.
        let position = data["currentTime"].as_f64().ok_or(Error::Invalid)?;
        let newly_sealed = if !sealed && (index == times.len() || position >= next_update) {
            next_update = position + 1.;
            source.read(source.entry()).is_some_and(|(mpd, _)| {
                std::str::from_utf8(&mpd)
                    .ok()
                    .and_then(|xml| roxmltree::Document::parse(xml).ok())
                    .is_some_and(|doc| doc.root_element().attribute("type") == Some("static"))
            })
        } else {
            false
        };
        if newly_sealed || source.duration_bounds().map(|b| b[1]) != Some(duration) {
            if refreshes >= 4 {
                break;
            }
            let Some(snapshot) = decode(position, None) else {
                break;
            };
            (times, duration, sealed, next_period) = snapshot;
            count += times.len();
            refreshes += 1;
            host.deadline.set(Instant::now() + TIME);
            times.sort_by(|a, b| a.pts.total_cmp(&b.pts));
            index = times.partition_point(|t| t.pts <= position);
        }
        let mut actions = playback_actions(page, pending)?;
        let paused = matches!(actions.as_slice(), [a] if a["type"] == "pause");
        if paused {
            let input = serde_json::json!({"type":"state","presentation":presentation,"data":{
                "playerState":"PAUSED","currentTime":data["currentTime"],"duration":sealed.then_some(duration)
            }}).to_string();
            page.dispatch(input, None)?;
            settle(page, player)?;
            actions = playback_actions(page, pending)?;
        }
        match actions.as_slice() {
            [] if !paused => continue,
            [action] if paused && action["type"] == "play" => continue,
            [action] if action["type"] == "seek" && seeks < 8 => {
                let position = action["data"].as_f64().ok_or(Error::Invalid)?;
                index = times.partition_point(|t| t.pts < position);
                let ranges = source.buffered().ok_or(Error::Invalid)?;
                if position == duration
                    && !sealed
                    && ranges.last().is_some_and(|r| r.end == duration)
                {
                    // A seek handler may have sealed the presentation.
                    if let Some((frames, end, true, None)) = decode(position, None) {
                        if end != duration {
                            break;
                        }
                        count += frames.len();
                        sealed = true;
                        host.deadline.set(Instant::now() + TIME);
                    }
                }
                let refill = !ranges
                    .iter()
                    .any(|r| r.start <= position && position < r.end)
                    && ranges.last().is_none_or(|r| position != r.end);
                if paused && !refill {
                    break;
                }
                if !refill
                    && ((index == times.len() && !(sealed && position == duration))
                        || ranges.last().is_none_or(|r| position < r.start))
                {
                    break;
                }
                seeks += 1;
                // The hub announces a refill before buffering. An ordinary
                // seek sends the position first and waits for a player report.
                let state = serde_json::json!({"type":"state","presentation":presentation,"data":{
                    "playerState":if refill {"BUFFERING"} else {"PLAYING"},"currentTime":position,"duration":sealed.then_some(duration)
                }}).to_string();
                let seek = serde_json::json!({"type":"seek","presentation":presentation,"position":position,"refill":refill.then_some(seeks)}).to_string();
                let (first, second) = if refill { (seek, state) } else { (state, seek) };
                page.dispatch(first, None)?;
                // play() from the seeking handler sets the refill's autoplay
                // flag. There is no decoder to resume until the next load.
                match playback_actions(page, pending)?.as_slice() {
                    [] => {}
                    [action] if refill && action["type"] == "play" => {}
                    _ => break,
                }
                page.dispatch(second, None)?;
                if refill {
                    // The coordinator stops this load. Let receiver callbacks
                    // append at the new position and issue a replacement load.
                    settle(page, player)?;
                    break;
                }
            }
            _ => break,
        }
    }
    Ok(Some(count))
}

struct FrameTime {
    pts: f64,
    video: bool,
}

fn decode(
    source: &Presentation,
    position: f64,
    one_period: bool,
    readback: Option<&RefCell<frames::Frames>>,
    resolve: &impl Fn(uuid::Uuid) -> Option<[u8; 16]>,
) -> Option<(Vec<FrameTime>, f64, bool, Option<f64>)> {
    let ranges = source.buffered()?;
    // Decode preroll across gaps only when the requested start points
    // into the final continuous range. Never advance playback across holes.
    let range = ranges.last()?;
    if position < range.start && (ranges.len() > 1 || range.start > 1.) {
        return None;
    }
    let [last_pts, duration] = source.duration_bounds()?;
    let mpd = source.read(source.entry())?.0;
    let doc = roxmltree::Document::parse(std::str::from_utf8(&mpd).ok()?).ok()?;
    let sealed = doc.root_element().attribute("type")? == "static";
    if sealed && range.end < duration {
        return None;
    }
    let mut times = Vec::new();
    let mut next_period = None;
    for (index, rep) in doc
        .descendants()
        .filter(|n| n.has_tag_name("Representation"))
        .enumerate()
    {
        if index >= 32 {
            return None;
        }
        let template = rep.children().find(|n| n.has_tag_name("SegmentTemplate"))?;
        let scale = template.attribute("timescale")?.parse::<f64>().ok()?;
        let period = rep.ancestors().find(|node| node.has_tag_name("Period"))?;
        let seconds = |value: &str| {
            value
                .strip_prefix("PT")?
                .strip_suffix('S')?
                .parse::<f64>()
                .ok()
        };
        let start = seconds(period.attribute("start")?)?;
        let stop = period
            .attribute("duration")
            .and_then(seconds)
            .map_or(duration, |d| start + d);
        // An EME player must not request keys for future periods before
        // presenting frames that are already available.
        if one_period {
            if next_period == Some(start) {
                break;
            }
            next_period = period
                .next_sibling_element()
                .and_then(|next| seconds(next.attribute("start")?));
            if next_period.is_some_and(|next| next <= position) {
                next_period = None;
                continue;
            }
        }
        let offset = template
            .attribute("presentationTimeOffset")?
            .parse::<f64>()
            .ok()?;
        let shift = offset - (start * scale).round();
        let mut file = tempfile::tempfile().ok()?;
        file.write_all(&source.read(template.attribute("initialization")?)?.0)
            .ok()?;
        let mut end = 0.;
        for s in template.descendants().filter(|n| n.has_tag_name("S")) {
            let t = s.attribute("t")?;
            end = t.parse::<f64>().ok()? + s.attribute("d")?.parse::<f64>().ok()?;
            let name = template.attribute("media")?.replace("$Time$", t);
            file.write_all(&source.read(&name)?.0).ok()?;
        }
        file.rewind().ok()?;
        let webm = rep.attribute("codecs") == Some("vorbis");
        let mut probe = Command::new("ffprobe");
        // Keep the public test key off argv. Only the media uses stdin.
        let mut option;
        let kid = rep
            .parent_element()?
            .children()
            .find_map(|n| n.attribute(("urn:mpeg:cenc:2013", "default_KID")));
        if let Some(kid) = kid {
            let key = resolve(uuid::Uuid::parse_str(kid).ok()?)?;
            option = tempfile::NamedTempFile::new().ok()?;
            write!(option, "{}", uuid::Uuid::from_bytes(key).simple()).ok()?;
            probe.arg("-/decryption_key").arg(option.path());
        }
        // Auxiliary records can precede their offset table. Let the MOV
        // demuxer seek back within the anonymous file, without URL access.
        let seekable = kid.is_some();
        let track = if readback.is_some() {
            if webm || kid.is_some() || start != 0. || shift != 0. {
                return None;
            }
            Some(file.try_clone().ok()?)
        } else {
            None
        };
        let output = probe
            .args([
                "-v",
                "error",
                "-protocol_whitelist",
                if seekable { "fd" } else { "pipe" },
                "-f",
                if webm { "matroska" } else { "mov" },
                "-threads",
                "1",
                "-count_packets",
                "-show_frames",
                "-show_entries",
                "frame=pts,width,height,duration:stream=nb_read_packets",
                "-of",
                "json",
                if seekable { "fd:" } else { "pipe:0" },
            ])
            .stdin(file)
            .output()
            .ok()?;
        if !output.status.success() || !output.stderr.is_empty() {
            return None;
        }
        let result: Value = serde_json::from_slice(&output.stdout).ok()?;
        let frames = result["frames"].as_array()?;
        // AVC frame durations can be estimates. Verify every access unit
        // decoded. AAC edit lists can discard priming packets, so verify
        // the final sample boundary instead.
        let last = frames.last()?;
        let packets = result["streams"][0]["nb_read_packets"]
            .as_str()?
            .parse::<usize>()
            .ok()?;
        if rep.attribute("id")? == "audio" {
            // FFprobe truncates Vorbis block durations to whole WebM ticks.
            let tolerance = if webm { 1.0 } else { 0.0 };
            if last["pts"].as_f64()? + last["duration"].as_f64()? + tolerance < end {
                return None;
            }
        } else if frames.len() != packets {
            return None;
        }
        if let (Some(reader), Some(file)) = (readback, track) {
            reader
                .borrow_mut()
                .track(rep.attribute("id")?, file, frames, scale)?;
        }
        let video = rep.attribute("id")? == "video";
        for frame in frames {
            for dim in ["width", "height"] {
                if let Some(expected) = rep.attribute(dim) {
                    if frame[dim].as_u64()? != expected.parse::<u64>().ok()? {
                        return None;
                    }
                }
            }
            // Decode preroll, then publish only frames belonging to this period.
            let time = (frame["pts"].as_f64()? - shift) / scale;
            if time >= start && time < stop && time < duration {
                times.push(FrameTime { pts: time, video })
            }
        }
    }
    let last = times.iter().map(|t| t.pts).max_by(f64::total_cmp)?;
    (next_period.is_some() || last == last_pts).then_some((times, duration, sealed, next_period))
}

fn settle(page: &Page, player: Option<&eme::Player>) -> Result<()> {
    let host = &page.host;
    while !host.expired()
        && !page
            .context
            .with(|ctx| ctx.eval::<bool, _>("wptReport.complete"))?
        && (host.xhr.active()
            || player.is_some_and(eme::Player::ready)
            || page
                .context
                .with(|ctx| ctx.eval::<Option<u64>, _>("__delay()"))?
                .is_some_and(|ms| ms <= 100))
    {
        page.tick()?;
        if page.context.with(|ctx| {
            ctx.eval::<bool, _>("JSON.parse(__take()).actions.some(a=>a.type==='stop')")
        })? {
            break;
        }
    }
    Ok(())
}

// Metadata notifications can accompany the next load or seek.
fn playback_actions(page: &Page, pending: &mut VecDeque<Value>) -> Result<Vec<Value>> {
    let actions: String = page.context.with(|ctx| {
        ctx.eval(
            "JSON.stringify(JSON.parse(__take(true)).actions.filter(a => a.type !== 'information'))",
        )
    })?;
    let mut actions: Vec<Value> = serde_json::from_str(&actions).map_err(|_| Error::Invalid)?;
    // Keep loads issued by other elements during callbacks and timer ticks.
    // The WPT document continues running while a decoder services each load.
    actions.retain_mut(|a| {
        if a["type"] == "stop" {
            pending.push_back(a.clone());
        }
        if a["type"] != "load" {
            return true;
        }
        if a["data"]["data"]["autoplay"] == true {
            pending.push_back(a.take());
        }
        false
    });
    Ok(actions)
}
