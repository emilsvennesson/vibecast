//! QuickJS bindings and player resource adapter for the independent MSE engine.
use super::{snapshot, Host};

use rquickjs::{convert::List, function::OnceFn, Ctx, Function, TypedArray};
use std::{
    cell::Cell,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use sysinfo::{MemoryRefreshKind, System};
use vibecast_sdk::{MediaBuffer, MediaResources};

type ChunkParameters = List<(u8, Option<List<(u16, u16)>>, Option<Vec<u8>>)>;
type SampleProtection = List<(Vec<u8>, Vec<u8>, Vec<List<(u16, u32)>>)>;
type ChunkRecord<'js> = List<(
    bool,
    u64,
    u32,
    TypedArray<'js, u8>,
    Option<SampleProtection>,
)>;

pub(super) struct Files {
    pub id: String,
    pub source: Arc<vibecast_mse::Presentation>,
    pub attachment: Option<vibecast_eme::backend::Attachment>,
}

impl MediaResources for Files {
    fn presentation_id(&self) -> Option<&str> {
        Some(&self.id)
    }

    fn eme_attachment(&self) -> Option<(&str, u32, u32)> {
        self.attachment
            .as_ref()
            .map(|a| (a.document_id.as_str(), a.element_id, a.keys_id))
    }

    fn entry(&self) -> &'static str {
        self.source.entry()
    }

    fn buffered(&self) -> Option<Vec<MediaBuffer>> {
        Some(
            self.source
                .buffered()?
                .into_iter()
                .map(|r| MediaBuffer {
                    start: r.start,
                    end: r.end,
                })
                .collect(),
        )
    }

    fn read(&self, name: &str) -> Option<(bytes::Bytes, &'static str)> {
        self.source.read(name)
    }
}

// Bound empty attachments too, even before an app allocates any buffers.
const MEDIA_SLOTS: usize = 64;

