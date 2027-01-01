//! One period, one representation per SourceBuffer. Address fragments by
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
    mpd.write_inner_content(|w| {
        let mut period = w
            .create_element("Period")
            .with_attributes([("id", "0"), ("start", "PT0S")]);
        if state.ended {
            period = period.with_attribute(("duration", duration.as_str()));
        }
        period.write_inner_content(|w| {
            for (kind, track) in &state.tracks {
                write_track(w, kind, track)?;
            }
            Ok(())
        })?;
        Ok(())
    })
    .ok()?;
    Some(xml.into_inner().into())
}

fn write_track(xml: &mut Writer<Vec<u8>>, kind: &str, track: &Track) -> std::io::Result<()> {
    // manifest() already verified every track has a nonempty range.
    let init = track.init.as_ref().unwrap();
    let scale = init.scale.to_string();
    let (f, data) = &track.segments[0];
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
                    .with_attribute(("startNumber", track.sequence.to_string().as_str()))
                    .with_attribute(("initialization", format!("{kind}.mp4").as_str()))
                    .with_attribute(("media", format!("{kind}-$Time$.m4s").as_str()))
                    .write_inner_content(|w| {
                        w.create_element("SegmentTimeline")
                            .write_inner_content(|w| {
                                for (f, _) in &track.segments {
                                    w.create_element("S")
                                        .with_attribute(("t", f.start.to_string().as_str()))
                                        .with_attribute((
                                            "d",
                                            (f.end - f.start).to_string().as_str(),
                                        ))
                                        .write_empty()?;
                                }
                                Ok(())
                            })?;
                        Ok(())
                    })?;
                Ok(())
            })?;
            Ok(())
        })?;
    Ok(())
}
