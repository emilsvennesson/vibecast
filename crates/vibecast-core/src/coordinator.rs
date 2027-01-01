use cast_messages::{MediaCategory, MediaInfo, MediaMetadata, StreamType};
use serde_json::Value;
use vibecast_sdk::PlaybackMedia;
/// Build a fully resolved `MediaInfo` from app-resolved media.
pub(crate) fn media_info(media: &PlaybackMedia) -> MediaInfo {
    let primary = media.streams.first();
    let metadata = if media.title.is_some() || media.subtitle.is_some() || !media.images.is_empty()
    {
        Some(MediaMetadata {
            title: media.title.clone(),
            subtitle: media.subtitle.clone(),
            images: media.images.clone(),
            ..MediaMetadata::default()
        })
    } else {
        None
    };
    let content_id = media
        .content_id
        .clone()
        .or_else(|| {
            primary
                .and_then(|stream| stream.source.as_url())
                .map(str::to_string)
        })
        .unwrap_or_default();
    let is_live = media.stream_type == StreamType::Live;
    MediaInfo {
        ads: media.ads.clone().unwrap_or_default(),
        content_id,
        entity: None,
        tracks: media.tracks.clone(),
        text_track_style: media.text_track_style.clone(),
        content_type: primary
            .map(|stream| stream.content_type.clone())
            .unwrap_or_default(),
        stream_type: media.stream_type,
        metadata,
        duration: media.duration,
        custom_data: media.custom_data.clone().filter(is_non_empty_object),
        // An explicit public ID can resolve to a private, signed player URL.
        content_url: primary
            .filter(|_| media.content_id.is_none())
            .and_then(|stream| stream.source.as_url())
            .map(str::to_string),
        media_category: Some(
            if primary.is_some_and(|s| s.content_type.starts_with("audio/")) {
                MediaCategory::Audio
            } else {
                MediaCategory::Video
            },
        ),
        start_absolute_time: media.start_absolute_time,
        is_live_media: if is_live { Some(true) } else { None },
    }
}

fn is_non_empty_object(value: &Value) -> bool {
    !matches!(value, Value::Object(map) if map.is_empty())
}
