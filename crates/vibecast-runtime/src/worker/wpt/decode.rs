//! Test-only player for DASH snapshots. Feed decoded timestamps
//! through the same player-state events as a connected player.
use super::*;
use std::io::{Seek, Write};
use std::process::Command;
use vibecast_mse::Presentation;

pub(super) fn play(ctx: &Ctx<'_>, host: &Host) -> Result<Option<usize>> {
    ctx.drain_jobs().map_err(|_| Error::Script)?;
    let mut total = 0;
    // Allow replay and subsequent loads, bounding work for looping pages.
    for _ in 0..32 {
        if !ctx.eval::<bool, _>("!!globalThis.wptReport && !wptReport.complete")? {
            break;
        }
        let Some(count) = play_load(ctx, host)? else {
            break;
        };
        total += count;
    }
    Ok((total > 0).then_some(total))
}

fn play_load(ctx: &Ctx<'_>, host: &Host) -> Result<Option<usize>> {
    let actions = playback_actions(ctx)?;
    let load = match actions.as_slice() {
        [load] => load,
        [resume, load] if resume["type"] == "play" && load["refill"].is_number() => load,
        _ => return Ok(None),
    };
    if load["type"] != "load" || load["data"]["data"]["autoplay"] != true {
        return Ok(None);
    }
    let Some(id) = load["presentation"].as_str() else {
        return Ok(None);
    };
    let source = host
        .presentations
        .borrow()
        .get(id)
        .cloned()
        .ok_or(Error::Invalid)?;
    let start = load["data"]["data"]["currentTime"]
        .as_f64()
        .unwrap_or_default();
    let Some((mut times, mut duration, mut sealed)) = decode(&source, start) else {
        return Ok(None);
    };
    // A player report starts a new worker dispatch with its own request
    // budget. The driver runs in-process, outside the normal worker loop.
    host.requests.replace(Default::default());
    host.deadline.set(Instant::now() + TIME);
    times.sort_by(f64::total_cmp);
    let mut index = times.partition_point(|&t| t < start);
    if index == times.len() {
        return Ok(None);
    }
    let mut count = times.len();
    let mut refreshes = 0;
    let dispatch: Function = ctx.globals().get("__dispatch")?;
    // A replacement load transitions through BUFFERING, even when
    // the previous presentation was already playing.
    let loading = serde_json::json!({"type":"state","data":{
        "playerState":"BUFFERING","currentTime":start
    }})
    .to_string();
    finish(ctx, host, dispatch.call((loading,))?)?;
    ctx.drain_jobs().map_err(|_| Error::Script)?;
    let mut seeks = 0;
    loop {
        let data = if let Some(&time) = times.get(index) {
            index += 1;
            serde_json::json!({"playerState":"PLAYING","currentTime":time,"duration":sealed.then_some(duration)})
        } else if sealed {
            serde_json::json!({"playerState":"IDLE","idleReason":"FINISHED","currentTime":duration,"duration":duration})
        } else {
            // A dynamic MPD can publish more segments later.
            break;
        };
        let input = serde_json::json!({"type":"state","data":data}).to_string();
        finish(ctx, host, dispatch.call((input,))?)?;
        ctx.drain_jobs().map_err(|_| Error::Script)?;
        settle(ctx, host)?;
        if ctx.eval::<bool, _>("wptReport.complete")? || data["playerState"] == "IDLE" {
            break;
        }
        if source.duration_bounds().map(|b| b[1]) != Some(duration) {
            let Some(position) = data["currentTime"].as_f64() else {
                break;
            };
            if refreshes >= 4 {
                break;
            }
            let Some(snapshot) = decode(&source, position) else {
                break;
            };
            (times, duration, sealed) = snapshot;
            count += times.len();
            refreshes += 1;
            host.deadline.set(Instant::now() + TIME);
            times.sort_by(f64::total_cmp);
            index = times.partition_point(|&t| t <= position);
        }
        let mut actions = playback_actions(ctx)?;
        let paused = matches!(actions.as_slice(), [a] if a["type"] == "pause");
        if paused {
            let input = serde_json::json!({"type":"state","data":{
                "playerState":"PAUSED","currentTime":data["currentTime"],"duration":sealed.then_some(duration)
            }}).to_string();
            finish(ctx, host, dispatch.call((input,))?)?;
            ctx.drain_jobs().map_err(|_| Error::Script)?;
            settle(ctx, host)?;
            actions = playback_actions(ctx)?;
        }
        match actions.as_slice() {
            [] if !paused => continue,
            [action] if paused && action["type"] == "play" => continue,
            [action] if action["type"] == "seek" && seeks < 8 => {
                let position = action["data"].as_f64().ok_or(Error::Invalid)?;
                index = times.partition_point(|&t| t < position);
                let ranges = source.buffered().ok_or(Error::Invalid)?;
                if position == duration
                    && !sealed
                    && ranges.last().is_some_and(|r| r.end == duration)
                {
                    // A seek handler may have sealed the presentation.
                    if let Some((frames, end, true)) = decode(&source, position) {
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
                // Match hub ordering: the coordinator reports the new
                // position before it notifies the app about the seek.
                let input = serde_json::json!({"type":"state","data":{
                    "playerState":if refill {"BUFFERING"} else {"PLAYING"},"currentTime":position,"duration":sealed.then_some(duration)
                }}).to_string();
                finish(ctx, host, dispatch.call((input,))?)?;
                ctx.drain_jobs().map_err(|_| Error::Script)?;
                if ctx.eval::<bool, _>("JSON.parse(__take()).actions.length > 0")? {
                    break;
                }
                let input = serde_json::json!({"type":"seek","position":position,"refill":refill.then_some(seeks)}).to_string();
                finish(ctx, host, dispatch.call((input,))?)?;
                ctx.drain_jobs().map_err(|_| Error::Script)?;
                if refill {
                    // The coordinator stops this load. Let receiver callbacks
                    // append at the new position and issue a replacement load.
                    settle(ctx, host)?;
                    break;
                }
            }
            _ => break,
        }
    }
    Ok(Some(count))
}

fn decode(source: &Presentation, position: f64) -> Option<(Vec<f64>, f64, bool)> {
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
        let output = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-protocol_whitelist",
                "pipe",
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
                "pipe:0",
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
                times.push(time)
            }
        }
    }
    (times.iter().copied().max_by(f64::total_cmp)? == last_pts).then_some((times, duration, sealed))
}

fn settle(ctx: &Ctx<'_>, host: &Host) -> Result<()> {
    while !host.expired()
        && !ctx.eval::<bool, _>("wptReport.complete")?
        && (host.xhr.active()
            || ctx
                .eval::<Option<u64>, _>("__delay()")?
                .is_some_and(|ms| ms <= 100))
    {
        tick(ctx, host)?;
    }
    Ok(())
}

// Metadata notifications can accompany the next load or seek.
fn playback_actions(ctx: &Ctx<'_>) -> Result<Vec<Value>> {
    let actions: String = ctx.eval(
        "JSON.stringify(JSON.parse(__take()).actions.filter(a => a.type !== 'information'))",
    )?;
    serde_json::from_str(&actions).map_err(|_| Error::Invalid)
}