pub(super) fn install<'js>(ctx: &Ctx<'js>, host: &Rc<Host>) -> rquickjs::Result<()> {
    ctx.globals().set("__mediaSlots", MEDIA_SLOTS)?;
    ctx.globals()
        .set("__audioSlots", vibecast_mse::AUDIO_SLOTS.to_vec())?;
    ctx.globals().set(
        "__collectMedia",
        Function::new(ctx.clone(), |ctx: Ctx<'_>| ctx.run_gc())?,
    )?;
    let owner = host.clone();
    ctx.globals().set(
        "__openMedia",
        Function::new(
            ctx.clone(),
            move |sample_entries: Vec<String>,
                  max_width: u32,
                  max_height: u32,
                  hevc_profiles: u32,
                  iamf_codecs: Vec<String>| {
                let mut sources = owner.presentations.borrow_mut();
                if sources.len() >= MEDIA_SLOTS {
                    return None;
                }
                let id = uuid::Uuid::new_v4().to_string();
                let limits = vibecast_mse::Mp4Limits {
                    sample_entries,
                    iamf_codecs,
                    hevc_profiles,
                    max_avc_level_idc: owner.decoder.max_avc_level_idc,
                    max_hevc_level_idc: owner.decoder.max_hevc_level_idc,
                    max_vp9_level: owner.decoder.max_vp9_level,
                    max_av1_level_idx: owner.decoder.max_av1_level_idx,
                    max_width,
                    max_height,
                };
                let source = vibecast_mse::Presentation::with_mp4_limits(limits);
                sources.insert(id.clone(), Arc::new(source));
                Some(id)
            },
        )?,
    )?;
    let owner = host.clone();
    ctx.globals().set(
        "__encryptedMedia",
        Function::new(ctx.clone(), move |id: String| {
            owner
                .presentations
                .borrow()
                .get(&id)
                .is_some_and(|source| source.has_encrypted_media())
        })?,
    )?;
    let owner = host.clone();
    ctx.globals().set(
        "__resetMedia",
        Function::new(ctx.clone(), move |id: String| {
            owner
                .presentations
                .borrow()
                .get(&id)
                .is_some_and(|source| source.reset())
        })?,
    )?;
    let owner = host.clone();
    ctx.globals().set(
        "__mediaTrackInfo",
        Function::new(ctx.clone(), move |id: String, kind: String| {
            let sources = owner.presentations.borrow();
            let (number, language) = sources.get(&id)?.track_info(&kind)?;
            // Separate MP4 files can both use track ID 1.
            Some(vec![format!("{kind}-{number}"), language])
        })?,
    )?;
    let owner = host.clone();
    ctx.globals().set(
        "__selectMediaTrack",
        Function::new(
            ctx.clone(),
            move |id: String, kind: String, selected: bool| {
                if let Some(source) = owner.presentations.borrow().get(&id) {
                    source.select_track(&kind, selected);
                }
            },
        )?,
    )?;
    let owner = host.clone();
    ctx.globals().set(
        "__videoDimensions",
        Function::new(ctx.clone(), move |id: String, position: f64| {
            let sources = owner.presentations.borrow();
            let (width, height) = sources.get(&id)?.video_dimensions(position)?;
            Some(vec![width, height])
        })?,
    )?;
    let owner = host.clone();
    ctx.globals().set(
        "__durationBounds",
        Function::new(ctx.clone(), move |id: String| {
            Some(
                owner
                    .presentations
                    .borrow()
                    .get(&id)?
                    .duration_bounds()?
                    .to_vec(),
            )
        })?,
    )?;
    let owner = host.clone();
    ctx.globals().set(
        "__mediaRanges",
        Function::new(ctx.clone(), move |id: String, kind: String| {
            let sources = owner.presentations.borrow();
            let source = sources.get(&id)?;
            Some(source.ranges(&kind))
        })?,
    )?;
    let owner = host.clone();
    ctx.globals().set(
        "__removeTrack",
        Function::new(ctx.clone(), move |id: String, kind: String| {
            if let Some(source) = owner.presentations.borrow().get(&id) {
                source.remove_track(&kind);
            }
        })?,
    )?;
    let owner = host.clone();
    ctx.globals().set(
        "__removeMedia",
        Function::new(
            ctx.clone(),
            move |id: String, kind: String, start: f64, end: f64| {
                owner
                    .presentations
                    .borrow()
                    .get(&id)
                    .is_some_and(|source| source.remove(&kind, start, end))
            },
        )?,
    )?;
    let owner = host.clone();
    // Bound OS queries independently of append frequency. Sample RAM only,
    // never processes or swap. An unsupported reading leaves bitrate sizing active.
    let memory = Cell::<Option<(Instant, Option<u64>)>>::new(None);
    ctx.globals().set(
        "__makeMediaRoom",
        Function::new(
            ctx.clone(),
            move |id: String, incoming: usize, position: f64| {
                let sources = owner.presentations.borrow();
                let source = sources.get(&id)?;
                // Other elements share the receiver budget but cannot be evicted
                // using this element's playback clock.
                let reserved = sources
                    .iter()
                    .filter(|(key, _)| **key != id)
                    .try_fold(incoming, |total, (_, other)| {
                        total.checked_add(other.retained_bytes())
                    })?;
                let available = match memory.get() {
                    Some((at, bytes)) if at.elapsed() < Duration::from_secs(5) => bytes,
                    _ => {
                        let mut system = System::new();
                        system.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());
                        let bytes = (system.total_memory() > 0).then(|| system.available_memory());
                        memory.set(Some((Instant::now(), bytes)));
                        bytes
                    }
                };
                source.make_room_with_memory(reserved, position, available)
            },
        )?,
    )?;
    let owner = host.clone();
    ctx.globals().set(
        "__changeMediaType",
        Function::new(ctx.clone(), move |id: String, kind: String| {
            if let Some(source) = owner.presentations.borrow().get(&id) {
                source.change_type(&kind);
            }
        })?,
    )?;
    let owner = host.clone();
    ctx.globals().set(
        "__mediaTiming",
        Function::new(
            ctx.clone(),
            move |id: String, kind: String, sequence: Option<bool>, offset: Option<f64>| {
                let sources = owner.presentations.borrow();
                let source = sources.get(&id)?;
                if let Some(sequence) = sequence {
                    source.set_sequence(&kind, sequence).then_some(())?;
                } else if let Some(offset) = offset {
                    source.set_timestamp_offset(&kind, offset).then_some(())?;
                }
                Some(source.timestamp_offset(&kind))
            },
        )?,
    )?;
    ctx.globals().set(
        "__supportsOpusHeader",
        Function::new(ctx.clone(), |channels: u8, description: Vec<u8>| {
            vibecast_mse::ChunkConfig::supports_opus_header(channels, &description)
        })?,
    )?;
    let owner = host.clone();
    ctx.globals().set(
        "__appendChunks",
        Function::new(
            ctx.clone(),
            move |id: String,
                  kind: String,
                  List((parameter, dimensions, description)): ChunkParameters,
                  records: Vec<ChunkRecord>,
                  start: f64,
                  end: f64| {
                use vibecast_mse::{ChunkConfig, EncodedChunk, TimeRange};
                let config = match kind.as_str() {
                    "audio" => match description.as_deref() {
                        Some(description) => ChunkConfig::OpusHead {
                            channels: parameter,
                            description,
                        },
                        None => ChunkConfig::Opus {
                            channels: parameter,
                        },
                    },
                    "video" => ChunkConfig::Vp9 {
                        level: parameter,
                        coded_size: dimensions.map(|List(size)| size),
                    },
                    _ => return None,
                };
                let sources = owner.presentations.borrow();
                let source = sources.get(&id)?;
                let mut chunks = Vec::new();
                for List((key, timestamp_us, duration_us, data, protection)) in records {
                    if owner.expired() {
                        return None;
                    }
                    let protection = match protection {
                        Some(List((id, iv, pairs))) => Some(vibecast_mse::CencSample {
                            key_id: id.try_into().ok()?,
                            iv,
                            subsamples: pairs.into_iter().map(|List(pair)| pair).collect(),
                        }),
                        None => None,
                    };
                    chunks.push(EncodedChunk {
                        protection,
                        key,
                        timestamp_us,
                        duration_us,
                        data: snapshot::copy(&data)?,
                    });
                }
                source.append_encoded(config, &chunks, TimeRange { start, end })?;
                Some(List((
                    source.initial_duration(&kind).unwrap_or(f64::NAN),
                    Vec::<String>::new(),
                )))
            },
        )?,
    )?;
    let owner = host.clone();
    ctx.globals().set(
        "__appendMedia",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, id: String, kind: String, data: Option<TypedArray<'js, u8>>| {
                let Some(data) = data else {
                    if let Some(source) = owner.presentations.borrow().get(&id) {
                        source.abort(&kind);
                    }
                    return Ok(None);
                };
                let Some(bytes) = snapshot::copy(&data) else {
                    return Ok(None);
                };
                let owner = owner.clone();
                Function::new(
                    ctx,
                    OnceFn::new(
                        move |ctx: Ctx<'js>, start: f64, end: f64, input: Option<String>| {
                            if owner.expired() {
                                return None;
                            }
                            let sources = owner.presentations.borrow();
                            let source = sources.get(&id)?;
                            let window = vibecast_mse::TimeRange { start, end };
                            let mut events = Vec::new();
                            if input.as_deref() == Some("adts") {
                                source.append_adts(bytes, window)?;
                            } else if input.as_deref() == Some("mp3") {
                                source.append_mp3(bytes, window)?;
                            } else if let Some(codec) = input {
                                let codec = vibecast_mse::WebmCodecs::from_tokens(&codec)?;
                                for kid in source.append_webm_to(&kind, codec, bytes, window)? {
                                    events.push(List((
                                        "webm",
                                        TypedArray::new_copy(ctx.clone(), kid).ok()?,
                                    )));
                                }
                            } else {
                                for group in source.append_mp4(&kind, bytes, window)? {
                                    events.push(List((
                                        "cenc",
                                        TypedArray::new_copy(ctx.clone(), group).ok()?,
                                    )));
                                }
                            }
                            Some(List((
                                source.initial_duration(&kind).unwrap_or(f64::NAN),
                                events,
                            )))
                        },
                    ),
                )
                .map(Some)
            },
        )?,
    )?;
    let owner = host.clone();
    ctx.globals().set(
        "__endMedia",
        Function::new(ctx.clone(), move |id: String, detach: bool| {
            let mut sources = owner.presentations.borrow_mut();
            if detach {
                sources.remove(&id).map(|_| 0.0)
            } else {
                sources.get(&id)?.end()
            }
        })?,
    )?;
    Ok(())
}
