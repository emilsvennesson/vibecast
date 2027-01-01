//! One period per decoder configuration. Address fragments by
//! presentation time so removing a middle segment cannot redirect old URLs.
use super::{Bytes, State, Track};
use quick_xml::Writer;
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

pub(super) fn manifest(state: &mut State) -> Option<Bytes> {
    let now = OffsetDateTime::now_utc();
    let mut end = 0.0_f64;
    let mut common_end = f64::INFINITY;
    let mut last_start = 0.0_f64;
    for track in state.tracks.values() {
        let tail = &track.segments.last()?.0;
        let scale = f64::from(track.init.as_ref()?.scale);
        last_start = last_start.max(tail.last_pts as f64 / scale);
        common_end = common_end.min(tail.end as f64 / scale);
        end = end.max(tail.end as f64 / scale);
    }
    // A DASH period can end within a sample. If the last samples overlap,
    // cover the period on every track without excluding any sample starts.
    if state.ended && last_start < common_end {
        end = common_end;
    }
    if end == 0.0 {
        return None;
    }
    let mut xml = Writer::new(Vec::new());
    let mut mpd = xml.create_element("MPD").with_attributes([
        ("xmlns", "urn:mpeg:dash:schema:mpd:2011"),
        ("profiles", "urn:mpeg:dash:profile:isoff-live:2011"),
        ("minBufferTime", "PT1S"),
    ]);
    // Keep the period's wall-clock origin stable through the final refresh.
    if !state.ended && state.availability_start.is_none() {
        state.availability_start = Some(
            now.checked_sub(time::Duration::checked_seconds_f64(end)?)?
                .replace_nanosecond(0)
                .ok()?,
        );
    }
    if let Some(start) = state.availability_start {
        mpd = mpd
            .with_attribute((
                "availabilityStartTime",
                start.format(&Rfc3339).ok()?.as_str(),
            ))
            .with_attribute(("publishTime", now.format(&Rfc3339).ok()?.as_str()));
    }
    let duration = format!("PT{end:.9}S");
    if state.ended {
        mpd = mpd
            .with_attribute(("type", "static"))
            .with_attribute(("mediaPresentationDuration", duration.as_str()));
    } else {
        mpd = mpd
            .with_attribute(("type", "dynamic"))
            .with_attribute(("minimumUpdatePeriod", "PT1S"));
    }
    // Build periods from retained media, not from initialization arrival.
    // Replacing, removing or reappending fragments can change the boundaries.
    let mut starts = vec![0.];
    if let Some(video) = state.tracks.get("video") {
        let scale = f64::from(video.init.as_ref()?.scale);
        for pair in video.segments.windows(2) {
            if pair[0].0.init_id != pair[1].0.init_id {
                starts.push(pair[1].0.start as f64 / scale);
            }
        }
    }
    mpd.write_inner_content(|w| {
        for (index, &start) in starts.iter().enumerate() {
            let stop = starts.get(index + 1).copied();
            let start_text = format!("PT{start}S");
            let mut period = w
                .create_element("Period")
                .with_attribute(("id", start.to_string().as_str()))
                .with_attribute(("start", start_text.as_str()));
            if state.ended || stop.is_some() {
                let length = stop.unwrap_or(end) - start;
                period = period.with_attribute(("duration", format!("PT{length:.9}S").as_str()));
            }
            period.write_inner_content(|w| {
                for (kind, track) in &state.tracks {
                    write_track(w, kind, track, start, stop)?;
                }
                Ok(())
            })?;
        }
        Ok(())
    })
    .ok()?;
    Some(xml.into_inner().into())
}

fn write_track(
    xml: &mut Writer<Vec<u8>>,
    kind: &str,
    track: &Track,
    start: f64,
    stop: Option<f64>,
) -> std::io::Result<()> {
    // A segment crossing a period boundary belongs to both periods.
    // presentationTimeOffset keeps both copies on the same media clock.
    let scale = track.init.as_ref().unwrap().scale;
    let ticks = |seconds: f64| (seconds * f64::from(scale)).round() as u64;
    let offset = ticks(start);
    let first = track.segments.partition_point(|(f, _)| f.end <= offset);
    let last = stop.map_or(track.segments.len(), |t| {
        track.segments.partition_point(|(f, _)| f.start < ticks(t))
    });
    let limit = stop.map_or(u64::MAX, ticks);
    let slice_audio = kind == "audio" && (offset > 0 || stop.is_some());
    let media = if slice_audio {
        format!("audio-$Time$-{offset}-{limit}.m4s")
    } else {
        format!("{kind}-$Time$.m4s")
    };
    let segments = &track.segments[first..last];
    let Some((f, data)) = segments.first() else {
        return Ok(());
    };
    let init = track.config(f.init_id).unwrap();
    let initialization = if init.id == 0 {
        format!("{kind}.mp4")
    } else {
        format!("{kind}-init{}.mp4", init.id)
    };
    let scale = scale.to_string();
    let bandwidth =
        (8.0 * data.len() as f64 * f64::from(init.scale) / (f.end - f.start) as f64).ceil() as u64;
    xml.create_element("AdaptationSet")
        .with_attribute(("contentType", kind))
        .with_attribute(("mimeType", format!("{kind}/mp4").as_str()))
        .write_inner_content(|w| {
            let mut rep = w
                .create_element("Representation")
                .with_attribute(("id", kind))
                .with_attribute(("codecs", init.codec.as_str()))
                .with_attribute(("bandwidth", bandwidth.to_string().as_str()));
            if let Some((width, height)) = init.dimensions {
                rep = rep
                    .with_attribute(("width", width.to_string().as_str()))
                    .with_attribute(("height", height.to_string().as_str()));
            }
            rep.write_inner_content(|w| {
                w.create_element("SegmentTemplate")
                    .with_attribute(("timescale", scale.as_str()))
                    .with_attribute((
                        "startNumber",
                        (track.sequence + first as u64).to_string().as_str(),
                    ))
                    .with_attribute(("presentationTimeOffset", offset.to_string().as_str()))
                    .with_attribute(("initialization", initialization.as_str()))
                    .with_attribute(("media", media.as_str()))
                    .write_inner_content(|w| {
                        w.create_element("SegmentTimeline")
                            .write_inner_content(|w| {
                                write_timeline(w, track, first..last, offset, limit, slice_audio)
                            })?;
                        Ok(())
                    })?;
                Ok(())
            })?;
            Ok(())
        })?;
    Ok(())
}

fn write_timeline(
    w: &mut Writer<Vec<u8>>,
    track: &Track,
    range: std::ops::Range<usize>,
    offset: u64,
    limit: u64,
    slice_audio: bool,
) -> std::io::Result<()> {
    let mut segment = |start: u64, end: u64| {
        w.create_element("S")
            .with_attribute(("t", start.to_string().as_str()))
            .with_attribute(("d", (end - start).to_string().as_str()))
            .write_empty()
            .map(|_| ())
    };
    for index in range {
        let f = &track.segments[index].0;
        if !slice_audio || (f.start >= offset && f.end <= limit) {
            segment(f.start, f.end)?;
            continue;
        }
        let part = track
            .audio_slice(index, offset, limit)
            .ok_or(std::io::ErrorKind::InvalidData)?;
        // A frame spanning the boundary can be buffered already. Give it
        // a separate URL so the remaining audio is independently addressable.
        let mut start = part.first.timestamp;
        if start < offset {
            let end = start
                .saturating_add(u64::from(part.first.duration))
                .min(part.end);
            segment(start, end)?;
            start = end;
        }
        if start < part.end {
            segment(start, part.end)?;
        }
    }
    Ok(())
}
