//! Test-only player for a single, sealed presentation. Feed decoded timestamps
//! through the same player-state events as a connected player.
use super::*;
use std::io::{Seek, Write};
use std::process::Command;
use vibecast_mse::Presentation;

pub(super) fn play(ctx: &Ctx<'_>, host: &Host) -> Result<Option<usize>> {
    ctx.drain_jobs().map_err(|_| Error::Script)?;
    let mut total = 0;
    // Allow replay and subsequent loads, bounding work for looping pages.
    for _ in 0..4 {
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
    let actions: String = ctx.eval("__take()")?;
    let response: Value = serde_json::from_str(&actions).map_err(|_| Error::Invalid)?;
    let Some([load]) = response["actions"].as_array().map(Vec::as_slice) else {
        return Ok(None);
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
    let Some((mut times, duration)) = decode(&source, start) else {
        return Ok(None);
    };
    host.deadline.set(Instant::now() + TIME);
    times.sort_by(f64::total_cmp);
    let count = times.len();
    let dispatch: Function = ctx.globals().get("__dispatch")?;
    for time in times.into_iter().chain([duration]) {
        let data = if time == duration {
            serde_json::json!({"playerState":"IDLE","idleReason":"FINISHED","currentTime":time,"duration":duration})
        } else {
            serde_json::json!({"playerState":"PLAYING","currentTime":time,"duration":duration})
        };
        let input = serde_json::json!({"type":"state","data":data}).to_string();
        finish(ctx, host, dispatch.call((input,))?)?;
        ctx.drain_jobs().map_err(|_| Error::Script)?;
        while !host.expired()
            && !ctx.eval::<bool, _>("wptReport.complete")?
            && (host.xhr.active()
                || ctx
                    .eval::<Option<u64>, _>("__delay()")?
                    .is_some_and(|ms| ms <= 100))
        {
            tick(ctx, host)?;
        }
        if ctx.eval::<bool, _>("wptReport.complete || JSON.parse(__take()).actions.length > 0")?
            || source.duration_bounds().map(|b| b[1]) != Some(duration)
        {
            break;
        }
    }
    Ok(Some(count))
}

fn decode(source: &Presentation, start: f64) -> Option<(Vec<f64>, f64)> {
    let ranges = source.buffered()?;
    let [range] = ranges.as_slice() else {
        return None;
    };
    let [last_pts, duration] = source.duration_bounds()?;
    if range.start > start + 1.0 || range.end < duration {
        return None;
    }
    let mpd = source.read(source.entry())?.0;
    let doc = roxmltree::Document::parse(std::str::from_utf8(&mpd).ok()?).ok()?;
    if doc.root_element().attribute("type")? != "static" {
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
        let output = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-protocol_whitelist",
                "pipe",
                "-f",
                "mov",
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
            if last["pts"].as_f64()? + last["duration"].as_f64()? < end {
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
            let time = frame["pts"].as_f64()? / scale;
            if time >= start && time < duration {
                times.push(time)
            }
        }
    }
    (times.iter().copied().max_by(f64::total_cmp)? == last_pts).then_some((times, duration))
}
