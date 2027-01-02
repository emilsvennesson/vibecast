//! One period per decoder configuration. Address fragments by
//! presentation time so removing a middle segment cannot redirect old URLs.
use super::{Bytes, Init, State, Track};
use quick_xml::Writer;
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

pub(super) fn window_start(state: &State) -> f64 {
    state
        .tracks
        .values()
        .filter(|t| !t.disabled)
        .filter_map(|t| t.segments.first().map(|(f, _)| f.start_seconds()))
        .fold(0., f64::max)
}

pub(super) fn periods(state: &State) -> Vec<f64> {
    // Build periods from retained media, not from initialization arrival.
    // Replacing, removing or reappending fragments can change the boundaries.
    let mut starts = vec![state.period_start];
    // Establish audio boundaries first. A multiplexed configuration change
    // can start audio just before the first picture of the new clip.
    for (kind, track) in state.tracks.iter().filter(|(_, t)| !t.disabled) {
        let audio_boundaries = &starts[..];
        let mut changes = Vec::new();
        for pair in track.segments.windows(2) {
            let next = &pair[1].0;
            // Clips with decoder pre-skip need a fresh decoder on restart.
            if pair[0].0.init_id != next.init_id
                || (next.decode == next.start
                    && track
                        .config(next.init_id)
                        .is_some_and(Init::decoder_pre_skip))
            {
                let start = next.start_seconds();
                if start <= state.period_start {
                    continue;
                }
                if kind == "video" {
                    let i = audio_boundaries.partition_point(|&t| t <= pair[0].0.last_seconds());
                    if audio_boundaries.get(i).is_some_and(|&t| t <= start) {
                        continue;
                    }
                }
                changes.push(start);
            }
        }
        starts.extend(changes);
    }
    starts.sort_by(f64::total_cmp);
    starts.dedup();
    starts
}

pub(super) fn manifest(state: &mut State) -> Option<Bytes> {
    let now = OffsetDateTime::now_utc();
    let mut end = 0.0_f64;
    let mut common_end = f64::INFINITY;
    let mut last_start = 0.0_f64;
    for track in state.tracks.values().filter(|t| !t.disabled) {
        let tail = &track.segments.last()?.0;
        last_start = last_start.max(tail.last_seconds());
        common_end = common_end.min(tail.end_seconds());
        end = end.max(tail.end_seconds());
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
    if state.tracks.values().any(|t| {
        t.segments
            .iter()
            .any(|(f, _)| t.config(f.init_id).is_some_and(|i| i.protection.is_some()))
    }) {
        mpd = mpd.with_attribute(("xmlns:cenc", "urn:mpeg:cenc:2013"));
    }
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
    // A seek can refill an earlier window.
    if window_start(state) < state.period_start {
        state.period_start = 0.;
    }
    // A faster track may already contain segments belonging to a future
    // period. Wait for the other tracks before advertising those starts,
    // or a refresh can strand cached addresses beyond the new period end.
    // Keep crossing fragments whole and publish all tails once sealed.
    let visible_end = if state.ended {
        f64::INFINITY
    } else {
        common_end
    };
    let starts = periods(state);
    mpd.write_inner_content(|w| {
        for (index, &start) in starts.iter().enumerate() {
            if start >= visible_end {
                break;
            }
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
                    if !track.disabled {
                        write_track(w, kind, track, start, stop, visible_end)?;
                    }
                }
                Ok(())
            })?;
        }
        Ok(())
    })
    .ok()?;
    Some(xml.into_inner().into())
}

// MPEG channel configuration indices describe speaker positions. The MP4
// sample entry can report stereo even for a multichannel bitstream.
fn channel_layout(init: &Init) -> Option<u8> {
    use mp4_atom::Codec;
    let audio = match init.description.codecs.as_slice() {
        [Codec::Mp4a(audio)] => audio,
        [Codec::Ac3(a)] => return ac3_layout(a.dac3.acmod, a.dac3.lfeon),
        [Codec::Eac3(a)] => {
            let [stream] = a.dec3.substreams.as_slice() else {
                return None;
            };
            if stream.num_dep_sub != 0 {
                return None;
            }
            return ac3_layout(stream.acmod, stream.lfeon);
        }
        _ => return None,
    };
    let config = &audio.esds.es_desc.dec_config;
    let asc = config.dec_specific.as_ref()?;
    (matches!(config.object_type_indication, 0x40 | 0x67)
        && asc.profile == 2
        && (1..=7).contains(&asc.chan_conf))
    .then_some(asc.chan_conf)
}

// Only advertise layouts with an exact MPEG equivalent.
fn ac3_layout(mode: u8, lfe: bool) -> Option<u8> {
    match (mode, lfe) {
        (1..=3, false) => Some(mode),
        (5, false) => Some(4),
        (7, false) => Some(5),
        (7, true) => Some(6),
        _ => None,
    }
}

fn write_track(
    xml: &mut Writer<Vec<u8>>,
    key: &str,
    track: &Track,
    start: f64,
    stop: Option<f64>,
    visible_end: f64,
) -> std::io::Result<()> {
    // Assign samples to the period containing their start, even when the
    // last frame of the old configuration extends across the boundary.
    let first = track
        .segments
        .partition_point(|(f, _)| f.last_pts < (start * f64::from(f.scale)).round() as u64);
    let Some((f, data)) = track.segments.get(first) else {
        return Ok(());
    };
    let scale = f.scale;
    let ticks = |seconds: f64| (seconds * f64::from(scale)).round() as u64;
    let offset = ticks(start);
    let last = track.segments.partition_point(|(f, _)| {
        f.start_seconds() < visible_end
            && stop.is_none_or(|t| f.start < (t * f64::from(f.scale)).round() as u64)
    });
    if first >= last {
        return Ok(());
    }
    let limit = stop.map_or(u64::MAX, ticks);
    let init = track.config(f.init_id).unwrap();
    let kind = super::media_kind(key);
    let slice_audio = kind == "audio" && (offset > 0 || stop.is_some());
    let shift = if kind == "audio" && offset > 0 && init.delay == 0 && !init.decoder_pre_skip() {
        init.media_time
    } else {
        0
    };
    let presentation_offset = offset
        .checked_add(shift)
        .ok_or(std::io::ErrorKind::InvalidData)?;
    let prefix = if shift != 0 {
        format!("{key}-init{}-raw", init.id)
    } else if init.id == 0 {
        key.to_owned()
    } else {
        format!("{key}-init{}", init.id)
    };
    let factor = if init.divisor == 1 {
        1
    } else {
        track.segments[first..last].iter().fold(
            num_integer::gcd(init.divisor, presentation_offset),
            |d, (fragment, _)| num_integer::gcd(d, fragment.divisor),
        )
    };
    // A protected track must keep the original initialization and offsets.
    if init.protection.is_some() && (shift != 0 || factor != 1) {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    // A later append can require finer ticks. Keep previously published
    // addresses bound to the clock used in their manifest.
    let prefix = if factor > 1 {
        format!("clock{factor}-{prefix}")
    } else {
        prefix
    };
    let presentation_offset = presentation_offset / factor;
    let (init_ext, media_ext, container) = if init.codec == "vorbis" {
        ("init.webm", "webm", "webm")
    } else {
        ("mp4", "m4s", "mp4")
    };
    let initialization = format!("{prefix}.{init_ext}");
    let media = if slice_audio {
        format!("{prefix}-$Time$-{offset}-{limit}.{media_ext}")
    } else {
        format!("{prefix}-$Time$.{media_ext}")
    };
    let scale = (u64::from(scale) / factor).to_string();
    let bandwidth =
        (8.0 * data.len() as f64 * f64::from(init.scale) / (f.end - f.start) as f64).ceil() as u64;
    let language = (kind == "audio" && init.language != "und" && !init.language.is_empty())
        .then_some(("lang", init.language.as_str()));
    xml.create_element("AdaptationSet")
        .with_attribute(("contentType", kind))
        .with_attribute(("mimeType", format!("{kind}/{container}").as_str()))
        .with_attributes(language)
        .write_inner_content(|w| {
            if let Some(protection) = &init.protection {
                protection.write(w, &init.bytes)?;
            }
            let mut rep = w
                .create_element("Representation")
                .with_attribute(("id", key))
                .with_attribute(("codecs", init.codec.as_str()))
                .with_attribute(("bandwidth", bandwidth.to_string().as_str()));
            if let Some((width, height)) = init.dimensions {
                rep = rep
                    .with_attribute(("width", width.to_string().as_str()))
                    .with_attribute(("height", height.to_string().as_str()));
            }
            rep.write_inner_content(|w| {
                if let Some(layout) = channel_layout(init) {
                    w.create_element("AudioChannelConfiguration")
                        .with_attribute((
                            "schemeIdUri",
                            "urn:mpeg:dash:23003:3:audio_channel_configuration:2011",
                        ))
                        .with_attribute(("value", layout.to_string().as_str()))
                        .write_empty()?;
                }
                w.create_element("SegmentTemplate")
                    .with_attribute(("timescale", scale.as_str()))
                    .with_attribute((
                        "startNumber",
                        (track.sequence + first as u64).to_string().as_str(),
                    ))
                    .with_attribute((
                        "presentationTimeOffset",
                        presentation_offset.to_string().as_str(),
                    ))
                    .with_attribute(("initialization", initialization.as_str()))
                    .with_attribute(("media", media.as_str()))
                    .write_inner_content(|w| {
                        w.create_element("SegmentTimeline")
                            .write_inner_content(|w| {
                                write_timeline(
                                    w,
                                    track,
                                    first..last,
                                    offset,
                                    limit,
                                    slice_audio,
                                    (shift, factor),
                                )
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
    (shift, factor): (u64, u64),
) -> std::io::Result<()> {
    let mut segment = |start: u64, end: u64| {
        let time = start
            .checked_add(shift)
            .ok_or(std::io::ErrorKind::InvalidData)?;
        w.create_element("S")
            .with_attribute(("t", (time / factor).to_string().as_str()))
            .with_attribute(("d", ((end - start) / factor).to_string().as_str()))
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
        segment(part.first.timestamp, part.end)?;
    }
    Ok(())
}
