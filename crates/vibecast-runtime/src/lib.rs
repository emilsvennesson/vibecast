//! Experimental media-only web receivers. The player always owns playback.
#![deny(unsafe_code)]
mod network;
mod worker;

use async_trait::async_trait;
use cast_receiver::SessionError;
use serde_json::{json, Value};
use std::sync::Arc;
use vibecast_core::{AppResolver, PreparedApp};
use vibecast_sdk::{
    AppContext, AppSession, LoadRequest, MediaMetadata, MediaResolveError, MessageDisposition,
    PlaybackMedia, PlaybackState, PlaybackStream, StreamSource,
};

const COMMAND_AND_CONTROL: &str = "urn:x-cast:com.google.cast.cac";
const REGISTRY: &str = "https://clients3.google.com/cast/chromecast/device/app";

/// Shared browser identity. Decoder and display details come from each player
/// unless the operator supplies explicit reporting overrides.
#[derive(Clone)]
pub struct DeviceProfile {
    pub model: String,
    pub manufacturer: String,
    pub firmware: String,
    pub user_agent: String,
    pub locale: String,
    pub volume_level: f64,
    pub muted: bool,
    pub device_capabilities: String,
    pub resolution: Option<[u32; 2]>,
    pub video_codecs: Option<Vec<String>>,
}

impl Default for DeviceProfile {
    fn default() -> Self {
        Self {
            model: "Chromecast".into(),
            manufacturer: "Google Inc.".into(),
            firmware: "1.56.500000".into(),
            user_agent: "vibecast".into(),
            locale: "en-US".into(),
            volume_level: 1.0,
            muted: false,
            device_capabilities: "{}".into(),
            resolution: None,
            video_codecs: None,
        }
    }
}

/// Resolve unregistered app IDs using the remote Cast catalog.
pub struct Resolver {
    registry: String,
    pub profile: DeviceProfile,
}
impl Resolver {
    pub fn remote() -> Self {
        Self {
            registry: REGISTRY.to_owned(),
            profile: Default::default(),
        }
    }

    /// The development harness supplies an isolated local application catalog.
    pub fn loopback(port: u16) -> Self {
        Self {
            profile: Default::default(),
            registry: format!("http://127.0.0.1:{port}/registry"),
        }
    }
}

#[async_trait]
impl AppResolver for Resolver {
    fn supports(&self, id: &str) -> bool {
        id.len() == 8 && id.bytes().all(|c| c.is_ascii_hexdigit())
    }

    async fn prepare(
        &self,
        id: &str,
        player: &vibecast_sdk::PlayerCapabilities,
    ) -> Result<PreparedApp, SessionError> {
        self.prepare_launch(id, player, &Default::default(), None)
            .await
    }
    async fn prepare_launch(
        &self,
        id: &str,
        player: &vibecast_sdk::PlayerCapabilities,
        identity: &cast_receiver::LaunchIdentity,
        eme: Option<Arc<dyn vibecast_eme::backend::Backend>>,
    ) -> Result<PreparedApp, SessionError> {
        if !self.supports(id) {
            return Err(SessionError::Rejected);
        }
        let (worker, display_name, namespaces) =
            worker::start(&self.registry, id, player, &self.profile, identity, eme)
                .await
                .map_err(|error| {
                    tracing::warn!(%error, "web receiver preparation failed");
                    SessionError::Rejected
                })?;
        Ok(PreparedApp {
            display_name,
            namespaces,
            http: worker.client.clone(),
            session: Arc::new(Session(worker)),
        })
    }
}

/// Register direct HTTP media using the ordinary provider catalog. It never
/// handles a failed web receiver or a URL from an unrecognized app.
pub struct DirectMedia(pub vibecast_sdk::AppManifest);

#[async_trait]
impl vibecast_sdk::AppProvider for DirectMedia {
    fn manifest(&self) -> vibecast_sdk::AppManifest {
        self.0.clone()
    }

    async fn launch(
        &self,
        _: &AppContext,
        _: vibecast_sdk::LaunchCredentials,
    ) -> Result<Arc<dyn AppSession>, vibecast_sdk::LaunchError> {
        Ok(Arc::new(DirectSession))
    }
}

struct DirectSession;

#[async_trait]
impl AppSession for DirectSession {
    async fn prepare_preload(
        &self,
        ctx: &AppContext,
        _id: u64,
        r: &LoadRequest,
    ) -> Option<PlaybackMedia> {
        playback(ctx, r.clone(), None, None).ok()
    }

    async fn resolve_media(
        &self,
        ctx: &AppContext,
        r: &LoadRequest,
    ) -> Result<PlaybackMedia, MediaResolveError> {
        playback(ctx, r.clone(), None, None)
    }
}

struct Session(worker::Worker);

fn load_data(r: &LoadRequest, kind: &str) -> Value {
    let mut data = json!({
        "type":kind, "requestId":r.request_id, "media":r.media,
        "autoplay":r.autoplay, "customData":r.custom_data
    });
    if let Some(time) = r.current_time {
        data["currentTime"] = json!(time);
    }
    if let Some(rate) = r.playback_rate {
        data["playbackRate"] = json!(rate);
    }
    if let Some(ids) = &r.active_track_ids {
        data["activeTrackIds"] = json!(ids);
    }
    data
}

fn media(
    ctx: &AppContext,
    mut config: Value,
    original: Option<&LoadRequest>,
    source: Option<StreamSource>,
    origin: &str,
) -> Result<PlaybackMedia, MediaResolveError> {
    let invalid = || MediaResolveError::invalid_request("INVALID_RECEIVER_MEDIA");
    let mut value = config.get_mut("data").ok_or_else(invalid)?.take();
    let info = value.get_mut("media").ok_or_else(invalid)?;
    if !info.is_object() {
        return Err(invalid());
    }
    if info.get("contentId").is_none() {
        info["contentId"] = info["contentUrl"].clone();
    }
    value["requestId"] = json!(0);
    let load: LoadRequest = serde_json::from_value(value).map_err(|_| invalid())?;
    let mut result = playback(ctx, load, original, source)?;

    if let Some(hooks) = config.get("network") {
        result.network = Some(vibecast_sdk::NetworkHooks {
            id: hooks["id"].as_u64().ok_or_else(invalid)?,
            manifest_request: hooks["manifestRequest"] == true,
            manifest_response: hooks["manifestResponse"] == true,
            segment_request: hooks["segmentRequest"] == true,
            segment_response: hooks["segmentResponse"] == true,
            captions_request: hooks["captionsRequest"] == true,
            license_request: hooks["licenseRequest"] == true,
            license_response: hooks["licenseResponse"] == true,
        });
    }
    if let Some(url) = config["licenseUrl"].as_str().filter(|s| !s.is_empty()) {
        worker::media_url(url)
            .filter(|u| u.scheme() == "https")
            .ok_or_else(invalid)?;
        let system = match config["protectionSystem"].as_str() {
            Some("com.widevine.alpha") => vibecast_sdk::DrmSystem::Widevine,
            Some("com.microsoft.playready") => vibecast_sdk::DrmSystem::PlayReady,
            Some("org.w3.clearkey") => vibecast_sdk::DrmSystem::ClearKey,
            _ => {
                return Err(MediaResolveError::invalid_request(
                    "UNSUPPORTED_PROTECTION_SYSTEM",
                ))
            }
        };
        let mut drm = vibecast_sdk::DrmInfo::new(system, url);
        drm.headers.insert("Origin".into(), origin.to_owned());
        drm.headers.insert("Referer".into(), format!("{origin}/"));
        result.streams[0].drm = Some(drm);
    }
    Ok(result)
}

fn display_text(value: Option<&str>) -> Option<String> {
    let text = value?.trim();
    if text.is_empty()
        || text.starts_with("//")
        || text.contains("://")
        || text.to_ascii_lowercase().starts_with("data:")
    {
        return None;
    }
    Some(text.to_owned())
}

fn inline_source(bytes: Vec<u8>) -> StreamSource {
    StreamSource::InlineMedia(vibecast_sdk::InlineMedia(bytes.into()))
}

fn playback(
    ctx: &AppContext,
    load: LoadRequest,
    original: Option<&LoadRequest>,
    source: Option<StreamSource>,
) -> Result<PlaybackMedia, MediaResolveError> {
    let item = load.media;
    let url = item.content_url.as_deref().unwrap_or(&item.content_id);
    let invalid = || MediaResolveError::invalid_request("INVALID_RECEIVER_MEDIA");
    // srcObject playback has no URL. A local presentation bound to this
    // action by the host supplies the media in both MSE attachment modes.
    let stream = if matches!(source, Some(StreamSource::Files(_))) || url.starts_with("blob:") {
        PlaybackStream {
            source: source.ok_or_else(invalid)?,
            ..PlaybackStream::url("", item.content_type)
        }
    } else {
        worker::media_url(url).ok_or_else(invalid)?;
        PlaybackStream::url(url, item.content_type)
    };
    let mut result = PlaybackMedia::new(
        &ctx.session_id,
        vec![stream],
        vibecast_sdk::normalize_stream_type(item.stream_type),
    );
    result.content_id = Some(original.map_or(item.content_id, |r| r.media.content_id.clone()));
    result.start_time = load.current_time.unwrap_or_default();
    if result.stream_type == vibecast_sdk::StreamType::Live {
        result.start_at_live_edge = Some(load.current_time.is_none());
    }
    result.start_absolute_time = item.start_absolute_time;
    result.autoplay = load.autoplay;
    result.duration = item.duration;
    result.custom_data = item.custom_data;
    result.ads = Some(item.ads);
    result.tracks = item.tracks;
    result.text_track_style = item.text_track_style;
    // An interceptor can replace the sender's MediaInfo with just a stream.
    for meta in item
        .metadata
        .iter()
        .chain(original.and_then(|r| r.media.metadata.as_ref()))
    {
        result.title = result.title.or_else(|| display_text(meta.title.as_deref()));
        result.subtitle = result
            .subtitle
            .or_else(|| display_text(meta.subtitle.as_deref().or(meta.artist.as_deref())));
        if result.images.is_empty() {
            result.images.clone_from(&meta.images);
        }
    }
    Ok(result)
}

fn valid_command(data: &Value) -> bool {
    if !data["requestId"].is_i64() {
        return false;
    }
    match data["type"].as_str() {
        Some("USER_ACTION" | "DISPLAY_STATUS") => true,
        Some("CUSTOM_COMMAND") => data["data"].is_string(),
        Some("SET_CREDENTIALS") => data["credentials"].is_string(),
        Some("LOAD_BY_ENTITY") => {
            data["entity"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty())
                && data.get("shuffle").is_none_or(Value::is_boolean)
                && data.get("loadOptions").is_none_or(Value::is_object)
        }
        _ => false,
    }
}

impl Session {
    async fn command(&self, ctx: &AppContext, data: &Value) -> Result<(), MediaResolveError> {
        let event = json!({"type":"command","senderId":ctx.sender_id(),"data":data});
        let (mut result, bytes) = self.dispatch_bytes(ctx, event).await?;
        if data["type"] == "LOAD_BY_ENTITY" {
            if let Some(playlist) = result.get_mut("playlist") {
                return ctx
                    .playback_controller()
                    .load_queue(ctx, self, playlist.take())
                    .await;
            }
            let resolved = media(ctx, result, None, bytes.map(inline_source), &self.0.origin)?;
            ctx.playback_controller().load(resolved).await;
        } else if result["accepted"] != true {
            return Err(MediaResolveError::invalid_request(
                "RECEIVER_REJECTED_REQUEST",
            ));
        }
        Ok(())
    }

    async fn dispatch(&self, ctx: &AppContext, event: Value) -> Result<Value, MediaResolveError> {
        Ok(self.dispatch_bytes(ctx, event).await?.0)
    }

    async fn dispatch_bytes(
        &self,
        ctx: &AppContext,
        event: Value,
    ) -> Result<(Value, Option<Vec<u8>>), MediaResolveError> {
        let (result, bytes) = self
            .0
            .call_bytes(ctx, event, None)
            .await
            .map_err(|_| MediaResolveError::internal("RECEIVER_SCRIPT_FAILED"))?;
        if let Some(error) = result.get("receiverError") {
            let mut failure = MediaResolveError::invalid_request("RECEIVER_REJECTED_REQUEST");
            failure.response = serde_json::from_value(error.clone()).ok();
            return Err(failure);
        }
        Ok((result, bytes))
    }
}

async fn apply(
    ctx: &AppContext,
    namespaces: &[String],
    senders: &std::collections::HashMap<String, AppContext>,
    response: Value,
    mut loads: std::collections::HashMap<usize, StreamSource>,
    origin: &str,
) -> Result<Value, MediaResolveError> {
    let player = ctx.playback_controller();
    if response["stopApplication"] == true {
        player.stop_application();
        return Ok(Value::Null);
    }
    if let Some(seconds) = response["maxInactivity"].as_f64() {
        player.set_inactivity_timeout(
            std::time::Duration::try_from_secs_f64(seconds).unwrap_or(std::time::Duration::MAX),
        );
    }
    if let Some(text) = response["statusText"].as_str() {
        player.set_application_state(display_text(Some(text)));
    }
    for (i, action) in response["actions"]
        .as_array()
        .into_iter()
        .flatten()
        .take(32)
        .enumerate()
    {
        let data = &action["data"];
        match action["type"].as_str() {
            Some("send") => {
                if let Some(ns) = action["namespace"]
                    .as_str()
                    .filter(|n| namespaces.iter().any(|ns| ns == n))
                {
                    if action["broadcast"] == true {
                        ctx.broadcast_custom(ns, data).await
                    } else if let Some(target) =
                        action["senderId"].as_str().and_then(|id| senders.get(id))
                    {
                        target.send_custom(ns, data).await
                    }
                }
            }
            Some("load") => {
                let media = media(ctx, data.clone(), None, loads.remove(&i), origin)?;
                if let Some(generation) = action["refill"].as_i64() {
                    player.resume_seek(generation, media).await;
                } else {
                    player.load(media).await;
                }
            }
            Some("information") => {
                if let Ok(mut info) =
                    serde_json::from_value::<vibecast_sdk::MediaInfo>(data.clone())
                {
                    if let Some(metadata) = &mut info.metadata {
                        metadata.title = display_text(metadata.title.as_deref());
                        metadata.subtitle = display_text(metadata.subtitle.as_deref());
                        metadata
                            .images
                            .retain(|image| worker::media_url(&image.url).is_some());
                    }
                    player
                        .set_media_information(info, action["broadcast"] == true)
                        .await;
                }
            }
            Some("metadata") => {
                if let Some(id) = action["contentId"].as_str() {
                    let metadata = MediaMetadata {
                        title: display_text(data["title"].as_str()),
                        subtitle: display_text(data["subtitle"].as_str()),
                        images: data["images"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|v| {
                                serde_json::from_value::<vibecast_sdk::MediaImage>(v.clone()).ok()
                            })
                            .filter(|image| worker::media_url(&image.url).is_some())
                            .collect(),
                        ..Default::default()
                    };
                    if metadata.title.is_some()
                        || metadata.subtitle.is_some()
                        || !metadata.images.is_empty()
                    {
                        player.update_metadata(id.to_owned(), metadata).await;
                    }
                }
            }
            Some("queue") => {
                if let (Some(id), Ok(operation)) = (
                    action["sessionId"].as_i64(),
                    serde_json::from_value(data.clone()),
                ) {
                    player.edit_queue(id, operation).await;
                }
            }
            Some("status") => {
                if let Ok(delivery) = serde_json::from_value(data.clone()) {
                    player.send_status(delivery).await;
                }
            }
            Some("error") => {
                if let (Some(target), Some(id), Ok(error)) = (
                    action["senderId"].as_str().and_then(|id| senders.get(id)),
                    action["requestId"].as_i64(),
                    serde_json::from_value::<vibecast_sdk::MediaErrorData>(data.clone()),
                ) {
                    let mut reply = json!(error);
                    reply["requestId"] = json!(id);
                    target
                        .send_custom(cast_receiver::namespace::MEDIA, reply)
                        .await;
                }
            }
            Some("play") => player.play().await,
            Some("pause") => player.pause().await,
            Some("stop") => player.stop().await,
            Some("tracks") => {
                if let Ok(update) = serde_json::from_value(data.clone()) {
                    player.update_tracks(update).await;
                }
            }
            Some("playWatchedBreak") => {
                if let Some(enabled) = data.as_bool() {
                    player.set_play_watched_break(enabled).await;
                }
            }
            Some("seek") => {
                if let Some(pos) = data.as_f64() {
                    if let Some(breaks) = action.get("breaks") {
                        let ids = serde_json::from_value(breaks.clone())
                            .map_err(|_| MediaResolveError::invalid_request("INVALID_BREAKS"))?;
                        player.seek_with_breaks(pos, ids).await;
                    } else {
                        player.seek(pos).await;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(response["result"].clone())
}

#[async_trait]
impl AppSession for Session {
    async fn network_request(
        &self,
        ctx: &AppContext,
        id: u64,
        resource: vibecast_sdk::NetworkResource,
        request: vibecast_sdk::NetworkRequest,
    ) -> Result<vibecast_sdk::NetworkRequest, MediaResolveError> {
        self.prepare_request(ctx, id, resource, request).await
    }

    async fn binary_response(
        &self,
        ctx: &AppContext,
        id: u64,
        resource: vibecast_sdk::NetworkResource,
        headers: &vibecast_sdk::HeaderMap,
        body: Vec<u8>,
    ) -> Result<Vec<u8>, MediaResolveError> {
        let event = json!({"type":"network","id":id,"resource":network::name(resource),"headers":network::headers(headers)});
        self.0
            .call_bytes(ctx, event, Some(body))
            .await
            .map_err(|_| network::invalid())?
            .1
            .ok_or_else(network::invalid)
    }

    async fn manifest_response(
        &self,
        ctx: &AppContext,
        id: u64,
        headers: &vibecast_sdk::HeaderMap,
        body: String,
    ) -> Result<String, MediaResolveError> {
        let response = self
            .dispatch(
                ctx,
                json!({"type":"network","id":id,
            "headers":network::headers(headers),"text":body}),
            )
            .await?;
        response
            .as_str()
            .map(str::to_owned)
            .ok_or_else(network::invalid)
    }

    async fn vast_creatives(&self, ctx: &AppContext, data: Value) {
        let _ = self
            .dispatch(ctx, json!({"type":"vastCreatives","data":data}))
            .await;
    }

    async fn on_break_clip_error(&self, ctx: &AppContext, error: vibecast_sdk::BreakClipError) {
        let code = match error {
            vibecast_sdk::BreakClipError::Resolution => "BREAK_CLIP_LOADING_ERROR",
            vibecast_sdk::BreakClipError::Playback => "MEDIA_UNKNOWN",
        };
        let _ = self
            .dispatch(ctx, json!({"type":"breakClipError","code":code}))
            .await;
    }

    async fn vast_tracking(&self, ctx: &AppContext, urls: Vec<String>) -> Vec<String> {
        self.dispatch(ctx, json!({"type":"vastTracking","urls":urls}))
            .await
            .ok()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }

    async fn resolve_break_clips(
        &self,
        ctx: &AppContext,
        br: Value,
        clips: Vec<Value>,
    ) -> Vec<Value> {
        let event = json!({"type":"resolveBreak", "br":br, "clips":clips});
        self.dispatch(ctx, event)
            .await
            .ok()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }

    async fn prepare_preload(
        &self,
        ctx: &AppContext,
        id: u64,
        r: &LoadRequest,
    ) -> Option<PlaybackMedia> {
        let (result,bytes)=self.dispatch_bytes(ctx,json!({"type":"PRELOAD","id":id,"data":load_data(r,"PRELOAD"),"contentId":r.media.content_id})).await.ok()?;
        media(
            ctx,
            result,
            Some(r),
            bytes.map(inline_source),
            &self.0.origin,
        )
        .ok()
    }

    async fn finish_preload(&self, ctx: &AppContext, id: u64, activate: bool) -> bool {
        self.dispatch(
            ctx,
            json!({"type":"finishPreload","id":id,"activate":activate}),
        )
        .await
        .is_ok_and(|r| r["matched"] == true)
    }

    async fn next_queue_items(
        &self,
        ctx: &AppContext,
        item_id: i64,
    ) -> Result<Vec<vibecast_sdk::QueueItem>, MediaResolveError> {
        let result = self
            .dispatch(ctx, json!({"type":"nextItems","itemId":item_id}))
            .await?;
        serde_json::from_value(result["items"].clone())
            .map_err(|_| MediaResolveError::invalid_request("INVALID_RECEIVER_MEDIA"))
    }

    async fn on_queue_items(
        &self,
        ctx: &AppContext,
        session_id: i64,
        items: &[vibecast_sdk::QueueItem],
    ) {
        // Keep individual jobs below the JS input budget even for large metadata.
        let mut start = 0;
        while start < items.len() {
            let mut end = (start + 16).min(items.len());
            loop {
                let event = json!({"type":"queueItems","id":session_id,"start":start,"last":end==items.len(),"items":&items[start..end]});
                match self.0.call(ctx, event).await {
                    Ok(_) => break,
                    Err(worker::Error::Limit) if end - start > 1 => end = start + (end - start) / 2,
                    Err(_) => return,
                }
            }
            start = end;
        }
    }

    fn string_namespaces(&self) -> &[String] {
        &self.0.string_namespaces
    }

    fn manages_queue(&self) -> bool {
        self.0.manages_queue
    }

    fn intercepts_media(&self) -> bool {
        true
    }

    async fn intercept_media(
        &self,
        ctx: &AppContext,
        sender: Option<&str>,
        data: Value,
    ) -> Result<Option<Value>, MediaResolveError> {
        Ok(self
            .intercept_media_with_breaks(ctx, sender, data)
            .await?
            .map(|(message, _)| message))
    }

    async fn intercept_media_with_breaks(
        &self,
        ctx: &AppContext,
        sender: Option<&str>,
        data: Value,
    ) -> Result<Option<(Value, Option<Vec<String>>)>, MediaResolveError> {
        let mut result = self
            .dispatch(ctx, json!({"type":"media","senderId":sender,"data":data}))
            .await?;
        let breaks = serde_json::from_value(result["breaks"].take())
            .map_err(|_| MediaResolveError::invalid_request("INVALID_BREAKS"))?;
        Ok(result
            .get_mut("message")
            .filter(|v| !v.is_null())
            .map(|message| (message.take(), breaks)))
    }

    async fn resolve_media(
        &self,
        ctx: &AppContext,
        r: &LoadRequest,
    ) -> Result<PlaybackMedia, MediaResolveError> {
        let data = load_data(r, "LOAD");
        self.resolve_sender_load(ctx, r, data).await
    }

    async fn resolve_sender_load(
        &self,
        ctx: &AppContext,
        r: &LoadRequest,
        mut data: Value,
    ) -> Result<PlaybackMedia, MediaResolveError> {
        // A queue starts with a LOAD for the selected item. Keep its original
        // media fields alongside the receiver's full queue context.
        if data["type"] == "QUEUE_LOAD" {
            let mut queue = json!({});
            for key in [
                "items",
                "startIndex",
                "startTime",
                "repeatMode",
                "shuffle",
                "id",
                "entity",
                "queueType",
                "name",
                "description",
                "containerMetadata",
            ] {
                if let Some(value) = data.as_object_mut().and_then(|obj| obj.remove(key)) {
                    queue[key] = value;
                }
            }
            data["queueData"] = queue;
            data["type"] = json!("LOAD");
        }
        let queue = &data["queueData"];
        if let Some(items) = queue["items"].as_array() {
            let index = queue["startIndex"].as_u64().unwrap_or_default() as usize;
            let item = items
                .get(index)
                .ok_or_else(|| MediaResolveError::invalid_request("INVALID_PARAMETER"))?;
            let media = item["media"].clone();
            data["media"] = media;
            if let Some(time) = r.current_time {
                data["currentTime"] = json!(time);
            }
            data["autoplay"] = json!(r.autoplay);
            if let Some(ids) = &r.active_track_ids {
                data["activeTrackIds"] = json!(ids);
            }
            if let Some(custom) = r
                .custom_data
                .as_ref()
                .filter(|_| data.get("customData").is_none())
            {
                data["customData"] = custom.clone();
            }
        }
        let (result,bytes) = self
            .dispatch_bytes(
                ctx,
                json!({"type":"LOAD","data":data,"contentId":r.media.content_id, "senderId":ctx.sender_id()}),
            )
            .await?;
        media(
            ctx,
            result,
            Some(r),
            bytes.map(inline_source),
            &self.0.origin,
        )
    }
    async fn on_sender_connected(&self, ctx: &AppContext, id: &str) {
        let _ = self
            .dispatch(
                ctx,
                json!({"type":"SENDER_CONNECTED","senderId":id,
                "userAgent":ctx.sender_user_agent().unwrap_or_default()}),
            )
            .await;
    }

    async fn on_sender_disconnected(&self, ctx: &AppContext, id: &str) {
        self.on_sender_disconnected_with_reason(ctx, id, vibecast_sdk::DisconnectReason::Unknown)
            .await;
    }

    async fn on_sender_disconnected_with_reason(
        &self,
        ctx: &AppContext,
        id: &str,
        reason: vibecast_sdk::DisconnectReason,
    ) {
        let _ = self
            .dispatch(
                ctx,
                json!({"type":"SENDER_DISCONNECTED","senderId":id,"reason":reason}),
            )
            .await;
    }

    async fn on_message(
        &self,
        ctx: &AppContext,
        namespace: &str,
        data: &Value,
    ) -> MessageDisposition {
        if namespace == COMMAND_AND_CONTROL {
            if ctx.sender_id().is_some() {
                let id = data["requestId"].as_i64().unwrap_or_default();
                let reply = if !valid_command(data) {
                    json!({"type":"ERROR","requestId":id,"code":"INVALID_REQUEST"})
                } else if let Err(error) = self.command(ctx, data).await {
                    let code = error
                        .response
                        .as_ref()
                        .and_then(|e| e.reason.as_deref())
                        .unwrap_or("APP_ERROR");
                    json!({"type":"ERROR","requestId":id,"code":code})
                } else {
                    json!({"type":"SUCCESS","requestId":id})
                };
                ctx.send_custom(namespace, reply).await;
            }
            return MessageDisposition::Handled;
        }
        let event = json!({
            "type":"message", "namespace":namespace, "data":data, "senderId":ctx.sender_id()
        });
        if self.dispatch(ctx, event).await.is_ok() {
            MessageDisposition::Handled
        } else {
            MessageDisposition::Unhandled
        }
    }

    async fn on_seek(&self, ctx: &AppContext, position: f64, refill: Option<i64>) {
        let _ = self
            .dispatch(
                ctx,
                json!({"type":"seek","position":position,"refill":refill,"presentation":ctx.presentation_id.as_deref()}),
            )
            .await;
    }

    async fn on_display_state(&self, ctx: &AppContext, display: vibecast_sdk::DisplayState) {
        let _ = self
            .dispatch(
                ctx,
                json!({"type":"display", "visible":display.visible(), "standby":display.standby}),
            )
            .await;
    }

    async fn on_system_volume(&self, ctx: &AppContext, level: f64, muted: bool) {
        let _ = self
            .dispatch(
                ctx,
                json!({"type":"SYSTEM_VOLUME_CHANGED","level":level,"muted":muted}),
            )
            .await;
    }

    async fn on_playback_update(&self, ctx: &AppContext, state: PlaybackState) {
        let raw_time = state.current_time;
        self.on_timeline_update(ctx, state, raw_time).await;
    }
    async fn on_timeline_update(&self, ctx: &AppContext, state: PlaybackState, raw_time: f64) {
        let data = json!({
            "rawCurrentTime":raw_time,
            "videoInfo":ctx.video_info,
            "videoQuality":ctx.video_quality,
            "currentTime":state.current_time,
            "duration":state.duration,
            "idleReason":state.idle_reason, "playerState":state.player_state
        });
        let _ = self
            .dispatch(
                ctx,
                json!({"type":"state","data":data,"metrics":ctx.metrics.as_deref(),
                    "presentation":ctx.presentation_id.as_deref()}),
            )
            .await;
    }
    async fn on_stop(&self, ctx: &AppContext) {
        // Leave time for cancellation inside the hub's bounded callback drain.
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            self.dispatch(ctx, json!({"type":"SHUTDOWN"})),
        )
        .await;
        self.0.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vibecast_sdk::{NoopSenderChannel, ReceiverContext};
    use wiremock::{matchers::path, Mock, MockServer, ResponseTemplate};

    fn context() -> AppContext {
        AppContext::new(
            "session",
            "transport",
            "ABCDEF01",
            reqwest::Client::new(),
            ReceiverContext::new("Test", "Test", "fixture", Default::default()),
            Arc::new(NoopSenderChannel),
        )
    }
    fn load(id: &str) -> LoadRequest {
        serde_json::from_value(
            json!({"requestId":1,"media":{"contentId":id},"currentTime":12.5,"autoplay":false}),
        )
        .unwrap()
    }
    async fn fixture(script: &str) -> (MockServer, Resolver) {
        page(&format!("<script>{script}</script>")).await
    }
    async fn page(html: &str) -> (MockServer, Resolver) {
        receiver_response(ResponseTemplate::new(200).set_body_string(html.to_owned())).await
    }
    async fn receiver_response(response: ResponseTemplate) -> (MockServer, Resolver) {
        let server = MockServer::start().await;
        Mock::given(path("/registry"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "app_id":"ABCDEF01","url":format!("{}/receiver",server.uri()),"uses_ipc":true
            })))
            .mount(&server)
            .await;
        Mock::given(path("/receiver"))
            .respond_with(response)
            .mount(&server)
            .await;
        let resolver = Resolver::loopback(server.address().port());
        (server, resolver)
    }

    #[tokio::test]
    async fn direct_media_requires_http_and_retains_sender_state() {
        let session = DirectSession;
        for bad in ["file:///etc/hosts", "javascript:void(0)", "not-a-url"] {
            assert!(session.resolve_media(&context(), &load(bad)).await.is_err());
        }
        let url = "https://example.com/audio.wav";
        let result = session.resolve_media(&context(), &load(url)).await.unwrap();
        assert_eq!(result.streams[0].source.as_url(), Some(url));
        assert_eq!(result.start_time, 12.5);
        assert!(!result.autoplay);
    }

    #[tokio::test]
    async fn preloads_retain_object_bytes_after_revocation() {
        let (_server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          const source=new Uint8Array([0,255,1,0]);
          const url=URL.createObjectURL(new Blob([source.subarray(1,3)],{type:"audio/wav"}));
          source.fill(0);
          c.getPlayerManager().setMessageInterceptor("PRELOAD",r=>{
            r.media.contentUrl=url;
            return r;
          });
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            URL.revokeObjectURL(url);
            if (await fetch(url).then(()=>true,()=>false)) throw Error("still readable");
            r.media.contentUrl="https://example.test/ok";
            return r;
          });
          c.start();
        "#,
        )
        .await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        let ctx = context();
        let request = load("recording");
        let media = app
            .session
            .prepare_preload(&ctx, 1, &request)
            .await
            .unwrap();
        assert!(app.session.finish_preload(&ctx, 1, false).await);
        app.session.resolve_media(&ctx, &request).await.unwrap();
        assert!(app
            .session
            .prepare_preload(&ctx, 2, &request)
            .await
            .is_none());
        assert_eq!(media.streams[0].content_type, "audio/wav");
        let vibecast_sdk::StreamSource::InlineMedia(body) = &media.streams[0].source else {
            panic!("missing body")
        };
        assert_eq!(body.0.as_ref(), &[255, 1]);
    }

    #[tokio::test]
    async fn receiver_track_managers_filter_by_kind_and_reject_invalid_edits() {
        let (_server, resolver) = fixture(
            r#"
          const f=cast.framework, c=f.CastReceiverContext.getInstance();
          const p=c.getPlayerManager(), a=p.getAudioTracksManager(), t=p.getTextTracksManager();
          p.setMessageInterceptor("MEDIA_STATUS", entry=>{
            let errors=0;
            for (const invalid of [()=>new f.AudioTracksManager(),()=>new f.TextTracksManager(),
                ()=>a.setActiveById(3),()=>t.setActiveByIds([3,4]),()=>t.getTrackById(2),
                ()=>t.setActiveByLanguage("es"),()=>t.setActiveByLanguage("sv-FI"),
                ()=>t.addTracks([a.getActiveTrack()])]) {
              try { invalid(); } catch { errors++; }
            }
            a.setActiveByLanguage("EN");
            t.setActiveByIds([4]);
            entry.customData = [errors, a.getActiveId(), t.getActiveTracks()[0].isInband,
              a.getTracksByLanguage("en").map(t=>t.trackId), t.getTracks().length,
              t.getTracksByLanguage("sv")[0].trackId, t.getTracksByLanguage("en-US")[0].trackId];
            return entry;
          });
          c.start();
        "#,
        )
        .await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        let ctx = context();
        app.session
            .resolve_media(&ctx, &load("https://example.test/item"))
            .await
            .unwrap();
        let status = json!({"type":"MEDIA_STATUS","status":[{
            "mediaSessionId":1,"currentItemId":1,"playerState":"PLAYING","activeTrackIds":[2,3],
            "media":{"tracks":[{"type":"AUDIO","trackId":5,"language":"en-GB"},
                {"type":"AUDIO","trackId":1,"language":"en"},
                {"type":"AUDIO","trackId":2,"language":"en","roles":["commentary"]},
                {"type":"TEXT","trackId":3,"language":"sv-SE"},
                {"type":"TEXT","trackId":4,"language":"en"}]}
        }]});
        let result = app
            .session
            .intercept_media(&ctx, None, status)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            result["status"][0]["customData"],
            json!([8, 1, true, [1, 2, 5], 2, 3, 4])
        );
    }

    #[tokio::test]
    async fn commands_enforce_only_when_enabled_and_track_player_limits() {
        let (_server,resolver) = fixture(r#"
          const f=cast.framework, c=f.CastReceiverContext.getInstance();
          const p=c.getPlayerManager(), cmd=f.messages.Command;
          c.start({enforceSupportedCommands:true});
          if (p.getSupportedMediaCommands() !== 12303) throw Error();
          p.setSupportedMediaCommands(cmd.PAUSE|cmd.STREAM_MUTE|cmd.QUEUE_PREV|cmd.PLAYBACK_RATE,false);
        "#).await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        let ctx = context();
        let status = json!({"type":"MEDIA_STATUS","status":[{"mediaSessionId":1,"supportedMediaCommands":15}]});
        let out = app
            .session
            .intercept_media(&ctx, None, status)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(out["status"][0]["supportedMediaCommands"], 9);
        for request in [
            json!({"type":"SEEK"}),
            json!({"type":"QUEUE_NEXT"}),
            json!({"type":"QUEUE_UPDATE","jump":1}),
            json!({"type":"SET_VOLUME","volume":{"muted":true,"level":0.5}}),
        ] {
            let error = app
                .session
                .intercept_media(&ctx, Some("sender"), request)
                .await
                .unwrap_err();
            assert_eq!(
                error.response.unwrap().reason.as_deref(),
                Some("NOT_SUPPORTED")
            );
        }
        for request in [
            json!({"type":"GET_STATUS"}),
            json!({"type":"PLAY"}),
            json!({"type":"STOP"}),
            json!({"type":"QUEUE_PREV"}),
            json!({"type":"SET_VOLUME","volume":{"muted":false}}),
        ] {
            assert!(app
                .session
                .intercept_media(&ctx, Some("sender"), request)
                .await
                .unwrap()
                .is_some());
        }
        let (_server, resolver) = fixture(
            "cast.framework.CastReceiverContext.getInstance().start({supportedCommands:0});",
        )
        .await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        let seek = json!({"type":"SEEK","requestId":1,"receiverError":"unrelated"});
        let out = app
            .session
            .intercept_media(&ctx, Some("sender"), seek)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(out["type"], "SEEK");
    }

    #[tokio::test]
    async fn break_skip_availability_changes_independently_of_the_static_commands() {
        let (_server, resolver) = fixture(
            r#"
          const f=cast.framework, c=f.CastReceiverContext.getInstance();
          c.start({enforceSupportedCommands:true,supportedCommands:f.messages.Command.PAUSE});
        "#,
        )
        .await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        let ctx = context();
        for skip in [0, 512, 0] {
            let status = json!({"type":"MEDIA_STATUS","status":[{
                "mediaSessionId":1,"supportedMediaCommands":3 | skip
            }]});
            let out = app
                .session
                .intercept_media(&ctx, None, status)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(out["status"][0]["supportedMediaCommands"], 1 | skip);
            let request = json!({"type":"SKIP_AD","mediaSessionId":1,"requestId":7});
            let reply = app
                .session
                .intercept_media(&ctx, Some("sender"), request)
                .await;
            if skip == 0 {
                assert_eq!(
                    reply.unwrap_err().response.unwrap().reason.as_deref(),
                    Some("NOT_SUPPORTED")
                );
            } else {
                assert_eq!(reply.unwrap().unwrap()["type"], "SKIP_AD");
            }
        }
    }

    #[tokio::test]
    async fn receiver_actions_respect_policy_and_report_only_public_failures() {
        let (_server, resolver) = fixture(
            r#"
          const f=cast.framework, c=f.CastReceiverContext.getInstance();
          const p=c.getPlayerManager(), m=f.messages;
          p.setMessageInterceptor("USER_ACTION", async request => {
            if (request.clear) throw Error("private diagnostic");
            const error = new m.ErrorData("BAD_REQUEST");
            error.reason = "NOT_AUTHORIZED";
            throw error;
          });
          c.start({enforceSupportedCommands:true,
            supportedCommands:m.Command.LIKE|m.Command.PAUSE|m.Command.SEEK});
        "#,
        )
        .await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        assert_eq!(app.namespaces, [COMMAND_AND_CONTROL]);
        let ctx = context();
        let status = json!({"type":"MEDIA_STATUS","status":[{"mediaSessionId":1,"supportedMediaCommands":1}]});
        let out = app
            .session
            .intercept_media(&ctx, None, status)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(out["status"][0]["supportedMediaCommands"], 16385);
        for (action, clear, reason) in [
            ("DISLIKE", json!(false), "NOT_SUPPORTED"),
            ("PAUSE", json!(false), "INVALID_REQUEST"),
            ("LIKE", json!("false"), "INVALID_REQUEST"),
            ("LIKE", json!(false), "NOT_AUTHORIZED"),
            ("LIKE", json!(true), "APP_ERROR"),
        ] {
            let request =
                json!({"type":"USER_ACTION","requestId":1,"userAction":action,"clear":clear});
            let error = app
                .session
                .intercept_media(&ctx, Some("sender"), request)
                .await
                .unwrap_err();
            assert_eq!(error.response.unwrap().reason.as_deref(), Some(reason));
        }
    }

    struct Replies(&'static str, tokio::sync::mpsc::UnboundedSender<Value>);
    #[async_trait]
    impl vibecast_sdk::SenderChannel for Replies {
        fn sender_id(&self) -> Option<&str> {
            Some(self.0)
        }
        fn sender_user_agent(&self) -> Option<&str> {
            Some(if self.0 == "first" {
                "first/1"
            } else {
                "second/1"
            })
        }
        async fn send_custom(&self, _: &str, data: Value) {
            self.1.send(json!([self.0, data])).unwrap();
        }
        async fn broadcast_custom(&self, _: &str, _: Value) {
            panic!("unexpected broadcast")
        }
    }

    #[tokio::test]
    async fn command_credentials_expire_on_disconnect_and_scripts_cannot_send_replies() {
        let (_server, resolver) = fixture(
            r#"
          const c = cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD", request => {
            c.sendCustomMessage("urn:x-cast:com.google.cast.cac","first",{type:"forged"});
            if (Boolean(request.credentials) !== (request.media.entity === "member")) throw Error();
            request.media.contentUrl = "https://cdn.example/media";
            return request;
          });
          c.start();
        "#,
        )
        .await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        assert_eq!(app.namespaces, [COMMAND_AND_CONTROL]);
        let (tx, mut replies) = tokio::sync::mpsc::unbounded_channel();
        let ctx = AppContext::new(
            "session",
            "transport",
            "ABCDEF01",
            reqwest::Client::new(),
            context().receiver.clone(),
            Arc::new(Replies("first", tx)),
        );
        app.session.on_sender_connected(&ctx, "first").await;
        for (i, mut request) in [
            json!({"type":"SET_CREDENTIALS","credentials":"fixture"}),
            json!({"type":"LOAD_BY_ENTITY","entity":"member"}),
            json!({"type":"LOAD_BY_ENTITY","entity":"guest"}),
        ]
        .into_iter()
        .enumerate()
        {
            if i == 2 {
                app.session.on_sender_disconnected(&ctx, "first").await;
                app.session.on_sender_connected(&ctx, "first").await;
            }
            request["requestId"] = json!(i + 1);
            app.session
                .on_message(&ctx, COMMAND_AND_CONTROL, &request)
                .await;
            assert_eq!(
                replies.try_recv().unwrap(),
                json!(["first",{"type":"SUCCESS","requestId":i+1}])
            );
            assert!(replies.try_recv().is_err());
        }
    }

    #[tokio::test]
    async fn receiver_cannot_register_a_custom_command_channel() {
        let (_server, resolver) = fixture(
            r#"
          const c = cast.framework.CastReceiverContext.getInstance();
          c.addCustomMessageListener("urn:x-cast:com.google.cast.cac", () => {});
          c.start();
        "#,
        )
        .await;
        assert!(resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .is_err());
    }

    #[tokio::test]
    async fn receiver_interceptor_can_resolve_an_entity_without_a_stream_url() {
        let (_server, resolver) = fixture(
            r#"
            const c=cast.framework.CastReceiverContext.getInstance();
            c.getPlayerManager().setMessageInterceptor("LOAD", r=>{
              if (r.media.entity !== "example:episode:7" || r.media.contentUrl) throw Error();
              r.media.contentUrl = "https://cdn.example/episode.mp4";
              return r;
            });
            c.start();
        "#,
        )
        .await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        let request: LoadRequest = serde_json::from_value(json!({
            "requestId":7, "media":{"entity":"example:episode:7"}
        }))
        .unwrap();
        assert!(DirectSession
            .resolve_media(&context(), &request)
            .await
            .is_err());
        let media = app
            .session
            .resolve_media(&context(), &request)
            .await
            .unwrap();
        assert_eq!(
            media.streams[0].source.as_url(),
            Some("https://cdn.example/episode.mp4")
        );
    }

    #[test]
    fn intercepted_media_preserves_sender_fields_and_ignores_url_titles() {
        let mut original = load("item");
        original.media.metadata = Some(MediaMetadata {
            title: Some("Sender title".into()),
            subtitle: Some("Sender subtitle".into()),
            ..Default::default()
        });
        let mut resolved = load("https://media.example/stream");
        resolved.media.metadata = Some(MediaMetadata {
            title: Some(" https://media.example/stream ".into()),
            subtitle: Some(" Receiver subtitle ".into()),
            ..Default::default()
        });
        let result = playback(&context(), resolved, Some(&original), None).unwrap();
        assert_eq!(result.title.as_deref(), Some("Sender title"));
        assert_eq!(result.subtitle.as_deref(), Some("Receiver subtitle"));
    }

    #[tokio::test]
    async fn receiver_sessions_do_not_share_globals_and_fetch_at_load_time() {
        let (server, resolver) = fixture(
            r#"
            const c=cast.framework.CastReceiverContext.getInstance();
            let count=0;
            c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
              await new Promise(resolve => setTimeout(resolve, 5));
              const data=await (await fetch("/catalog")).json();
              r.media.contentUrl=data.base+(++count);
              return r;
            });
            if (!(self instanceof Window) || !(window instanceof EventTarget)) throw Error("window");
            let calls = 0;
            addEventListener("probe", e => {
              if (e.target !== window || e.isTrusted) throw Error("event");
              calls++;
            }, {once:true});
            window.dispatchEvent(new Event("probe"));
            dispatchEvent(new Event("probe"));
            if (calls !== 1) throw Error("listener");
            window.addEventListener("load", () => c.start());
        "#,
        )
        .await;
        Mock::given(path("/catalog"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"base":"https://cdn.example/"})),
            )
            .expect(3)
            .mount(&server)
            .await;
        for limit in [2, 1] {
            let session = resolver
                .prepare("ABCDEF01", &Default::default())
                .await
                .unwrap()
                .session;
            for n in 1..=limit {
                let r = session
                    .resolve_media(&context(), &load("logical"))
                    .await
                    .unwrap();
                assert_eq!(r.content_id.as_deref(), Some("logical"));
                assert_eq!(
                    r.streams[0].source.as_url().unwrap(),
                    format!("https://cdn.example/{n}")
                );
            }
        }
    }

    #[tokio::test]
    async fn service_worker_waits_for_installation_and_limits_registration_scope() {
        let (server,resolver) = fixture(r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            const sw = navigator.serviceWorker;
            for (const [url,scope,name] of [
              ["https://other.invalid/app.js","/","SecurityError"],
              ["/tasks/app.js","/","SecurityError"],
              ["/tasks/bad.js","/tasks/","TypeError"],
              ["/tasks/crash.js","/tasks/","TypeError"],
            ]) {
              try { await sw.register(url,{scope}); throw Error("registered"); }
              catch (e) { if (e.name !== name) throw e; }
            }
            const watch = reg => new Promise(resolve=>{
              const worker = reg.installing;
              const states = [worker.state];
              worker.onstatechange = ()=>{
                states.push(worker.state);
                if (["activated","redundant"].includes(worker.state)) resolve(states.join());
              };
            });
            const bad = await sw.register("/tasks/reject.js");
            if (await watch(bad) !== "installing,redundant" || await sw.getRegistration("/tasks/"))
              throw Error("rejection");
            const reg = await sw.register("/tasks/app.js");
            if (await watch(reg) !== "installing,installed,activating,activated") throw Error("states");
            if (await sw.getRegistration("/tasks/item") !== reg || await sw.getRegistration("/other"))
              throw Error("scope");
            const active = reg.active;
            const update = await sw.register("/tasks/replacement.js");
            if (await watch(update) !== "installing,redundant" || reg !== update ||
                update.active !== active || active.state !== "activated") throw Error("rollback");
            const url = URL.createObjectURL(new Blob([
              "const h = new MediaSource().handle; postMessage(h,[h]);"
            ],{type:"text/javascript"}));
            const owner = new Worker(url);
            URL.revokeObjectURL(url);
            const handle = await new Promise(resolve=>owner.onmessage=e=>resolve(e.data));
            const rejected = new Promise(resolve=>sw.onmessage=e=>resolve(e.data));
            active.postMessage({nested:[handle]},[handle]);
            try { owner.postMessage(handle,[handle]); throw Error("not detached"); }
            catch (e) { if (e.name !== "DataCloneError") throw e; }
            if (await rejected !== "rejected") throw Error("handle escaped");
            owner.terminate();
            const response = new Promise(resolve=>sw.onmessage=resolve);
            active.postMessage({n:5});
            const e = await response;
            if (e.source !== active || e.origin !== location.origin) throw Error("source");
            if (!await reg.unregister() || await reg.unregister() || active.state !== "redundant")
              throw Error("cleanup");
            r.media.contentUrl="https://cdn.example/"+e.data;
            return r;
          });
          c.start();
        "#).await;
        for (route, mime, body) in [
            ("/tasks/bad.js", "text/plain", "onmessage=()=>{}"),
            ("/tasks/crash.js", "text/javascript", "throw Error()"),
            (
                "/tasks/replacement.js",
                "text/javascript",
                "oninstall=e=>e.waitUntil(Promise.reject(Error()))",
            ),
            (
                "/tasks/reject.js",
                "application/javascript",
                "oninstall=e=>e.waitUntil(Promise.reject(Error()))",
            ),
            (
                "/tasks/app.js",
                "text/javascript",
                r#"
              if (!(self instanceof ServiceWorkerGlobalScope) || typeof MediaSource !== "undefined")
                throw Error("scope");
              let count = 0;
              const later = () => new Promise(resolve=>setTimeout(()=>{count++;resolve();},15));
              oninstall = e=>e.waitUntil(later());
              onactivate = e=>e.waitUntil(later());
              onmessageerror = e=>e.source.postMessage(e.data === null ? "rejected" : "leaked");
              onmessage = e=>e.source.postMessage(e.data.n+count);
            "#,
            ),
        ] {
            Mock::given(path(route))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("content-type", mime)
                        .set_body_bytes(body),
                )
                .expect(1)
                .mount(&server)
                .await;
        }
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        let result = session
            .resolve_media(&context(), &load("logical"))
            .await
            .unwrap();
        assert_eq!(
            result.streams[0].source.as_url().unwrap(),
            "https://cdn.example/7"
        );
    }

    #[tokio::test]
    async fn shared_worker_ports_queue_transfers_and_share_only_matching_realms() {
        let (server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            const first = new SharedWorker("shared.js","cast").port;
            const second = new SharedWorker("shared.js",{name:"cast"}).port;
            const other = new SharedWorker("shared.js","other").port;
            const bytes = new Uint8Array([5]);
            first.postMessage(bytes,[bytes.buffer]);
            if (bytes.length || !(first instanceof MessagePort)) throw Error("transfer");
            const reply = port=>new Promise(resolve=>port.onmessage=e=>resolve(e.data));
            const b = reply(second), c = reply(other);
            second.postMessage(new Uint8Array([5]));
            other.postMessage(new Uint8Array([5]));
            const response = await b;
            if (!(response instanceof Uint8Array) || (await c)[0] !== 6) throw Error("isolation");
            const a = new Promise(resolve=>first.addEventListener("message",e=>resolve(e.data)));
            first.start();
            if ((await a)[0] !== 6) throw Error("queue");
            first.close();
            first.postMessage("closed");
            r.media.contentUrl="https://cdn.example/"+response[0];
            return r;
          });
          c.start();
        "#,
        )
        .await;
        Mock::given(path("/shared.js"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"
              if (!(self instanceof SharedWorkerGlobalScope) || typeof MediaSource !== "undefined" ||
                  typeof MediaSourceHandle !== "undefined") throw Error("wrong realm");
              let count = 0;
              onconnect = e => {
                const port = e.ports[0], index = ++count;
                port.onmessage = ({data})=>{
                  if (!(data instanceof Uint8Array)) throw Error("type");
                  data[0] += index;
                  port.postMessage(data,[data.buffer]);
                };
              };
            "#))
            .expect(2)
            .mount(&server)
            .await;
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        let result = session
            .resolve_media(&context(), &load("logical"))
            .await
            .unwrap();
        assert_eq!(
            result.streams[0].source.as_url().unwrap(),
            "https://cdn.example/7"
        );
    }

    #[tokio::test]
    async fn dedicated_worker_imports_fetches_and_transfers_across_isolated_globals() {
        let (server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          const hidden = 42;
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            const worker = new Worker("tasks/main.js",{name:"media"});
            const bytes = new Uint8Array([5,6]);
            const result = new Promise((resolve,reject)=>{
              worker.onmessage = e => resolve(e.data);
              worker.onerror = reject;
            });
            worker.postMessage({bytes}, [bytes.buffer]);
            if (bytes.length) throw Error("not transferred");
            const received = await result;
            if (!(received instanceof Uint8Array) || received[0] !== 11 ||
                typeof fromWorker !== "undefined") throw Error("realm");
            worker.terminate();
            r.media.contentUrl="https://cdn.example/"+received[1];
            return r;
          });
          c.start();
        "#,
        )
        .await;
        for (route, body) in [
            (
                "/tasks/main.js",
                r#"
              if (typeof document !== "undefined" || typeof hidden !== "undefined" ||
                  !(self instanceof DedicatedWorkerGlobalScope) || name !== "media")
                throw Error("global");
              importScripts("helper.js");
              onmessage = async e => {
                const {bytes} = e.data;
                if (!(bytes instanceof Uint8Array)) throw Error("view");
                bytes[0] += fromWorker;
                bytes[1] = Number(await (await fetch("value")).text());
                postMessage(bytes,{transfer:[bytes.buffer]});
              };
            "#,
            ),
            ("/tasks/helper.js", "const fromWorker = 6;"),
            ("/tasks/value", "7"),
        ] {
            Mock::given(path(route))
                .respond_with(ResponseTemplate::new(200).set_body_string(body))
                .expect(1)
                .mount(&server)
                .await;
        }
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        let result = session
            .resolve_media(&context(), &load("logical"))
            .await
            .unwrap();
        assert_eq!(
            result.streams[0].source.as_url().unwrap(),
            "https://cdn.example/7"
        );
    }

    #[tokio::test]
    async fn worker_scripts_reuse_only_fresh_responses_within_one_document() {
        let (server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            const launch = name=>new Promise((resolve,reject)=>{
              const w=new Worker("main.js",{name});
              w.onerror=reject;
              w.onmessage=e=>{w.terminate();resolve(e.data);};
            });
            r.media.contentUrl="https://cdn.example/"+(await launch("a"))+(await launch("b"));
            return r;
          });
          c.start();
        "#,
        )
        .await;
        for (file, policy, body, hits) in [
            (
                "main.js",
                "private, max-age=60",
                r#"
              let count=0;
              importScripts("fresh.js","fresh.js","expired.js","private.js","check.js");
              importScripts("vary.js","cookie.js","aged.js");
              postMessage(name+count);
            "#,
                2,
            ),
            ("fresh.js", "max-age=60", "count++;", 2),
            ("expired.js", "max-age=0", "count++;", 4),
            ("private.js", "no-store, max-age=60", "count++;", 4),
            ("check.js", "no-cache, max-age=60", "count++;", 4),
        ] {
            Mock::given(path(format!("/{file}")))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("cache-control", policy)
                        .set_body_string(body),
                )
                .expect(hits)
                .mount(&server)
                .await;
        }
        for (file, header, value) in [
            ("vary.js", "vary", "User-Agent"),
            ("cookie.js", "set-cookie", "item=value"),
            ("aged.js", "age", "65"),
        ] {
            Mock::given(path(format!("/{file}")))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("cache-control", "max-age=60")
                        .insert_header(header, value)
                        .set_body_string("count++;"),
                )
                .expect(4)
                .mount(&server)
                .await;
        }
        for _ in 0..2 {
            let session = resolver
                .prepare("ABCDEF01", &Default::default())
                .await
                .unwrap()
                .session;
            let result = session
                .resolve_media(&context(), &load("logical"))
                .await
                .unwrap();
            assert_eq!(
                result.streams[0].source.as_url().unwrap(),
                "https://cdn.example/a8b8"
            );
        }
    }

    #[tokio::test]
    async fn dedicated_worker_termination_cancels_pending_delivery_and_isolates_requests() {
        let (server,resolver) = fixture(r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            try { new Worker("https://other.invalid/main.js"); throw Error(); }
            catch(e) { if(e.name !== "SecurityError") throw e; }
            // Cancellation before the first task must return the reservation,
            // even after a synchronous transferable message.
            for(let i=0;i<16;i++){
              const cancelled=new Worker("never.js");
              const data=new Uint8Array([42]);
              cancelled.postMessage(data,[data.buffer]);
              if (data.byteLength) throw Error("not transferred");
              cancelled.terminate();
              cancelled.terminate();
            }
            for(let i=0;i<9;i++){
              const failed=new Worker("missing.js");
              await new Promise((resolve,reject)=>{
                failed.onmessage=reject;
                failed.onerror=resolve;
              });
            }
            let extra = 0;
            const launch = name=>new Promise((resolve,reject)=>{
              const w = new Worker("task.js",{name});
              w.onerror = reject;
              w.onmessage = e=>{
                if(e.data === "extra") extra++;
                w.terminate();
                resolve(e.data);
              };
            });
            const values = await Promise.all([launch("a"),launch("b"),fetch("c").then(r=>r.text())]);
            if (extra) throw Error("cancelled message");
            r.media.contentUrl="https://cdn.example/"+values.join("");
            return r;
          });
          c.start();
        "#).await;
        Mock::given(path("/missing.js"))
            .respond_with(ResponseTemplate::new(404))
            .expect(9)
            .mount(&server)
            .await;
        Mock::given(path("/never.js"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(path("/task.js"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"
          fetch(name).then(r=>r.text()).then(value=>{
            postMessage(value);
            if (name === "b") close();
            postMessage("extra");
          });
        "#,
            ))
            .expect(2)
            .mount(&server)
            .await;
        for key in ["a", "b", "c"] {
            Mock::given(path(format!("/{key}")))
                .respond_with(ResponseTemplate::new(200).set_body_string(key))
                .expect(1)
                .mount(&server)
                .await;
        }
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        let result = session
            .resolve_media(&context(), &load("logical"))
            .await
            .unwrap();
        assert_eq!(
            result.streams[0].source.as_url().unwrap(),
            "https://cdn.example/abc"
        );
    }

    #[tokio::test]
    async fn encrypted_webm_reports_the_track_key_id_once_after_split_initialization() {
        let (_server, resolver) = fixture(r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            const el=document.createElement("video"), source=new MediaSource(), events=[];
            const opened=new Promise(resolve=>source.onsourceopen=resolve);
            el.src=URL.createObjectURL(source);
            await opened;
            el.onencrypted=e=>events.push(e.initDataType+"-"+new Uint8Array(e.initData).join("."));
            const buffer=source.addSourceBuffer('video/webm; codecs="vp9"');
            // EBML, unknown-length Segment, Info and one protected VP9 TrackEntry.
            const hex="1a45dfa39f4286810142f7810142f2810442f381084282847765626d4287810442858102"+
              "18538067ff1549a9668f2ad7b1830f42404d808178574181781654ae6be5aee3d7810173c581018381018685565f565039"+
              "63a28c01010002010a0301080401016d80b06240ad50318100503281015033810150359e47e18105"+
              "47e290000102030405060708090a0b0c0d0e0f47e78447e88101e08eb081a0ba815a54b081a054ba815a";
            const bytes=Uint8Array.from(hex.match(/../g),b=>parseInt(b,16));
            for(const part of [bytes.slice(0,-1),bytes.slice(-1)]) {
              if(events.length) throw Error("premature key id");
              await new Promise((resolve,reject)=>{
                buffer.onupdateend=resolve;
                buffer.onerror=reject;
                buffer.appendBuffer(part);
              });
            }
            r.media.contentUrl="https://cdn.example/"+events.join("/");
            return r;
          });
          c.start();
        "#).await;
        let player = vibecast_sdk::PlayerCapabilities {
            video_codecs: vec!["vp9".into()],
            ..Default::default()
        };
        let session = resolver.prepare("ABCDEF01", &player).await.unwrap().session;
        let resolved = session
            .resolve_media(&context(), &load("id"))
            .await
            .unwrap();
        assert_eq!(
            resolved.streams[0].source.as_url().unwrap(),
            "https://cdn.example/webm-0.1.2.3.4.5.6.7.8.9.10.11.12.13.14.15"
        );
    }

    #[tokio::test]
    async fn mse_events_allow_microtask_checkpoints_between_tasks() {
        let (_server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            const el=new Audio(), source=new MediaSource(), order=[];
            const opened=new Promise(resolve=>source.onsourceopen=resolve);
            el.src=URL.createObjectURL(source);
            await opened;
            const buffer=source.addSourceBuffer("audio/aac");
            const ended=new Promise(resolve=>buffer.onupdateend=()=>{
              order.push("end");
              resolve();
            });
            buffer.onupdatestart=()=>order.push("start");
            buffer.onupdate=()=>{
              order.push("update");
              Promise.resolve().then(()=>Promise.resolve().then(()=>order.push("checkpoint")));
            };
            buffer.appendBuffer(new Uint8Array([0xff,0xf1,0x4c,0x40,1,0x7f,0xfc,1,0x18,0x20,7]));
            await Promise.resolve();
            order.push("caller");
            await ended;
            r.media.contentUrl="https://cdn.example/"+order.join("-");
            return r;
          });
          c.start();
        "#,
        )
        .await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        let media = app
            .session
            .resolve_media(&context(), &load("logical"))
            .await
            .unwrap();
        assert_eq!(
            media.streams[0].source.as_url().unwrap(),
            "https://cdn.example/caller-start-update-checkpoint-end"
        );
    }

    #[tokio::test]
    async fn mse_reports_follow_their_attachment_across_other_loads_and_detach() {
        use vibecast_sdk::{PlaybackController, PlayerState};
        let (_server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          const audio=[new Audio(),new Audio()], events=[];
          c.addCustomMessageListener("urn:x-cast:test.media",async e=>{
            if (e.data==="detach") return audio[0].removeAttribute("src");
            for (const [i,el] of audio.entries()) {
              const source=new MediaSource();
              const opened=new Promise(resolve=>source.onsourceopen=resolve);
              el.src=URL.createObjectURL(source);
              await opened;
              const buffer=source.addSourceBuffer("audio/aac");
              const appended=new Promise(resolve=>buffer.onupdateend=resolve);
              // AAC-LC silence, mono at 48 kHz.
              buffer.appendBuffer(new Uint8Array([0xff,0xf1,0x4c,0x40,1,0x7f,0xfc,1,0x18,0x20,7]));
              await appended;
              source.endOfStream();
              for (const name of ["playing","seeking","seeked","ended"])
                el.addEventListener(name,()=>events.push(i+name));
              await el.play();
            }
          });
          c.getPlayerManager().setMessageInterceptor("LOAD",r=>{
            if (audio[1].currentTime!==0.02 || events.join()!=="0playing,1playing,0seeking,0seeked,1ended") throw Error(events);
            r.media.contentUrl="https://cdn.example/ok";
            return r;
          });
          c.start();
        "#,
        )
        .await;
        struct Player(tokio::sync::mpsc::UnboundedSender<Arc<str>>);
        #[async_trait]
        impl PlaybackController for Player {
            async fn load(&self, media: PlaybackMedia) {
                let StreamSource::Files(files) = &media.streams[0].source else {
                    panic!("expected local presentation")
                };
                self.0
                    .send(files.0.presentation_id().unwrap().into())
                    .unwrap();
            }
            async fn play(&self) {}
            async fn pause(&self) {}
            async fn stop(&self) {}
            async fn seek(&self, _: f64) {}
        }
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let session = app.session;
        let mut first = context().with_playback_controller(Arc::new(Player(tx)));
        session
            .on_message(&first, &app.namespaces[0], &json!("start"))
            .await;
        let mut second = first.clone();
        first.presentation_id = Some(rx.try_recv().unwrap());
        second.presentation_id = Some(rx.try_recv().unwrap());
        assert_ne!(first.presentation_id, second.presentation_id);
        let playing = PlaybackState {
            player_state: PlayerState::Playing,
            current_time: 0.01,
            duration: None,
            idle_reason: None,
        };
        session.on_playback_update(&first, playing.clone()).await;
        session.on_playback_update(&second, playing.clone()).await;
        session.on_seek(&first, 0.01, None).await;
        session.on_playback_update(&first, playing.clone()).await;
        session
            .on_message(&first, &app.namespaces[0], &json!("detach"))
            .await;
        session.on_playback_update(&second, playing.clone()).await;
        let finished = PlaybackState {
            player_state: PlayerState::Idle,
            idle_reason: Some(vibecast_sdk::IdleReason::Finished),
            ..playing
        };
        session.on_playback_update(&first, finished.clone()).await;
        session
            .on_playback_update(
                &second,
                PlaybackState {
                    current_time: 0.02,
                    ..finished
                },
            )
            .await;
        session
            .resolve_media(&second, &load("verify"))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn mse_reclaims_abandoned_presentations_but_preserves_live_attachments() {
        let (_server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          async function attach() {
            const video=document.createElement("video"), source=new MediaSource();
            const opened=new Promise(resolve=>source.onsourceopen=resolve);
            video.src=URL.createObjectURL(source);
            URL.revokeObjectURL(video.src);
            await opened;
            const buffer=source.addSourceBuffer("audio/mp4");
            return {video,source,buffer};
          }
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            const held=[];
            for(let i=0;i<64;i++) held.push(await attach());
            try { await attach(); throw Error("missing quota"); }
            catch(e) { if(e.name!=="QuotaExceededError") throw e; }
            const videoType='video/mp4; codecs="avc1.42c01e"';
            try { held[0].source.addSourceBuffer(videoType); throw Error("missing buffer quota"); }
            catch(e) { if(e.name!=="QuotaExceededError") throw e; }
            held[1].source.removeSourceBuffer(held[1].buffer);
            held[0].source.addSourceBuffer(videoType);
            held.length=1;
            for(let i=0;i<128;i++) await attach();
            const {video,buffer}=held[0];
            await new Promise((resolve,reject)=>{
              buffer.onupdate=resolve;
              buffer.onerror=reject;
              buffer.appendBuffer(new Uint8Array([0,0,0,24]));
            });
            if (video.error || !video.currentSrc) throw Error("lost live source");
            video.removeAttribute("src");
            r.media.contentUrl="https://cdn.example/ok";
            return r;
          });
          c.start();
        "#,
        )
        .await;
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        let result = session
            .resolve_media(&context(), &load("logical"))
            .await
            .unwrap();
        assert_eq!(
            result.streams[0].source.as_url().unwrap(),
            "https://cdn.example/ok"
        );
    }

    #[tokio::test]
    async fn encoded_opus_batches_snapshot_data_abort_and_validate_in_both_realms() {
        let script = r#"
          async function check(source) {
            const config = {audioConfig:{codec:"opus",numberOfChannels:2,sampleRate:48000}};
            const buffer=source.addSourceBuffer(config);
            const bytes = Uint8Array.of(0,0xfc,0xff,0xfe,0);
            const init = {data:bytes.subarray(1,4),type:"key",timestamp:0,duration:20000};
            const first = new EncodedAudioChunk(init);
            const video = new EncodedVideoChunk(init);
            const second = new EncodedAudioChunk({...init,timestamp:20000,transfer:[bytes.buffer]});
            if (bytes.length || first.byteLength !== 3 || second.timestamp !== 20000) throw Error("snapshot");
            const copy = new Uint8Array(4);
            first.copyTo(copy.subarray(1));
            if (copy.join() !== "0,252,255,254") throw Error("copy");
            try { await buffer.appendEncodedChunks([first,video]); throw Error("mixed"); }
            catch(e) { if (e.name !== "TypeError" || buffer.updating) throw e; }
            const pending = buffer.appendEncodedChunks(first);
            if (!buffer.updating) throw Error("not pending");
            buffer.abort();
            try { await pending; throw Error("abort"); }
            catch(e) { if (e.name !== "AbortError" || buffer.buffered.length) throw e; }
            await buffer.appendEncodedChunks([first,second]);
            if (buffer.updating || buffer.buffered.end(0) !== 0.04) throw Error("range");
            buffer.changeType('audio/mp4; codecs="opus"');
            try { await buffer.appendEncodedChunks(first); throw Error("container"); }
            catch(e) { if (e.name !== "InvalidStateError") throw e; }
            buffer.changeType(config);
            await buffer.appendEncodedChunks(first);
            const decryptConfig = {encryptionScheme:"cenc",keyId:new Uint8Array(16),
              initializationVector:new Uint8Array(8),subsampleLayout:[{clearBytes:0,cypherBytes:3}]};
            const payload = {data:Uint8Array.of(87,91,92),type:"key",timestamp:40000,duration:20000};
            const protectedChunk = new EncodedAudioChunk({...payload,decryptConfig});
            decryptConfig.subsampleLayout[0].cypherBytes = 1;
            try { new EncodedAudioChunk({...payload,decryptConfig}); throw Error("layout"); }
            catch(e) { if (e.name !== "TypeError") throw e; }
            try { await buffer.appendEncodedChunks(protectedChunk); throw Error("scheme"); }
            catch(e) { if (e.name !== "TypeError" || buffer.updating) throw e; }
            buffer.changeType({audioConfig:{...config.audioConfig,encryptionScheme:"cenc"}});
            await buffer.appendEncodedChunks(protectedChunk);
            if (buffer.buffered.end(buffer.buffered.length-1) !== 0.06) throw Error("CENC range");
            source.removeSourceBuffer(buffer);
            // Stereo OpusHead, 312 priming samples. Snapshot only the provided view.
            const head = Uint8Array.of(0,79,112,117,115,72,101,97,100,1,2,56,1,128,187,0,0,0,0,0,0);
            const described = {audioConfig:{...config.audioConfig,description:head.subarray(1,20)}};
            for (const change of [{description:head.subarray(1,19)},{numberOfChannels:1}]) {
              try { source.addSourceBuffer({audioConfig:{...described.audioConfig,...change}}); throw Error("accepted"); }
              catch(e) { if (e.name !== "NotSupportedError") throw e; }
            }
            const mapped = source.addSourceBuffer(described);
            head.fill(0);
            await mapped.appendEncodedChunks(first);
            await mapped.appendEncodedChunks(second);
            if (mapped.buffered.length !== 1 || mapped.buffered.start(0) !== 0 ||
                mapped.buffered.end(0) !== (1920-312)/48000) throw Error("Opus pre-skip");
            try { mapped.changeType(described); throw Error("bad header"); }
            catch(e) { if (e.name !== "NotSupportedError") throw e; }
          }
          if (typeof window==="undefined") {
            const source=new MediaSource();
            source.onsourceopen=()=>check(source).then(()=>postMessage("done"),e=>postMessage("failed"));
            postMessage(source.handle,[source.handle]);
          } else {
            const c=cast.framework.CastReceiverContext.getInstance();
            c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
              const video=document.createElement("video");
              const source=new MediaSource();
              const opened=new Promise(resolve=>source.onsourceopen=resolve);
              video.src=URL.createObjectURL(source);
              await opened;
              await check(source);
              const worker = new Worker("/worker.js");
              await new Promise((resolve,reject)=>{
                worker.onerror=reject;
                worker.onmessage=({data})=>{
                  if (data==="done") resolve();
                  else if (data==="failed") reject(Error());
                  else video.srcObject=data;
                };
              });
              worker.terminate();
              r.media.contentUrl="https://cdn.example/ok";
              return r;
            });
            c.start();
          }
        "#;
        let (server, resolver) = fixture(script).await;
        Mock::given(path("/worker.js"))
            .respond_with(ResponseTemplate::new(200).set_body_string(script))
            .mount(&server)
            .await;
        let session = resolver
            .prepare(
                "ABCDEF01",
                &vibecast_sdk::PlayerCapabilities {
                    audio_codecs: vec!["opus".into()],
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .session;
        let result = session
            .resolve_media(&context(), &load("logical"))
            .await
            .unwrap();
        assert_eq!(
            result.streams[0].source.as_url(),
            Some("https://cdn.example/ok")
        );
    }

    #[tokio::test]
    async fn mse_rejects_shared_and_resizable_buffer_sources_before_updating() {
        let script = r#"
          function check(source) {
            const buffer=source.addSourceBuffer("audio/mp4");
            const shared=new SharedArrayBuffer(8);
            const flexible=new ArrayBuffer(8,{maxByteLength:16});
            for (const backing of [shared,flexible]) {
              for (const data of [backing,new Uint8Array(backing,1,3),new DataView(backing)]) {
                let rejected=false;
                try { buffer.appendBuffer(data); }
                catch (e) { rejected=e instanceof TypeError; }
                if (!rejected || buffer.updating) throw Error();
              }
            }
            // Web IDL checks the internal slots even if application code
            // shadows the corresponding JavaScript accessors.
            Object.defineProperty(flexible,"resizable",{value:false});
            const fake=Object.create(ArrayBuffer.prototype);
            const typed=new Uint8Array(shared), view=new DataView(shared);
            for (const data of [typed,view])
              Object.defineProperty(data,"buffer",{value:new ArrayBuffer(8)});
            for (const data of [fake,flexible,typed,view]) {
              try { buffer.appendBuffer(data); throw Error("accepted invalid buffer"); }
              catch(e) { if (!(e instanceof TypeError) || buffer.updating) throw e; }
            }
            const detached=new DataView(new ArrayBuffer(8));
            detached.buffer.transfer();
            buffer.appendBuffer(detached);
            if (!buffer.updating) throw Error();
            try { buffer.appendBuffer(shared); } catch(e) { if(e instanceof TypeError) return; }
            throw Error();
          }
          if (typeof window==="undefined") {
            const source=new MediaSource();
            source.onsourceopen=()=>{check(source);postMessage("done");};
            postMessage(source.handle,[source.handle]);
          } else {
            const c=cast.framework.CastReceiverContext.getInstance();
            c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
              const video=document.createElement("video");
              const source=new MediaSource();
              const opened=new Promise(resolve=>source.onsourceopen=resolve);
              video.src=URL.createObjectURL(source);
              await opened;
              check(source);
              const worker = new Worker("/worker.js");
              await new Promise((resolve,reject)=>{
                worker.onerror=reject;
                worker.onmessage=({data})=>{
                  if (data==="done") resolve();
                  else video.srcObject=data;
                };
              });
              worker.terminate();
              r.media.contentUrl="https://cdn.example/ok";
              return r;
            });
            c.start();
          }
        "#;
        let (server, resolver) = fixture(script).await;
        Mock::given(path("/worker.js"))
            .respond_with(ResponseTemplate::new(200).set_body_string(script))
            .mount(&server)
            .await;
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        let result = session
            .resolve_media(&context(), &load("logical"))
            .await
            .unwrap();
        assert_eq!(
            result.streams[0].source.as_url(),
            Some("https://cdn.example/ok")
        );
    }

    #[tokio::test]
    async fn sequential_workers_get_fresh_realms_and_queued_transfers() {
        let (_server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            const url=URL.createObjectURL(new Blob([`
              if (Object.prototype.dirty) throw Error("reused global");
              Object.prototype.dirty=true;
              onmessage=({data})=>{
                if (!(data.bytes instanceof Uint8Array) || data.bytes.buffer!==data.buffer ||
                    data.self!==data || data.value!==data.bytes[0]) throw Error("snapshot");
                postMessage(data.value);
                close();
              };
            `],{type:"text/javascript"}));
            const reserved=Array.from({length:32},()=>new Worker(url));
            try { new Worker(url); throw Error("unbounded workers"); }
            catch(e) { if(e.name!=="QuotaExceededError") throw e; }
            for(const w of reserved) w.terminate();
            for(let i=0;i<20;i++) {
              const worker=new Worker(url);
              const result=new Promise((resolve,reject)=>{
                worker.onmessage=e=>resolve(e.data);
                worker.onerror=reject;
              });
              const bytes=new Uint8Array([i]);
              const message={value:i,bytes,buffer:bytes.buffer};
              message.self=message;
              worker.postMessage(message,[bytes.buffer]);
              message.value=-1;
              if(bytes.byteLength || await result!==i) throw Error("transfer");
            }
            URL.revokeObjectURL(url);
            r.media.contentUrl="https://cdn.example/ok";
            return r;
          });
          c.start();
        "#,
        )
        .await;
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        let result = session
            .resolve_media(&context(), &load("logical"))
            .await
            .unwrap();
        assert_eq!(
            result.streams[0].source.as_url().unwrap(),
            "https://cdn.example/ok"
        );
    }

    #[tokio::test]
    async fn blob_worker_keeps_script_after_revocation_and_transfers_media() {
        let (_server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            const url = URL.createObjectURL(new Blob([
              "const source = new MediaSource();",
              "source.onsourceopen=()=>postMessage('open');",
              "postMessage(source.handle,[source.handle]);"
            ],{type:"text/javascript;charset=utf-8"}));
            const worker = new Worker(url);
            URL.revokeObjectURL(url);
            const video = document.createElement("video");
            await new Promise((resolve,reject)=>{
              worker.onerror = reject;
              worker.onmessage = ({data})=>{
                if (data === "open") resolve();
                else video.srcObject = data;
              };
            });
            video.srcObject = null;
            worker.terminate();
            const stale = new Worker(url);
            await new Promise((resolve,reject)=>{
              stale.onmessage = reject;
              stale.onerror = resolve;
            });
            stale.terminate();
            r.media.contentUrl="https://cdn.example/ok";
            return r;
          });
          c.start();
        "#,
        )
        .await;
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        let result = session
            .resolve_media(&context(), &load("logical"))
            .await
            .unwrap();
        assert_eq!(
            result.streams[0].source.as_url().unwrap(),
            "https://cdn.example/ok"
        );
    }

    #[tokio::test]
    async fn worker_handle_has_one_attachment_and_cannot_outlive_its_owner() {
        let (server,resolver) = fixture(r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          const once=(target,type)=>new Promise(resolve=>target.addEventListener(type,resolve,{once:true}));
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            const worker = new Worker("source.js");
            const {data:[original,second]} = await once(worker,"message");
            // Transfer a handle before the relay worker has a realm.
            const relay = new Worker("relay.js");
            relay.postMessage([original,original],[original]);
            try { relay.postMessage(original,[original]); throw Error("not detached"); }
            catch(e) { if(e.name !== "DataCloneError") throw e; }
            const {data:first} = await once(relay,"message");
            relay.terminate();
            const video = document.createElement("video");
            video.srcObject = first;
            await once(video,"loadstart");
            if (video.currentSrc !== "" || video.srcObject !== first) throw Error("handle");
            video.srcObject = null;
            try { worker.postMessage(first,[first]); throw Error("transfer"); }
            catch(e) { if(e.name !== "DataCloneError") throw e; }
            video.srcObject = first;
            await once(video,"error");
            if (video.error.code !== MediaError.MEDIA_ERR_SRC_NOT_SUPPORTED) throw Error("reuse");
            worker.terminate();
            video.srcObject = second;
            await once(video,"error");
            if (video.readyState !== video.HAVE_NOTHING) throw Error("terminated");
            r.media.contentUrl="https://cdn.example/ok";
            return r;
          });
          c.start();
        "#).await;
        Mock::given(path("/relay.js"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"
          onmessage = ({data:[a,b]})=>{
            if (a !== b || !(a instanceof MediaSourceHandle)) throw Error("handle snapshot");
            postMessage(a,[a]);
          };
        "#,
            ))
            .mount(&server)
            .await;
        Mock::given(path("/source.js"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"
          const pair = [new MediaSource().handle,new ManagedMediaSource().handle];
          postMessage(pair,pair);
        "#,
            ))
            .mount(&server)
            .await;
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        let result = session
            .resolve_media(&context(), &load("logical"))
            .await
            .unwrap();
        assert_eq!(
            result.streams[0].source.as_url().unwrap(),
            "https://cdn.example/ok"
        );
    }

    #[tokio::test]
    async fn script_text_tracks_follow_seeks_and_keep_live_cue_lists() {
        let (_server,resolver) = fixture(r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            const v = document.createElement("video"), added = [];
            v.textTracks.onaddtrack = e=>{
              if (e instanceof TrackEvent && e instanceof Event && e.isTrusted &&
                  e.target === v.textTracks && e.track === v.textTracks[added.length])
                added.push(e.track.label);
            };
            const t = v.addTextTrack("metadata","markers","en");
            const subs = v.addTextTrack("subtitles","subs","sv");
            v.addTextTrack("chapters","parts");
            if (!(t instanceof TextTrack) || t.sourceBuffer !== null || t.mode !== "hidden" ||
                t.language !== "en" || v.textTracks.length !== 3) throw Error("metadata");
            const event = new TrackEvent("addtrack",{track:t,bubbles:true});
            if (event.track !== t || event.isTrusted || !event.bubbles ||
                new TrackEvent("removetrack").track !== null ||
                Reflect.set(event,"track",subs)) throw Error("track event");
            for (const invalid of [()=>new TrackEvent(),()=>new TrackEvent("addtrack",true),
                                   ()=>new TrackEvent("addtrack",{track:v})]) {
              try { invalid(); throw Error("invalid track event"); }
              catch(e) { if (!(e instanceof TypeError)) throw e; }
            }
            const a = new VTTCue(1,3,"a"), b = new VTTCue(2,4,"b");
            a.id = "marker";
            const active = t.activeCues, cues = t.cues, events = [];
            a.onenter = ()=>events.push("enter");
            a.onexit = ()=>events.push("exit");
            t.oncuechange = ()=>events.push("change");
            t.addCue(b); t.addCue(a);
            if (cues[0] !== a || cues.getCueById("marker") !== a) throw Error("order");
            v.currentTime = 2;
            if (active.length !== 2 || active[0] !== a) throw Error("enter");
            v.currentTime = 3;
            if (active.length !== 1 || active[0] !== b) throw Error("exit");
            await new Promise(resolve=>setTimeout(resolve,10));
            if (added.join() !== "markers,subs,parts" || events.join() !== "enter,change,exit,change")
              throw Error("events");
            subs.addCue(b);
            if (b.track !== subs || cues.length !== 1 || active.length) throw Error("move");
            subs.mode = "disabled";
            if (subs.cues !== null || subs.activeCues !== null) throw Error("mode");
            subs.removeCue(b);
            if (b.track !== null) throw Error("owner");
            try { subs.removeCue(b); throw Error(); } catch(e) { if(e.name !== "NotFoundError") throw e; }
            r.media.contentUrl="https://cdn.example/ok";
            return r;
          });
          c.start();
        "#).await;
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        let result = session
            .resolve_media(&context(), &load("logical"))
            .await
            .unwrap();
        assert_eq!(
            result.streams[0].source.as_url().unwrap(),
            "https://cdn.example/ok"
        );
    }

    #[tokio::test]
    async fn sandboxed_srcdoc_isolates_globals_and_denies_media_keys() {
        let (_server, resolver) = fixture(
            r#"
            const c=cast.framework.CastReceiverContext.getInstance();
            c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
              window.privateMarker = true;
              const policy = document.permissionsPolicy;
              const feature = "encrypted-media";
              if (!(policy instanceof PermissionsPolicy) || policy !== document.permissionsPolicy ||
                  !policy.features().includes(feature) || !policy.allowedFeatures().includes(feature) ||
                  !policy.allowsFeature(feature,location.href) || policy.allowsFeature(feature,"https://other.example") ||
                  policy.allowsFeature("unknown") || policy.getAllowlistForFeature(feature)[0] !== location.origin)
                throw Error("document permissions");
              const frame = document.createElement("iframe");
              frame.sandbox = "allow-scripts";
              frame.srcdoc = `<script>
                window.onmessage = async e => {
                  if (origin !== "null" || window.privateMarker || parent.privateMarker ||
                      e.source !== parent || e.origin !== e.data.origin || typeof cast !== "undefined") return;
                  const policy = document.permissionsPolicy;
                  if (!policy.features().includes("encrypted-media") || policy.allowedFeatures().length ||
                      policy.allowsFeature("encrypted-media",e.origin) ||
                      policy.getAllowlistForFeature("encrypted-media").length) {
                    parent.postMessage({name:"policy mismatch"},"*");
                    return;
                  }
                  try { await navigator.requestMediaKeySystemAccess("org.w3.clearkey",[{}]); }
                  catch (error) { parent.postMessage({name:error.name,n:e.data.n},e.origin); }
                };
              <\/script>`;
              if (frame.permissionsPolicy !== frame.permissionsPolicy ||
                  frame.permissionsPolicy.allowsFeature(feature)) throw Error("frame permissions");
              const loaded = new Promise(resolve=>frame.onload=resolve);
              document.body.appendChild(frame);
              await loaded;
              const message = new Promise(resolve=>addEventListener("message",resolve,{once:true}));
              try { frame.contentWindow.postMessage(new Uint8Array(2),"*"); throw Error("binary"); }
              catch (e) { if (e.name !== "DataCloneError") throw e; }
              frame.contentWindow.postMessage({n:1,origin:location.origin},location.origin);
              const data = {n:7,origin:location.origin};
              frame.contentWindow.postMessage(data,"*");
              data.n = 0;
              const e = await message;
              if (e.source !== frame.contentWindow || e.origin !== "null" || e.data.name !== "SecurityError")
                throw Error("frame identity");
              frame.remove();
              if (frame.contentWindow !== null) throw Error("stale frame");
              r.media.contentUrl="https://cdn.example/"+e.data.n;
              return r;
            });
            c.start();
            "#,
        )
        .await;
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        let result = session
            .resolve_media(&context(), &load("logical"))
            .await
            .unwrap();
        assert_eq!(
            result.streams[0].source.as_url().unwrap(),
            "https://cdn.example/7"
        );
    }

    #[tokio::test]
    async fn frame_keys_use_only_the_permitted_child_origin() {
        struct Profiles(Vec<vibecast_eme::Profile>, std::sync::Mutex<Vec<String>>);
        impl vibecast_eme::backend::Backend for Profiles {
            fn profiles(&self) -> &[vibecast_eme::Profile] {
                &self.0
            }
            fn open(&self, origin: &str) -> Option<Box<dyn vibecast_eme::backend::Connection>> {
                self.1.lock().unwrap().push(origin.to_owned());
                None
            }
        }
        let profile = serde_json::from_value(json!({
            "keySystem":"org.w3.clearkey",
            "configuration":{"initDataTypes":["cenc"],
              "audioCapabilities":[{"contentType":"audio/mp4; codecs=mp4a.40.2","encryptionScheme":"cenc"}],
              "persistentState":"not-allowed","distinctiveIdentifier":"not-allowed"}
        })).unwrap();
        let (server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            localStorage.setItem("private","parent");
            const results=[];
            const f=document.createElement("iframe");
            document.body.append(f);
            const proxy=f.contentWindow;
            if (!proxy) throw Error("missing initial window");
            for(const path of ["/allowed","/denied","/blocked"]) {
              f.allow="encrypted-media";
              f.src=location.origin.replace("127.0.0.1","localhost")+path;
              const response=new Promise(resolve=>{
                f.onerror=()=>resolve("blocked");
                if (path!=="/blocked") addEventListener("message",e=>{
                  if(e.origin===new URL(f.src).origin && e.source===f.contentWindow) resolve(e.data);
                },{once:true});
              });
              if(!f.permissionsPolicy.allowsFeature("encrypted-media")) throw Error("container");
              results.push(await response);
              if(f.contentWindow!==proxy) throw Error("lost proxy");
            }
            f.remove();
            r.media.contentUrl="https://cdn.example/"+results.join("-");
            return r;
          });
          c.start();
        "#,
        )
        .await;
        let page = ResponseTemplate::new(200).set_body_raw(r#"<script>
          (async()=>{
            if(localStorage.getItem("private") || typeof cast!=="undefined") return;
            try {
              const access=await navigator.requestMediaKeySystemAccess("org.w3.clearkey",[
                {audioCapabilities:[{contentType:'audio/mp4; codecs="mp4a.40.2"'}]}]);
              if(access.keySystem!=="org.w3.clearkey") return;
              await access.createMediaKeys();
            } catch(e) {
              parent.postMessage([document.permissionsPolicy.allowsFeature("encrypted-media"),e.name].join("."),"*");
            }
          })();
        </script>"#, "text/html");
        for (route, response) in [
            ("/allowed", page.clone()),
            (
                "/denied",
                page.clone()
                    .insert_header("permissions-policy", "encrypted-media=()"),
            ),
            ("/blocked", page.insert_header("x-frame-options", "DENY")),
        ] {
            Mock::given(path(route))
                .respond_with(response)
                .expect(1)
                .mount(&server)
                .await;
        }
        let backend = Arc::new(Profiles(vec![profile], Default::default()));
        let app = resolver
            .prepare_launch(
                "ABCDEF01",
                &Default::default(),
                &Default::default(),
                Some(backend.clone()),
            )
            .await
            .unwrap();
        let media = app
            .session
            .resolve_media(&context(), &load("logical"))
            .await
            .unwrap();
        assert_eq!(
            *backend.1.lock().unwrap(),
            [server.uri().replace("127.0.0.1", "localhost")]
        );
        assert_eq!(
            media.streams[0].source.as_url().unwrap(),
            "https://cdn.example/true.NotSupportedError-false.SecurityError-blocked"
        );
    }

    #[tokio::test]
    async fn frame_navigation_replaces_the_document_and_rechecks_inheritance() {
        let (server, resolver) = fixture(r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            const f=document.createElement("iframe");
            const seen=[];
            let loads=0;
            f.onload=()=>loads++;
            document.body.append(f);
            const proxy=f.contentWindow;
            const feature="encrypted-media";
            const next=()=>new Promise(resolve=>addEventListener("message",e=>{
              if(e.source!==proxy) throw Error("unexpected source");
              seen.push(e.data);
              resolve(e.origin);
            },{once:true}));
            const script = label => `<script>
              window.onmessage=e=>parent.postMessage(e.data,"*");
              parent.postMessage("${label}:"+document.permissionsPolicy.allowsFeature("encrypted-media"),"*");
            <\/script>`;
            f.src="/cancelled";
            f.srcdoc=script("old");
            f.srcdoc=script("initial");
            f.src="/remote";
            if(await next()!==location.origin || loads!==1) throw Error("initial");
            proxy.postMessage("stale","*");
            f.sandbox="allow-scripts";
            f.setAttribute("srcdoc",script("sandbox"));
            if(f.permissionsPolicy.allowsFeature(feature) || await next()!=="null") throw Error("sandbox");
            proxy.postMessage("wrong origin",location.origin);
            proxy.postMessage("opaque","*");
            if(await next()!=="null") throw Error("reply");
            f.removeAttribute("sandbox");
            f.removeAttribute("srcdoc");
            if(await next()!==location.origin || loads!==3) throw Error("fallback");
            f.removeAttribute("src");
            await new Promise(resolve=>f.onload=resolve);
            if(f.contentWindow!==proxy || !f.permissionsPolicy.allowsFeature(feature)) throw Error("blank");
            f.remove();
            document.body.append(f);
            if(f.contentWindow===proxy) throw Error("reconnected");
            f.remove();
            r.media.contentUrl="https://cdn.example/"+seen.join("-");
            return r;
          });
          c.start();
        "#).await;
        Mock::given(path("/cancelled"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(path("/remote"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw("<script>parent.postMessage('remote')</script>", "text/html"),
            )
            .expect(1)
            .mount(&server)
            .await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        let media = app
            .session
            .resolve_media(&context(), &load("id"))
            .await
            .unwrap();
        assert_eq!(
            media.streams[0].source.as_url().unwrap(),
            "https://cdn.example/initial:true-sandbox:false-opaque-remote"
        );
    }

    #[tokio::test]
    async fn frame_timers_run_async_jobs_and_retire_on_navigation() {
        let (_server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            const f=document.createElement("iframe");
            const seen=[];
            addEventListener("message",e=>seen.push(e.data));
            const load = html=>new Promise(resolve=>{
              f.onload=resolve;
              f.srcdoc=html;
            });
            document.body.append(f);
            await load(`<script>
              setTimeout(()=>parent.postMessage("stale"), 15);
            <\/script>`);
            await load(`<script>
              clearTimeout(setTimeout(()=>parent.postMessage("cancelled"), 10));
              let n=0;
              const timer=setInterval(async label=>{
                await Promise.resolve();
                parent.postMessage(label+(++n));
                if (n===2) {
                  clearInterval(timer);
                  setTimeout(()=>parent.postMessage("done"), 15);
                }
              },10,"tick");
            <\/script>`);
            await new Promise(resolve=>addEventListener("message",e=>{
              if(e.data==="done") resolve();
            }));
            f.remove();
            r.media.contentUrl="https://cdn.example/"+seen.join("-");
            return r;
          });
          c.start();
        "#,
        )
        .await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        let media = app
            .session
            .resolve_media(&context(), &load("id"))
            .await
            .unwrap();
        assert_eq!(
            media.streams[0].source.as_url().unwrap(),
            "https://cdn.example/tick1-tick2-done"
        );
    }

    #[tokio::test]
    async fn sandboxed_frames_enforce_script_policy_capacity_and_teardown() {
        let (_server, resolver) = fixture(
            r#"
            const c=cast.framework.CastReceiverContext.getInstance();
            c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
              let container = document.createElement("section");
              document.body.append(container);
              const frame = async (sandbox,srcdoc) => {
                const f = document.createElement("iframe");
                f.setAttribute("sandbox",sandbox);
                f.setAttribute("srcdoc",srcdoc);
                const result = new Promise(resolve=>f.onload=f.onerror=resolve);
                container.append(f);
                return (await result).type;
              };
              const received = [];
              addEventListener("message",e=>received.push(e.data));
              const script = n => `<script>parent.postMessage(${n},"*")<\/script>`;
              if (await frame("",script(1)) !== "load") throw Error("sandbox");
              for (let i=0;i<4;i++) {
                if (await frame("allow-scripts","") !== "load") throw Error("capacity");
              }
              if (await frame("allow-scripts",script(2)) !== "error") throw Error("unbounded");
              container.lastChild.remove();
              container.lastChild.remove();
              if (await frame("allow-scripts",script(3)) !== "load") throw Error("release");
              container.remove();
              container = document.createElement("section");
              document.body.append(container);
              if (await frame("allow-scripts",script(7)) !== "load") throw Error("recovery");
              await new Promise(resolve=>setTimeout(resolve,20));
              if (received.join() !== "7") throw Error("unexpected message");
              r.media.contentUrl="https://cdn.example/"+received[0];
              return r;
            });
            c.start();
            "#,
        )
        .await;
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        let result = session
            .resolve_media(&context(), &load("logical"))
            .await
            .unwrap();
        assert_eq!(
            result.streams[0].source.as_url().unwrap(),
            "https://cdn.example/7"
        );
    }

    #[tokio::test]
    async fn window_messages_snapshot_data_and_transfer_buffers_before_delivery() {
        let (_server, resolver) = fixture(
            r#"
            const c=cast.framework.CastReceiverContext.getInstance();
            c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
              const view = new Uint8Array([0,7,9]).subarray(1);
              for (const [data,transfer] of [[{},[view.buffer,view.buffer]],[()=>{},[view.buffer]]]) {
                try { postMessage(data,"*",transfer); throw Error("accepted invalid message"); }
                catch (e) { if (e.name !== "DataCloneError" || view.length !== 2) throw e; }
              }
              const message = {view,bytes:view.buffer,name:"before"};
              message.self = message;
              const received = new Promise(resolve=>addEventListener("message",resolve,{once:true}));
              postMessage("wrong origin","https://other.invalid");
              postMessage(message,{transfer:[view.buffer]});
              message.name = "after";
              if (view.length !== 0) throw Error("still attached");
              const e = await received;
              const data = e.data;
              if (!(e instanceof MessageEvent) || e.source !== window || e.origin !== location.origin ||
                  data.self !== data || data.view.buffer !== data.bytes || data.view.byteOffset !== 1 ||
                  data.name !== "before") throw Error("incorrect delivery");
              r.media.contentUrl="https://cdn.example/"+data.view[0];
              return r;
            });
            c.start();
            "#,
        )
        .await;
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        let result = session
            .resolve_media(&context(), &load("logical"))
            .await
            .unwrap();
        assert_eq!(
            result.streams[0].source.as_url().unwrap(),
            "https://cdn.example/7"
        );
    }

    #[tokio::test]
    async fn media_redirects_recheck_origins_and_keep_the_final_url() {
        use wiremock::matchers::{header, method};
        let cdn = MockServer::start().await;
        let edge = MockServer::start().await;
        let (server, resolver) = fixture(
            &r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            const manual=await fetch("/route",{redirect:"manual"});
            if (manual.type!=="opaqueredirect" || manual.status || manual.body ||
                manual.headers.get("location") || manual.redirected) throw Error();
            for (const path of ["/route","/blocked","/loop"]) {
              let rejected=false;
              try { await fetch(path,{redirect:path==="/route"?"error":"follow"}); }
              catch(e) { rejected=e instanceof TypeError; }
              if (!rejected) throw Error();
            }
            const result=await fetch("/route",{headers:{Range:"bytes=1-3"}});
            if (result.type!=="cors" || !result.redirected || result.url!=="EDGE/video" ||
                result.clone().url!==result.url || await result.text()!=="abc") throw Error();
            const exhausted=await fetch("/remaining").catch(e=>e);
            if (!(exhausted instanceof TypeError)) throw Error();
            r.media.contentUrl=result.url;
            return r;
          });
          c.start();
        "#
            .replace("EDGE", &edge.uri()),
        )
        .await;
        for (path_name, target) in [
            ("/route", format!("{}/next", cdn.uri())),
            ("/blocked", format!("{}/blocked", cdn.uri())),
            ("/loop", "/loop".to_owned()),
            ("/remaining", "/remaining".to_owned()),
        ] {
            Mock::given(path(path_name))
                .respond_with(
                    ResponseTemplate::new(302)
                        .insert_header("location", target.as_str())
                        .insert_header("set-cookie", "page=test; Path=/"),
                )
                .mount(&server)
                .await;
        }
        let target = format!("{}/video#ignored", edge.uri());
        for route in ["/blocked", "/next"] {
            let mut reply = ResponseTemplate::new(307).insert_header("location", target.as_str());
            if route == "/next" {
                reply = reply.insert_header("access-control-allow-origin", server.uri().as_str());
            }
            Mock::given(path(route))
                .respond_with(reply)
                .mount(&cdn)
                .await;
        }
        Mock::given(method("GET"))
            .and(path("/video"))
            .and(header("range", "bytes=1-3"))
            .and(header("origin", "null"))
            .respond_with(
                ResponseTemplate::new(206)
                    .insert_header("access-control-allow-origin", "null")
                    .set_body_string("abc"),
            )
            .mount(&edge)
            .await;
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        let media = session
            .resolve_media(&context(), &load("video"))
            .await
            .unwrap();
        assert_eq!(
            media.streams[0].source.as_url(),
            Some(format!("{}/video", edge.uri()).as_str())
        );
        let requests = cdn.received_requests().await.unwrap();
        assert_eq!(requests.len(), 2);
        assert!(requests.iter().all(|r| !r.headers.contains_key("cookie")));
        assert_eq!(edge.received_requests().await.unwrap().len(), 1);
        let local = server.received_requests().await.unwrap();
        let hits = |path: &str| local.iter().filter(|r| r.url.path() == path).count();
        assert_eq!(hits("/loop"), 21);
        // Manual + error + denied chain + loop + successful chain used 28 requests.
        assert_eq!(hits("/remaining"), 4);
    }

    #[tokio::test]
    async fn xhr_redirects_preserve_or_convert_posts_and_preflight_new_origins() {
        use wiremock::matchers::{body_string, header, method};
        let cdn = MockServer::start().await;
        let (server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            function post(path) {
              return new Promise((resolve,reject)=>{
                const x=new XMLHttpRequest();
                x.open("POST",path);
                x.setRequestHeader("Content-Type","application/json");
                x.onload=()=>resolve(x);
                x.onerror=()=>reject(x);
                x.send("{}");
              });
            }
            const result=await post("/begin");
            if (result.responseURL!==location.origin+"/final" || result.responseText!=="ok")
              throw Error();
            const failure=await post("/foreign").catch(x=>x);
            if (failure.status!==0 || failure.responseURL!=="") throw Error();
            r.media.contentUrl="https://media.example/video";
            return r;
          });
          c.start();
        "#,
        )
        .await;
        for (route, status, target) in [
            ("/begin", 307, "step".to_owned()),
            ("/step", 303, "/final".to_owned()),
            ("/foreign", 308, format!("{}/destination", cdn.uri())),
        ] {
            Mock::given(method("POST"))
                .and(path(route))
                .and(body_string("{}"))
                .and(header("content-type", "application/json"))
                .respond_with(
                    ResponseTemplate::new(status).insert_header("location", target.as_str()),
                )
                .mount(&server)
                .await;
        }
        Mock::given(method("GET"))
            .and(path("/final"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .mount(&server)
            .await;
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        let media = session
            .resolve_media(&context(), &load("video"))
            .await
            .unwrap();
        assert_eq!(
            media.streams[0].source.as_url(),
            Some("https://media.example/video")
        );
        let requests = server.received_requests().await.unwrap();
        let last = requests.iter().find(|r| r.url.path() == "/final").unwrap();
        assert!(last.body.is_empty() && !last.headers.contains_key("content-type"));
        let remote = cdn.received_requests().await.unwrap();
        assert_eq!(remote.len(), 1);
        assert_eq!(remote[0].method, "OPTIONS");
        assert!(remote[0].body.is_empty());
    }

    #[tokio::test]
    async fn cross_origin_reads_need_permission_and_bound_response_sizes() {
        let catalog = MockServer::start().await;
        let script = format!(
            r#"
            const c=cast.framework.CastReceiverContext.getInstance();
            c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{{
                const res=await fetch("{}/"+r.media.contentId);
                r.media.contentUrl=await res.text();
                return r;
            }});
            c.start();
        "#,
            catalog.uri()
        );
        let (_server, resolver) = fixture(&script).await;
        let url = "https://cdn.example/video.mp4";
        for (route, response) in [
            ("/blocked", ResponseTemplate::new(200).set_body_string(url)),
            (
                "/ok",
                ResponseTemplate::new(200)
                    .insert_header("access-control-allow-origin", "*")
                    .set_body_string(url),
            ),
            (
                "/oversize",
                ResponseTemplate::new(200)
                    .insert_header("access-control-allow-origin", "*")
                    .set_body_string(format!("{url}?{}", "a".repeat(2 * 1024 * 1024))),
            ),
        ] {
            Mock::given(path(route))
                .respond_with(response)
                .mount(&catalog)
                .await;
        }
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        for id in ["blocked", "oversize"] {
            assert!(session.resolve_media(&context(), &load(id)).await.is_err());
        }
        let media = session
            .resolve_media(&context(), &load("ok"))
            .await
            .unwrap();
        assert_eq!(media.streams[0].source.as_url(), Some(url));
    }

    #[tokio::test]
    async fn invalid_receivers_do_not_start() {
        for script in [
            "throw Error('private')",
            "const ignored=1",
            "location.href='https://other.invalid/app';",
            "new ArrayBuffer(64*1024*1024); cast.framework.CastReceiverContext.getInstance().start();",
            r#"const c=cast.framework.CastReceiverContext.getInstance();
            c.addCustomMessageListener('urn:x-cast:com.google.cast.receiver',()=>{});
            c.start();"#,
        ] {
            let (_server, resolver) = fixture(script).await;
            assert!(resolver.prepare("ABCDEF01", &Default::default()).await.is_err());
        }
    }

    #[tokio::test]
    async fn encrypted_media_policy_is_bound_to_each_document_response() {
        let denied = r#"<script>
            const feature = "encrypted-media", policy = document.permissionsPolicy;
            if (policy.allowsFeature(feature) || policy.allowedFeatures().length ||
                policy.getAllowlistForFeature(feature).length) throw Error("policy");
            policy.allowsFeature = () => true;
            const c = cast.framework.CastReceiverContext.getInstance();
            c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
              try {
                await navigator.requestMediaKeySystemAccess("org.w3.clearkey",[{}]);
                throw Error("allowed");
              } catch(e) { if (e.name !== "SecurityError") throw e; }
              r.media.contentUrl = "https://cdn.example/clear";
              return r;
            });
            c.start();
        </script>"#;
        for navigate in [false, true] {
            let response = ResponseTemplate::new(200)
                .insert_header("permissions-policy", "camera=(), encrypted-media=()")
                .set_body_string(denied);
            let (_server, resolver) = if navigate {
                let (server, resolver) = fixture("location.href='/next'").await;
                Mock::given(path("/next"))
                    .respond_with(response)
                    .mount(&server)
                    .await;
                (server, resolver)
            } else {
                receiver_response(response).await
            };
            let app = resolver
                .prepare("ABCDEF01", &Default::default())
                .await
                .unwrap();
            let media = app
                .session
                .resolve_media(&context(), &load("logical"))
                .await
                .unwrap();
            assert_eq!(
                media.streams[0].source.as_url(),
                Some("https://cdn.example/clear")
            );
        }
    }

    #[tokio::test]
    async fn navigation_replaces_previous_encrypted_media_policy() {
        let (server,resolver) = receiver_response(ResponseTemplate::new(200)
            .insert_header("permissions-policy","encrypted-media=()")
            .set_body_string("<script>if (!document.permissionsPolicy.allowsFeature('encrypted-media')) location.href='/next'</script>")).await;
        Mock::given(path("/next")).respond_with(ResponseTemplate::new(200)
            .insert_header("permissions-policy",r#"encrypted-media=(self "https://media.example")"#)
            .set_body_string(r#"<script>
              const p=document.permissionsPolicy, feature="encrypted-media";
              const list=p.getAllowlistForFeature(feature);
              list.length=0;
              if (p.allowsFeature(feature) && p.allowsFeature(feature,"https://media.example") &&
                  !p.allowsFeature(feature,"https://other.example") && p.getAllowlistForFeature(feature).length===2)
                cast.framework.CastReceiverContext.getInstance().start();
            </script>"#)).mount(&server).await;
        resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn landing_page_resolves_relative_version_in_a_fresh_realm() {
        let (server, resolver) = fixture(
            "window.dirty=true; window.location.href='/v1/index.html'+window.location.hash;",
        )
        .await;
        Mock::given(path("/v1/index.html")).respond_with(ResponseTemplate::new(200)
            .set_body_string("<script>if(!window.dirty)cast.framework.CastReceiverContext.getInstance().start()</script>"))
            .mount(&server).await;
        resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn delayed_script_resolves_an_id_for_the_selected_player() {
        let (server, resolver) = page(
            r#"
          <template id="config">{"base":"https://cdn.example/"}</template>
          <div class="target" data-stream-key="movie"></div>
          <script>
            const tag = document.createElement('script');
            tag.src = './bundle.js';
            tag.onload = () => setTimeout(start,10);
            document.head.appendChild(tag);
          </script>
        "#,
        )
        .await;
        Mock::given(path("/bundle.js"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"
            function start(){
              const ctx=cast.framework.CastReceiverContext.getInstance();
              const base=JSON.parse(document.getElementById("config").content.textContent).base;
              const el=document.querySelector(".target");
              const hevc=ctx.canDisplayType("video/mp4","hvc1.1.6.L93",1920,1080,30);
              if(ctx.canDisplayType("video/mp4","avc1",4096,2160,60)) throw Error();
              ctx.getPlayerManager().setMessageInterceptor("LOAD", r=>{
                const key=el.dataset.streamKey;
                const count=Number(sessionStorage.getItem(key))+1;
                sessionStorage.setItem(key,count);
                const url=new URL(hevc?"high":"normal",base);
                url.searchParams.append(key,r.media.contentId);
                url.searchParams.append("count",count);
                r.media.contentUrl=url.href;
                return r;
              });
              ctx.start();
            }
            "#,
            ))
            .mount(&server)
            .await;
        let mut player = vibecast_sdk::PlayerCapabilities::default();
        for variant in ["high", "normal"] {
            let session = resolver.prepare("ABCDEF01", &player).await.unwrap().session;
            let resolved = session
                .resolve_media(&context(), &load("a/b +"))
                .await
                .unwrap();
            assert_eq!(
                resolved.streams[0].source.as_url().unwrap(),
                format!("https://cdn.example/{variant}?movie=a%2Fb+%2B&count=1")
            );
            player.video_codecs = vec!["h264".into()];
        }
    }

    #[tokio::test]
    async fn legacy_bus_dispatches_to_the_connected_sender_and_drains_promises() {
        let (_server, resolver) = fixture(
            r#"
              const manager = cast.receiver.CastReceiverManager.getInstance();
              const bus = manager.getCastMessageBus("urn:x-cast:fixture", "JSON");
              let first;
              const context = cast.framework.CastReceiverContext.getInstance();
              manager.onSenderConnected = e => {
                if (e.userAgent === e.senderId + "/1") first ??= e.senderId;
              };
              bus.onMessage = e => {
                const senders = context.getSenders();
                if (senders.map(s=>s.userAgent).join() !== "first/1,second/1") throw Error();
                senders[0].userAgent = "changed";
                if (context.getSender(first).userAgent !== "first/1") throw Error();
                if (manager.getSenders()[0] === first)
                  Promise.resolve().then(() => 1).then(() => {
                    setTimeout(() => bus.send(first, {value: e.data.value + 1}), 10);
                  });
              };
              manager.start();
            "#,
        )
        .await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        assert_eq!(app.namespaces, ["urn:x-cast:fixture"]);
        let (tx, mut replies) = tokio::sync::mpsc::unbounded_channel();
        let client = |name| {
            AppContext::new(
                "session",
                "transport",
                "ABCDEF01",
                reqwest::Client::new(),
                context().receiver.clone(),
                Arc::new(Replies(name, tx.clone())),
            )
        };
        let second = client("second");
        app.session
            .on_sender_connected(&client("first"), "first")
            .await;
        app.session.on_sender_connected(&second, "second").await;
        app.session
            .on_message(&second, &app.namespaces[0], &json!({"value":41}))
            .await;
        let reply = tokio::time::timeout(std::time::Duration::from_secs(2), replies.recv())
            .await
            .unwrap();
        assert_eq!(reply, Some(json!(["first",{"value":42}])));
    }

    #[tokio::test]
    async fn clip_interceptor_isolates_failures_expands_results_and_can_be_removed() {
        let (_server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          const manager=c.getPlayerManager().getBreakManager();
          manager.setBreakClipLoadInterceptor(async (clip,context)=>{
            if (context.break.id!=="pre") throw Error();
            if (clip.id==="bad") throw Error();
            if (clip.id==="omit") return null;
            manager.setBreakClipLoadInterceptor(null);
            return [clip,{id:"extra"}];
          });
          c.start();
        "#,
        )
        .await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        let ctx = context();
        let clips = vec![
            json!({"id":"bad"}),
            json!({"id":"omit"}),
            json!({"id":"good"}),
        ];
        let br = json!({"id":"pre"});
        let resolved = app
            .session
            .resolve_break_clips(&ctx, br.clone(), clips.clone())
            .await;
        assert_eq!(resolved, vec![json!({"id":"good"}), json!({"id":"extra"})]);
        assert_eq!(
            app.session
                .resolve_break_clips(&ctx, br, clips.clone())
                .await,
            clips
        );
    }

    #[tokio::test]
    async fn break_selection_is_private_and_reset_restores_default_seeks() {
        let (_server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance(), p=c.getPlayerManager();
          const manager=p.getBreakManager();
          p.setMessageInterceptor("LOAD", r=>{
            r.media.contentUrl="https://media.example/test";
            r.media.breaks=[{id:"one",isEmbedded:true,position:10,breakClipIds:["a"]}];
            return r;
          });
          manager.setBreakSeekInterceptor(data=>{
            if(data.seekFrom!==0 || data.seekTo!==20) throw Error();
            manager.setBreakSeekInterceptor(null);
          });
          c.start();
        "#,
        )
        .await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        let ctx = context();
        app.session
            .resolve_media(&ctx, &load("initial"))
            .await
            .unwrap();
        for (offset, expected) in [(5, None), (20, Some(vec![])), (20, None)] {
            let request =
                json!({"type":"SEEK","requestId":1,"relativeTime":offset,"breaks":["one"]});
            let (_, selection) = app
                .session
                .intercept_media_with_breaks(&ctx, Some("sender"), request)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(selection, expected);
        }
    }

    #[tokio::test]
    async fn embedded_ads_expose_separate_content_and_raw_clocks() {
        let (_server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance(), p=c.getPlayerManager();
          p.setMessageInterceptor("LOAD", r=>{
            if (r.media.contentId==="verify" && (p.getCurrentTimeSec()!==8 ||
                p.getRawCurrentTimeSec()!==15 || p.getDurationSec()!==45 ||
                !p.getBreakManager().getBreakById("mid").isWatched)) throw Error();
            r.media.breaks=[{id:"mid",position:8,isEmbedded:true,breakClipIds:["one"]}];
            r.media.breakClips=[{id:"one",duration:6}];
            r.media.contentUrl="https://media.example/test";
            return r;
          });
          c.start();
        "#,
        )
        .await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        let ctx = context();
        app.session
            .resolve_media(&ctx, &load("initial"))
            .await
            .unwrap();
        app.session
            .on_timeline_update(
                &ctx,
                PlaybackState {
                    player_state: vibecast_sdk::PlayerState::Playing,
                    current_time: 8.,
                    duration: Some(45.),
                    idle_reason: None,
                },
                15.,
            )
            .await;
        app.session
            .intercept_media(
                &ctx,
                None,
                json!({"type":"MEDIA_STATUS","status":[{
                    "mediaSessionId":1,"playerState":"PLAYING","currentTime":8.,
                    "breakStatus":{"breakId":"mid","breakClipId":"one","currentBreakClipTime":3.}
                }]}),
            )
            .await
            .unwrap();
        app.session
            .resolve_media(&ctx, &load("verify"))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn player_listener_failures_are_isolated_and_reported_once() {
        use vibecast_sdk::{IdleReason, PlayerState};
        let (_server, resolver) = fixture(r#"
          const f=cast.framework, c=f.CastReceiverContext.getInstance(), p=c.getPlayerManager();
          const seen=[];
          p.addEventListener("PLAYING", async () => { throw Error("listener"); });
          p.addEventListener("PLAYING", () => seen.push("playing"));
          p.addEventListener("ERROR", () => { throw Error("recursive"); });
          p.addEventListener(f.events.category.CORE, e => {
            if (e instanceof f.events.ErrorEvent && e instanceof f.events.Event)
              seen.push([e.type,e.detailedErrorCode,e.triggeredByEventType,e.error?.message,e.severity]);
            if (e.type==="MEDIA_FINISHED") seen.push(e.endedReason);
          });
          p.setMessageInterceptor("LOAD", r=>{
            if (r.media.contentId==="verify" && JSON.stringify(seen)!==JSON.stringify([
              ["ERROR",900,"PLAYING","listener",null], "playing",
              ["ERROR",100,null,null,2], "ERROR"
            ])) throw Error();
            r.media.contentUrl="https://media.example/test";
            return r;
          });
          c.start();
        "#).await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        let ctx = context();
        app.session
            .resolve_media(&ctx, &load("initial"))
            .await
            .unwrap();
        for player_state in [PlayerState::Playing, PlayerState::Idle, PlayerState::Idle] {
            app.session
                .on_playback_update(
                    &ctx,
                    PlaybackState {
                        player_state,
                        current_time: 2.,
                        duration: Some(8.),
                        idle_reason: (player_state == PlayerState::Idle)
                            .then_some(IdleReason::Error),
                    },
                )
                .await;
        }
        app.session
            .resolve_media(&ctx, &load("verify"))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn playback_events_report_buffer_edges_pause_and_natural_end() {
        use vibecast_sdk::{IdleReason, PlayerState::*};
        let (_server,resolver)=fixture(r#"
          const f=cast.framework, c=f.CastReceiverContext.getInstance(), p=c.getPlayerManager();
          const seen=[];
          p.addEventListener(f.events.EventType.ALL, e=>{
            if (e.type==="PLAYER_LOAD_COMPLETE") seen.push(e.media.contentId);
          });
          p.addEventListener(f.events.category.CORE, e=>{
            if (!(e instanceof f.events.Event)) throw Error();
            if(e.type==="BUFFERING") seen.push(e.isBuffering);
            if(e.type==="PAUSE") seen.push(e.currentMediaTime);
            if(e.type==="MEDIA_FINISHED") seen.push(e.endedReason);
          });
          p.setMessageInterceptor("LOAD",r=>{
            if(r.media.contentId==="verify" && seen.join()!=="true,false,initial,4,END_OF_STREAM") throw Error();
            r.media.contentUrl="https://media.example/test";
            return r;
          });
          c.start();
        "#).await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        let ctx = context();
        app.session
            .resolve_media(&ctx, &load("initial"))
            .await
            .unwrap();
        for (player_state, current_time) in [
            (Buffering, 0.),
            (Buffering, 0.),
            (Playing, 1.),
            (Paused, 4.),
            (Playing, 4.),
            (Idle, 8.),
            (Idle, 8.),
        ] {
            app.session
                .on_playback_update(
                    &ctx,
                    PlaybackState {
                        player_state,
                        current_time,
                        duration: Some(8.),
                        idle_reason: (player_state == Idle).then_some(IdleReason::Finished),
                    },
                )
                .await;
        }
        app.session
            .resolve_media(&ctx, &load("verify"))
            .await
            .unwrap();
    }

    #[test]
    fn receiver_stats_separate_elapsed_time_from_media_position() {
        let rt = rquickjs::Runtime::new().unwrap();
        let context = rquickjs::Context::full(&rt).unwrap();
        context.with(|ctx| {
            let data: String = ctx.eval(concat!(
                r#"(() => {
                  let clock=0;
                  const performance={now:()=>clock};
                  globalThis.__videoCounts=new WeakMap();
                "#,
                include_str!("stats.js"),
                r#"
                  const {begin,observe,snapshot}=__playbackStats;
                  begin();
                  const progress=[];
                  for (const [playerState,currentTime] of [
                    ["BUFFERING",0],["PLAYING",8],["PAUSED",5],
                    ["PAUSED",2],["PLAYING",9],["IDLE",10]
                  ]) {
                    observe({playerState,currentTime,duration:10,idleReason:"FINISHED"});
                    const sample=snapshot();
                    progress.push(sample.completionPercent);
                    sample.stateHistory[0].duration=-1;
                    sample.stateHistory.length=0;
                    clock+=1000;
                  }
                  const s=snapshot();
                  begin();
                  const next=snapshot();
                  for (let i=0;i<300;i++) {
                    observe({playerState:i%2?"PAUSED":"PLAYING"});
                    clock+=1000;
                  }
                  const last=snapshot();
                  return JSON.stringify([s.bufferingTime,s.absolutePlayTime,s.pauseTime,s.playTime,
                    s.stateHistory.map(e=>e.state),s.stateHistory.map(e=>e.duration),progress,
                    Number.isNaN(next.completionPercent),next.playTime,last.stateHistory.length,last.playTime]);
                })()"#
            )).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&data).unwrap(), json!([
                1,2,2,4,["buffering","playing","paused","playing","ended"],
                [1,1,2,1,1],[0,80,80,80,90,100],true,4,256,304
            ]));
        });
    }

    #[tokio::test]
    async fn receiver_idle_timeout_tracks_playback_transitions() {
        use vibecast_sdk::{PlaybackController, PlayerState};
        struct Probe(std::sync::atomic::AtomicBool);
        #[async_trait]
        impl PlaybackController for Probe {
            fn stop_application(&self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            async fn load(&self, _: PlaybackMedia) {}
            async fn play(&self) {}
            async fn pause(&self) {}
            async fn seek(&self, _: f64) {}
            async fn stop(&self) {
                panic!("expected application exit");
            }
        }
        for (disabled, state) in [
            (false, None),
            (false, Some(PlayerState::Idle)),
            (false, Some(PlayerState::Paused)),
            (true, Some(PlayerState::Idle)),
            (true, Some(PlayerState::Paused)),
        ] {
            let (_server, resolver) = fixture(&format!(
                r#"
              const c=cast.framework.CastReceiverContext.getInstance();
              let now=0;
              const clock=Date.now;
              Date.now=()=>now;
              c.addCustomMessageListener("urn:x-cast:test.clock", e=>{{
                if (e.data === "resume") {{
                  const start=clock();
                  Date.now=()=>299975 + clock()-start;
                }} else now=e.data;
              }});
              c.start({{disableIdleTimeout:{disabled}}});
            "#
            ))
            .await;
            let app = resolver
                .prepare("ABCDEF01", &Default::default())
                .await
                .unwrap();
            let probe = Arc::new(Probe(Default::default()));
            let ctx = context().with_playback_controller(probe.clone());
            let update = |player_state| {
                app.session.on_playback_update(
                    &ctx,
                    PlaybackState {
                        player_state,
                        current_time: 0.,
                        duration: None,
                        idle_reason: None,
                    },
                )
            };
            let advance = |time| {
                let app = &app;
                let ctx = &ctx;
                async move {
                    app.session
                        .on_message(ctx, &app.namespaces[0], &json!(time))
                        .await;
                }
            };
            let stopped = || probe.0.load(std::sync::atomic::Ordering::SeqCst);
            app.session.on_sender_connected(&ctx, "phone").await;
            let Some(state) = state else {
                // Leave the last 25 ms of the initial idle interval to the worker.
                app.session
                    .on_message(&ctx, &app.namespaces[0], &json!("resume"))
                    .await;
                tokio::time::timeout(std::time::Duration::from_secs(2), async {
                    while !stopped() {
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                })
                .await
                .unwrap();
                continue;
            };
            update(PlayerState::Playing).await;
            app.session.on_sender_disconnected(&ctx, "phone").await;
            advance(2_000_000).await;
            assert!(!stopped());
            let interval = if state == PlayerState::Paused {
                1_200_000
            } else {
                300_000
            };
            update(state).await;
            advance(2_000_000 + interval - 1_000).await;
            update(state).await;
            assert!(!stopped());
            advance(2_000_000 + interval).await;
            assert_eq!(stopped(), !disabled);
        }
    }

    #[tokio::test]
    async fn receiver_binds_application_data_and_promised_custom_player() {
        let (_server,resolver) = fixture(r#"
          const f=cast.framework, c=f.CastReceiverContext.getInstance(), p=c.getPlayerManager();
          const data={}, binder=new f.ui.PlayerDataBinder(data), types=f.ui.PlayerDataEventType;
          const seen=[], video=document.createElement("video");
          const removed=()=>seen.push("removed");
          binder.addEventListener(types.ANY_CHANGE,removed);
          binder.removeEventListener(types.ANY_CHANGE,removed);
          binder.addEventListener(types.APPLICATION_DATA_CHANGED,e=>{
            if (e instanceof f.ui.PlayerDataChangedEvent && e.field==="applicationData" &&
                e.value===data.applicationData) seen.push(e.value.id);
          });
          binder.addEventListener(types.MEDIA_CHANGED,e=>seen.push(e.value.contentId));
          c.setLastSenderDisconnectedHandler(()=>seen.push(c.getSenders().length));
          p.setMediaElement(new Promise(resolve=>setTimeout(()=>resolve(video),5)));
          p.setPlayerFactory(async config=>{
            if (seen.join()!=="ABCDEF01,0,logical" || config.url!=="logical") throw Error();
            let listener;
            return {
              setEventsListener(fn){listener=fn;},
              getCurrentTimeSec(){return 3;},
              async load(element,autoplay){
                if (element!==video || autoplay || globalThis.shaka || cast.player) throw Error();
                await listener(new f.PlayerInterface.Event(f.PlayerInterface.EventType.TIME_UPDATE));
                if (seen.at(-1)!==3) throw Error();
                element.src="https://media.example/custom";
              }
            };
          });
          p.addEventListener("TIME_UPDATE",e=>seen.push(e.currentMediaTime));
          c.start({skipPlayersLoad:true});
        "#).await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        let ctx = context();
        for sender in ["one", "two"] {
            app.session.on_sender_connected(&ctx, sender).await;
        }
        for sender in ["one", "two"] {
            app.session.on_sender_disconnected(&ctx, sender).await;
        }
        let media = app
            .session
            .resolve_media(&ctx, &load("logical"))
            .await
            .unwrap();
        assert_eq!(
            media.streams[0].source.as_url(),
            Some("https://media.example/custom")
        );
    }

    #[tokio::test]
    async fn selected_media_element_receives_registered_player_progress() {
        let (_server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance(), p=c.getPlayerManager();
          const audio=document.createElement("audio");
          let played=false;
          audio.addEventListener("timeupdate",()=>{
            played=audio.currentTime===5 && audio.duration===20 && !audio.paused;
          });
          p.setMediaElement(audio);
          p.setMessageInterceptor("LOAD",r=>{
            if(r.media.contentId==="second" && !played) throw Error();
            r.media.contentUrl="https://media.example/audio";
            return r;
          });
          c.start();
        "#,
        )
        .await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        let ctx = context();
        app.session
            .resolve_media(&ctx, &load("first"))
            .await
            .unwrap();
        app.session
            .on_playback_update(
                &ctx,
                PlaybackState {
                    player_state: vibecast_sdk::PlayerState::Playing,
                    current_time: 5.,
                    duration: Some(20.),
                    idle_reason: None,
                },
            )
            .await;
        app.session
            .resolve_media(&ctx, &load("second"))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn receiver_readiness_and_namespaces_follow_the_application_lifecycle() {
        let (_server, resolver) = fixture(r#"
          const f=cast.framework, c=f.CastReceiverContext.getInstance(), s=f.system;
          const p=c.getPlayerManager(), ns="urn:x-cast:test.ready";
          if (c.isSystemReady() || c.getSystemState()!==s.SystemState.NOT_STARTED ||
              c.getDeviceInformation() || c.getApplicationData() || c.getDeviceCapabilities())
            throw Error();
          const seen=[];
          const removed=()=>seen.push("removed");
          p.addEventListener("READY", removed);
          c.addEventListener(s.EventType.READY, async event=>{
            if (!c.isSystemReady() || c.getSystemState()!==s.SystemState.READY ||
                !(event instanceof s.Event) || !(event instanceof s.ReadyEvent) ||
                !(event.data instanceof s.ApplicationData) || event.data.id!=="ABCDEF01" ||
                !(c.getApplicationData() instanceof s.ApplicationData) ||
                !event.data.namespaces.includes("urn:x-cast:test.declared") ||
                c.getVisibilityState()!==s.VisibilityState.UNKNOWN ||
                c.getStandbyState()!==s.StandbyState.UNKNOWN || document.hidden ||
                c.getDeviceInformation()[s.DeviceInformation.MODEL_NAME]!=="Chromecast" ||
                c.getDeviceCapabilities()[s.DeviceCapabilities.IS_DV_SUPPORTED]!==false ||
                !c.getApplicationData().namespaces.includes("urn:x-cast:test.declared")) throw Error();
            event.data.namespaces.length=0;
            event.data.id="edited";
            if (c.getApplicationData().id!=="ABCDEF01" || !c.getApplicationData().namespaces.length)
              throw Error("launch data mutation leaked");
            await new Promise(resolve=>setTimeout(resolve,10));
            seen.push(event.type);
            c.addCustomMessageListener(ns, removed);
            c.addCustomMessageListener(ns, e=>seen.push(e.data.value));
            c.addCustomMessageListener(ns, e=>seen.push(e.type));
            c.removeCustomMessageListener(ns,removed);
          });
          c.addEventListener(s.EventType.SENDER_CONNECTED, e=>seen.push(c.getSender(e.senderId).id));
          c.addEventListener(s.EventType.SENDER_DISCONNECTED, e=>{
            if (!c.getSender(e.senderId)) seen.push(e.reason);
          });
          p.setMessageInterceptor("LOAD", r=>{
            if (seen.join()!=="READY,a,42,message,UNKNOWN") throw Error();
            r.media.contentUrl="https://media.example/ok";
            return r;
          });
          c.start({customNamespaces:{"urn:x-cast:test.declared":s.MessageType.JSON}});
        "#).await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        assert!(app
            .namespaces
            .iter()
            .any(|ns| ns == "urn:x-cast:test.ready"));
        let ctx = context();
        app.session.on_sender_connected(&ctx, "a").await;
        let message = json!({"value":42});
        app.session
            .on_message(&ctx, "urn:x-cast:test.ready", &message)
            .await;
        app.session.on_sender_disconnected(&ctx, "a").await;
        app.session.resolve_media(&ctx, &load("id")).await.unwrap();
    }

    #[tokio::test]
    async fn module_bootstrap_can_await_fetch_and_change_same_document_history() {
        let (server, resolver) = page(
            r#"<script type="module">
          const response=await fetch("/settings");
          history.replaceState({page:1},"","/view/");
          history.pushState({page:2},"","next");
          if (location.pathname!=="/view/next" || history.length!==2 ||
              history.state.page!==2 || !(document.body instanceof Node)) throw Error("history");
          const context=cast.framework.CastReceiverContext.getInstance();
          context.addCustomMessageListener(await response.text(),()=>{});
          context.start();
        </script>"#,
        )
        .await;
        Mock::given(path("/settings"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string("urn:x-cast:fixture.bootstrap"),
            )
            .expect(1)
            .mount(&server)
            .await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        assert_eq!(app.namespaces, ["urn:x-cast:fixture.bootstrap"]);
    }

    #[tokio::test]
    async fn legacy_manager_bootstraps_from_script_url_and_keeps_media_bus_internal() {
        let (server, resolver) =
            page(r#"<script id="loader" src="/scripts/bootstrap.js"></script>"#).await;
        Mock::given(path("/scripts/bootstrap.js"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"
          const el=document.getElementById("loader");
          if(!location.hostname || !performance.timing.responseStart ||
             el.src!==location.origin+"/scripts/bootstrap.js" || !el.parentElement)
            throw Error("bootstrap");
          const mgr=cast.receiver.CastReceiverManager.getInstance();
          const display=cast.receiver.CastReceiverManager.DeviceCapabilities.DISPLAY_SUPPORTED;
          if(!mgr.getDeviceCapabilities()[display]) throw Error("no display");
          mgr.getCastMessageBus(cast.receiver.media.MEDIA_NAMESPACE,"JSON");
          cast.receiver.CommandAndControlManager.getInstance().onLoadByEntity=()=>{};
          mgr.onReady=()=>mgr.getCastMessageBus("urn:x-cast:test.ready",cast.receiver.CastMessageBus.MessageType.STRING);
          mgr.start();
        "#,
            ))
            .mount(&server)
            .await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        assert_eq!(app.namespaces, ["urn:x-cast:test.ready"]);
        assert_eq!(app.session.string_namespaces(), app.namespaces);
    }

    #[tokio::test]
    async fn legacy_bus_can_play_an_element_from_a_post_and_follow_player_updates() {
        use vibecast_sdk::{PlaybackController, PlayerState};
        use wiremock::matchers::{body_string, method};
        let (server,resolver) = fixture(r#"
          const mgr=cast.receiver.CastReceiverManager.getInstance();
          const bus=mgr.getCastMessageBus("urn:x-cast:remote","JSON");
          const video=document.createElement("VIDEO");
          const sizes=[], player=cast.framework.CastReceiverContext.getInstance().getPlayerManager();
          let snapshot;
          video.onresize=()=>{
            snapshot ??= video.getVideoPlaybackQuality();
            sizes.push(video.videoWidth+"x"+video.videoHeight);
          };
          bus.onMessage=async e=>{
            if (e.data.key==="objects") {
              if (sizes.join()!=="640x360,1280x720") throw Error("resize sequence");
              const q = video.getVideoPlaybackQuality();
              if (!(q instanceof VideoPlaybackQuality) || q === snapshot ||
                  Reflect.set(q,"totalVideoFrames",0) || snapshot.totalVideoFrames!==100 ||
                  q.totalVideoFrames!==150 || q.droppedVideoFrames!==3 ||
                  q.corruptedVideoFrames!==1 || player.getStats().droppedFrames!==3)
                throw Error("frame counters");
              for (const byte of [1,2]) {
                const url=URL.createObjectURL(new Blob([new Uint8Array([byte])],{type:"audio/wav"}));
                await new Audio(url).play();
                URL.revokeObjectURL(url);
              }
              return;
            }
            if(!mgr.isSystemReady() || !video.canPlayType('video/mp4; codecs="avc1.42001E"'))
              throw Error("not ready");
            const reply=await fetch("/resolve",{method:"POST",body:e.data.key});
            if (reply.headers.get("set-cookie") || !reply.headers.get("content-type")) throw Error("headers");
            video.src=await reply.text();
            video.currentTime=4;
            video.onplaying=()=>{
              const status=mgr.getCastMessageBus("urn:x-cast:com.google.cast.media","JSON");
              const metadata={title:"Late title",subtitle:"Series",images:[{}, {url:"https://cdn.example/cover"}]};
              status.broadcast({type:"MEDIA_STATUS",status:[{media:{contentId:"item",metadata}}]});
              if (video.currentTime===5 && video.duration===60) video.pause();
            };
            await video.play();
          };
          mgr.start();
        "#).await;
        Mock::given(method("POST"))
            .and(path("/resolve"))
            .and(body_string("sample"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("set-cookie", "private=value")
                    .set_body_string("/asset?mime=video%2Fmp4&access=private"),
            )
            .expect(1)
            .mount(&server)
            .await;
        struct Player(
            tokio::sync::mpsc::UnboundedSender<PlaybackMedia>,
            tokio::sync::Notify,
            tokio::sync::mpsc::UnboundedSender<(String, MediaMetadata)>,
        );
        #[async_trait]
        impl PlaybackController for Player {
            async fn load(&self, media: PlaybackMedia) {
                self.0.send(media).unwrap();
            }
            async fn update_metadata(&self, id: String, meta: MediaMetadata) {
                self.2.send((id, meta)).unwrap();
            }
            async fn pause(&self) {
                self.1.notify_one();
            }
            async fn play(&self) {
                panic!("unexpected play");
            }
            async fn seek(&self, _: f64) {
                panic!("unexpected seek");
            }
            async fn stop(&self) {
                panic!("unexpected stop");
            }
        }
        let (tx, mut received) = tokio::sync::mpsc::unbounded_channel();
        let (updates, mut metadata) = tokio::sync::mpsc::unbounded_channel();
        let player = Arc::new(Player(tx, Default::default(), updates));
        let mut ctx = context().with_playback_controller(player.clone());
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        app.session
            .on_message(&ctx, &app.namespaces[0], &json!({"key":"sample"}))
            .await;
        let media = received.try_recv().unwrap();
        assert_eq!(
            media.streams[0].source.as_url().unwrap(),
            format!("{}/asset?mime=video%2Fmp4&access=private", server.uri())
        );
        assert_eq!(media.streams[0].content_type, "video/mp4");
        let content_id = media.content_id.unwrap();
        assert!(!content_id.contains("private"));
        assert_eq!(media.start_time, 4.0);
        for (width, height, total, dropped) in
            [(640, 360, 100, 2), (640, 360, 100, 2), (1280, 720, 150, 3)]
        {
            ctx.video_quality = Some(vibecast_sdk::VideoPlaybackQuality {
                load_id: 1,
                total_video_frames: total,
                dropped_video_frames: dropped,
                corrupted_video_frames: Some(1),
            });
            ctx.video_info = Some(vibecast_sdk::VideoInformation {
                width,
                height,
                hdr_type: vibecast_sdk::HdrType::Sdr,
            });
            app.session
                .on_playback_update(
                    &ctx,
                    PlaybackState {
                        player_state: PlayerState::Playing,
                        current_time: 5.0,
                        duration: Some(60.0),
                        idle_reason: None,
                    },
                )
                .await;
        }
        tokio::time::timeout(std::time::Duration::from_secs(1), player.1.notified())
            .await
            .unwrap();
        let (id, meta) = metadata.try_recv().unwrap();
        assert_eq!(id, content_id);
        assert_eq!(meta.title.as_deref(), Some("Late title"));
        assert_eq!(meta.subtitle.as_deref(), Some("Series"));
        assert_eq!(meta.images.len(), 1);
        assert_eq!(meta.images[0].url, "https://cdn.example/cover");
        app.session
            .on_message(&ctx, &app.namespaces[0], &json!({"key":"objects"}))
            .await;
        for byte in [1, 2] {
            let item = received.try_recv().unwrap();
            assert!(!item.content_id.unwrap().contains("blob:"));
            let vibecast_sdk::StreamSource::InlineMedia(body) = &item.streams[0].source else {
                panic!("missing body")
            };
            assert_eq!(body.0.as_ref(), &[byte]);
        }
        assert!(received.try_recv().is_err());
    }

    #[tokio::test]
    async fn text_decoder_preserves_split_sequences_and_view_boundaries() {
        let (_server, resolver) = fixture(
            r#"
          const decoder = new TextDecoder("utf8");
          const bytes = new Uint8Array([0,239,187,191,195,165,255]);
          if (decoder.decode(new DataView(bytes.buffer,1,4),{stream:true}) !== "" ||
              decoder.decode(bytes.subarray(5)) !== "å�") throw Error();
          if (new TextDecoder("utf-8",{ignoreBOM:true}).decode(bytes.subarray(1,4)) !== "\ufeff") throw Error();
          const strict = new TextDecoder("utf-8",{fatal:true});
          strict.decode(bytes.subarray(4,5),{stream:true});
          try { strict.decode(); throw Error(); } catch (e) { if (!(e instanceof TypeError)) throw e; }
          if (atob(" AP8 ") !== "\x00\xff" || btoa("\x00\xff") !== "AP8=") throw Error();
          cast.framework.CastReceiverContext.getInstance().start();
        "#,
        )
        .await;
        resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn web_crypto_ctr_preserves_nonce_and_key_permissions() {
        let script = r#"
          async function check() {
            async function rejects(promise,name) {
              try { await promise; } catch(e) { if (e.name===name) return; throw e; }
              throw Error("unexpected success");
            }
            // Reference ciphertext from Node Web Crypto, including a partial final block.
            for (const [size,length,expected] of [
              [16,128,"P1uMyeqFWgr6c0fSPo1mTmbpS9Tviiw7iEz6Wco0Ky5Y4vw="],
              [24,64,"sT202h9xi8aQR5fIK88tMpO6r/s1++c5wXxqwi7s8Y97ifA="],
              [32,5,"rNrOgHijKxoYK/pJh8oTRykVvkoez9y+PgI4EaErtsdRWQE="]
            ]) {
              const raw = new Uint8Array(size+2);
              raw[0]=1;
              const key = await crypto.subtle.importKey("raw",new DataView(raw.buffer,1,size),
                "aes-ctr",false,["decrypt","encrypt"]);
              raw.fill(42);
              if (!(key instanceof CryptoKey) || key.type!=="secret" || key.extractable ||
                  key.algorithm.length!==size*8 || key.algorithm.name!=="AES-CTR") throw Error("key");
              const params={name:"AES-CTR",counter:new Uint8Array(16).fill(255),length};
              const data=new Uint8Array(37);
              data[0]=1;
              const encrypted=await crypto.subtle.encrypt(params,key,data.subarray(1,36));
              if (new Uint8Array(encrypted).toBase64()!==expected) throw Error("ciphertext");
              const clear=await crypto.subtle.decrypt(params,key,encrypted);
              if (clear.byteLength!==35 || new Uint8Array(clear).some(Boolean)) throw Error("plaintext");
            }
            const subtle=crypto.subtle, params={name:"AES-CTR",counter:new Uint8Array(16),length:1};
            const key=await subtle.importKey("raw",new Uint8Array(16),params,false,["encrypt"]);
            await rejects(subtle.decrypt(params,key,new Uint8Array(1)),"InvalidAccessError");
            await rejects(subtle.encrypt(params,key,new Uint8Array(33)),"OperationError");
            await rejects(subtle.encrypt({...params,counter:new Uint8Array(15)},key,new Uint8Array(1)),"OperationError");
            await rejects(subtle.importKey("raw",new Uint8Array(15),params,false,["encrypt"]),"DataError");
            await rejects(subtle.importKey("raw",new Uint8Array(16),params,false,["sign"]),"SyntaxError");
          }
          if (typeof window==="undefined") {
            check().then(()=>postMessage(true),()=>postMessage(false));
          } else {
            const c=cast.framework.CastReceiverContext.getInstance();
            c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
              await check();
              const worker=new Worker("/worker.js");
              await new Promise((resolve,reject)=>{
                worker.onerror=reject;
                worker.onmessage=({data})=>data?resolve():reject(Error());
              });
              worker.terminate();
              r.media.contentUrl="https://cdn.example/ok";
              return r;
            });
            c.start();
          }
        "#;
        let (server, resolver) = fixture(script).await;
        Mock::given(path("/worker.js"))
            .respond_with(ResponseTemplate::new(200).set_body_string(script))
            .mount(&server)
            .await;
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        let result = session
            .resolve_media(&context(), &load("logical"))
            .await
            .unwrap();
        assert_eq!(
            result.streams[0].source.as_url(),
            Some("https://cdn.example/ok")
        );
    }

    #[tokio::test]
    async fn random_values_fill_only_the_selected_integer_view() {
        let (_server, resolver) = fixture(
            r#"
          const data = new Uint8Array(65538).fill(42);
          const view = new Uint16Array(data.buffer,2,32768);
          Object.defineProperty(view,"byteOffset",{value:0});
          if (crypto.getRandomValues(view) !== view || data[0] !== 42 || data[1] !== 42 ||
              !view.some(n=>n!==0x2a2a)) throw Error("wrong range");
          const first = data.slice();
          crypto.getRandomValues(view);
          if (data.every((v,i)=>v===first[i])) throw Error("repeated output");
          for (const [value,name] of [
            [data,"QuotaExceededError"],[new DataView(data.buffer),"TypeMismatchError"],
            [new Float32Array(2),"TypeMismatchError"],[data.buffer,"TypeError"],
            [new Uint8Array(new SharedArrayBuffer(16)),"TypeError"]
          ]) {
            try { crypto.getRandomValues(value); throw Error("accepted"); }
            catch (e) { if (e.name !== name) throw e; }
          }
          crypto.getRandomValues(new Uint8Array(0));
          crypto.getRandomValues(new BigUint64Array(2));
          cast.framework.CastReceiverContext.getInstance().start();
        "#,
        )
        .await;
        resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn text_encoder_writes_only_complete_utf8_sequences() {
        let (_server, resolver) = fixture(
            r#"
          const encoder = new TextEncoder();
          if (encoder.encoding !== "utf-8" || encoder.encode().length ||
              encoder.encode("å\ud800").join() !== "195,165,239,191,189") throw Error();
          const dest = new Uint8Array(8).fill(42);
          const partial = encoder.encodeInto("a😀ö",dest.subarray(1,7));
          if (partial.read !== 3 || partial.written !== 5 ||
              dest.join() !== "42,97,240,159,152,128,42,42") throw Error();
          cast.framework.CastReceiverContext.getInstance().start();
        "#,
        )
        .await;
        resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn fetch_reads_before_eof_and_releases_unfinished_transfers() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut line = String::new();
                while socket.read_line(&mut line).await.unwrap() > 2 {
                    line.clear();
                }
                // Never send the terminating chunk. The client must close the connection.
                socket.get_mut().write_all(
                    b"HTTP/1.1 200 OK\r\nAccess-Control-Allow-Origin: *\r\nTransfer-Encoding: chunked\r\n\r\n1\r\n\xff\r\n",
                ).await.unwrap();
                let eof = tokio::time::timeout(std::time::Duration::from_secs(3), socket.read_u8())
                    .await
                    .unwrap()
                    .unwrap_err();
                assert_eq!(eof.kind(), std::io::ErrorKind::UnexpectedEof);
            }
        });
        let (_origin, resolver) = fixture(
            &r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            for (const abort of [false,true]) {
              const ac=new AbortController();
              const res=await fetch("http://ADDR/live",{signal:ac.signal});
              const reader=res.body.getReader();
              if (res.bodyUsed || !res.body.locked) throw Error();
              let locked=false;
              try { res.clone(); } catch (e) { locked=e instanceof TypeError; }
              if (!locked || (await reader.read()).value[0]!==255 || !res.bodyUsed) throw Error();
              if (abort) {
                const pending=reader.read();
                ac.abort("stop");
                if (await pending.catch(e=>e)!=="stop") throw Error();
              } else await reader.cancel();
            }
            const blob=new Blob(["abc"]);
            const res=await fetch(URL.createObjectURL(blob));
            const reader=res.body.getReader({mode:"byob"});
            const first=await reader.read(new Uint8Array(8));
            if (first.value.length!==3 || !(await reader.read(new Uint8Array(1))).done ||
                await blob.text()!=="abc") throw Error();
            r.media.contentUrl="https://media.example/stream";
            return r;
          });
          c.start();
        "#
            .replace("ADDR", &addr.to_string()),
        )
        .await;
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        let media = session
            .resolve_media(&context(), &load("live"))
            .await
            .unwrap();
        assert_eq!(
            media.streams[0].source.as_url(),
            Some("https://media.example/stream")
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn fresh_media_is_reused_within_a_document_without_replaying_credentials_or_ranges() {
        let (server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            const read=async (path,options)=>{
              const response=await fetch(path,options);
              if(response.status!==200 || !response.url.endsWith(path) ||
                 response.headers.get("content-type")!=="video/mp4") throw Error("metadata");
              const data=new Uint8Array(await response.arrayBuffer());
              if(data.length!==72000 || data[71999]!==255) throw Error("bytes");
              data[71999]=0;
            };
            await Promise.all(Array.from({length:48},()=>read("/clip")));
            for(let i=0;i<34;i++) {
              const data=await new Promise((resolve,reject)=>{
                const x=new XMLHttpRequest();
                x.open("GET","/clip");
                x.responseType="arraybuffer";
                x.onload=()=>resolve(new Uint8Array(x.response));
                x.onerror=reject;
                x.send();
              });
              if(data[71999]!==255) throw Error("mutable cache");
            }
            await read("/clip");
            await read("/clip",{cache:"no-store"});
            await read("/clip",{cache:"reload"});
            await read("/clip",{cache:"only-if-cached"});
            if((await fetch("/clip",{method:"POST"})).status!==204) throw Error("post");
            if(await fetch("/clip",{cache:"only-if-cached"}).then(()=>true,()=>false))
              throw Error("stale after write");
            await read("/clip");
            for(let i=0;i<2;i++) {
              const redirected=await fetch("/redirect");
              if(!redirected.redirected || !redirected.url.endsWith("/clip") ||
                 (await redirected.arrayBuffer()).byteLength!==72000) throw Error("redirect");
              if((await (await fetch("/manifest")).text())!=="<MPD/>") throw Error("manifest");
            }
            const partial=await fetch("/clip",{headers:{Range:"bytes=0-1"}});
            if(partial.status!==206 || (await partial.arrayBuffer()).byteLength!==2)
              throw Error("range");
            for(const path of ["/vary","/stale","/private","/cookie"]) {
              await Promise.all([read(path),read(path)]);
            }
            await read("/clip");
            r.media.contentUrl="https://cdn.example/ok";
            return r;
          });
          c.start();
        "#,
        )
        .await;
        Mock::given(path("/clip"))
            .and(wiremock::matchers::header("range", "bytes=0-1"))
            .respond_with(ResponseTemplate::new(206).set_body_bytes(vec![1, 2]))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(path("/clip"))
            .and(wiremock::matchers::method("POST"))
            .respond_with(ResponseTemplate::new(204))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(path("/redirect"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", "/clip"))
            .expect(4)
            .mount(&server)
            .await;
        Mock::given(path("/manifest"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_bytes(b"<MPD/>".to_vec())
                    .insert_header("content-type", "application/dash+xml")
                    .insert_header("cache-control", "max-age=600"),
            )
            .expect(4)
            .mount(&server)
            .await;
        for (route, key, value, hits) in [
            // Per document: initial, bypass, reload, post-invalidation, two redirects, cookie.
            ("/clip", "cache-control", "max-age=600", 14),
            ("/vary", "vary", "Origin", 4),
            ("/stale", "cache-control", "no-cache, max-age=60", 4),
            ("/private", "cache-control", "no-store", 4),
            ("/cookie", "set-cookie", "session=abc; Path=/", 4),
        ] {
            let mut response = ResponseTemplate::new(200)
                .set_body_bytes(vec![255; 72000])
                .insert_header("content-type", "video/mp4")
                .insert_header(key, value);
            if key != "cache-control" {
                response = response.insert_header("cache-control", "max-age=600");
            }
            Mock::given(path(route))
                .respond_with(response)
                .expect(hits)
                .mount(&server)
                .await;
        }
        for _ in 0..2 {
            let session = resolver
                .prepare("ABCDEF01", &Default::default())
                .await
                .unwrap()
                .session;
            let result = session
                .resolve_media(&context(), &load("logical"))
                .await
                .unwrap();
            assert_eq!(
                result.streams[0].source.as_url().unwrap(),
                "https://cdn.example/ok"
            );
        }
    }

    #[tokio::test]
    async fn binary_fetch_and_xhr_preserve_views_blobs_and_invalid_utf8() {
        use wiremock::matchers::{header, method};
        let (server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            const empty=await fetch("/empty");
            if (empty.body!==null || await empty.text()!=="" || empty.bodyUsed ||
                (await empty.clone().arrayBuffer()).byteLength) throw Error();
            const res=await fetch("/bytes");
            res.body.getReader().releaseLock();
            const copy=res.clone();
            const buf=await res.arrayBuffer();
            if (!res.bodyUsed || copy.bodyUsed || buf.byteLength!==3000000) throw Error();
            let consumed=false;
            try { await res.text(); } catch { consumed=true; }
            if (!consumed) throw Error();
            const data=new Uint8Array(buf);
            if (data[2999999]!==255 || data[4]!==128) throw Error();
            data[4]=42;
            const blob=await copy.blob();
            if (blob.type!=="application/octet-stream" || blob.size!==3000000) throw Error();
            const part=blob.slice(2,5);
            const view=new Uint8Array([0,255,1,0]).subarray(1,3);
            const request=new Blob(["å",part,view], {type:"application/octet-stream"});
            view[0]=0;
            const bytes=await new Promise((resolve,reject)=>{
              const x=new XMLHttpRequest();
              x.open("POST","/upload");
              x.responseType="blob";
              x.onerror=reject;
              x.onload=()=>resolve(x.response.arrayBuffer());
              x.send(request);
            });
            const result=await fetch("/view",{method:"POST",body:new DataView(bytes,1,2)});
            r.media.contentUrl=await result.text();
            return r;
          });
          c.start();
        "#,
        )
        .await;
        Mock::given(path("/empty"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        let mut bytes = vec![0xff; 3_000_000];
        bytes[2..5].copy_from_slice(&[0, 254, 128]);
        Mock::given(path("/bytes"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_bytes(bytes)
                    .insert_header("content-type", "application/octet-stream"),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/upload"))
            .and(header("content-type", "application/octet-stream"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![9, 255, 0, 9]))
            .mount(&server)
            .await;
        Mock::given(path("/view"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string("https://media.example/stream"),
            )
            .mount(&server)
            .await;
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        let media = session
            .resolve_media(&context(), &load("binary"))
            .await
            .unwrap();
        assert_eq!(
            media.streams[0].source.as_url(),
            Some("https://media.example/stream")
        );
        let requests = server.received_requests().await.unwrap();
        let body = |p: &str| &requests.iter().find(|r| r.url.path() == p).unwrap().body;
        assert_eq!(body("/upload"), &[195, 165, 0, 254, 128, 255, 1]);
        assert_eq!(body("/view"), &[255, 0]);
    }

    #[tokio::test]
    async fn single_range_reads_check_origin_and_header_visibility() {
        use wiremock::matchers::{header, method};
        let cdn = MockServer::start().await;
        let script = r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            const name=r.media.contentId;
            const range=name==="multiple"?"bytes=1-2,4-5":"bytes=1-2";
            const res=await fetch("CDN/"+name,{headers:{Range:range}});
            const visible=res.headers.get("Content-Range");
            if (visible !== (name==="open" ? "bytes 1-2/3" : null)) throw Error();
            if (res.status!==206 || new Uint8Array(await res.arrayBuffer())[1]!==255) throw Error();
            r.media.contentUrl="https://media.example/stream";
            return r;
          });
          c.start();
        "#
        .replace("CDN", &cdn.uri());
        let (_server, resolver) = fixture(&script).await;
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        for name in ["open", "hidden", "denied"] {
            let mut response = ResponseTemplate::new(206)
                .insert_header("content-range", "bytes 1-2/3")
                .set_body_bytes(vec![0, 255]);
            if name != "denied" {
                response = response.insert_header("access-control-allow-origin", "*");
            }
            if name == "open" {
                response = response.insert_header("access-control-expose-headers", "Content-Range");
            }
            Mock::given(method("GET"))
                .and(path(format!("/{name}")))
                .and(header("range", "bytes=1-2"))
                .respond_with(response)
                .expect(1)
                .mount(&cdn)
                .await;
            assert_eq!(
                session.resolve_media(&context(), &load(name)).await.is_ok(),
                name != "denied"
            );
        }
        assert!(session
            .resolve_media(&context(), &load("multiple"))
            .await
            .is_err());
        assert_eq!(cdn.received_requests().await.unwrap().len(), 3);
    }

    #[tokio::test]
    async fn cancellation_releases_request_slots_and_stale_bytes_cannot_complete_a_reused_xhr() {
        let (server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            const controller=new AbortController();
            const req=new Request("/slow",{signal:controller.signal});
            const requests=Array.from({length:12},()=>fetch(req).catch(e=>e));
            controller.abort("stopped");
            controller.abort("ignored");
            if ((await Promise.all(requests)).some(e=>e!=="stopped")) throw Error();
            if ((await fetch(req).catch(e=>e))!=="stopped") throw Error();
            const burst=await Promise.all(Array.from({length:12},async ()=>{
              const response=await fetch("/small");
              return response.text();
            }));
            if (burst.some(value=>value!=="done")) throw Error();
            for(const index of [0,1]) {
              const stop=new AbortController();
              const pair=[0,1].map(i=>fetch("/pair",i===index?{signal:stop.signal}:{})
                .then(response=>response.text()).catch(e=>e));
              stop.abort("cancelled");
              const values=await Promise.all(pair);
              if(values[index]!=="cancelled" || values[1-index]!=="done") throw Error();
            }
            const xhr=new XMLHttpRequest();
            const events=[];
            for(const type of ["abort","loadend","timeout","load","error"])
              xhr.addEventListener(type,()=>events.push(type));
            const send=(url,timeout)=>new Promise(resolve=>{
              xhr.open("GET",url);
              xhr.responseType="arraybuffer";
              xhr.timeout=timeout;
              xhr.onloadend=resolve;
              xhr.send();
            });
            await send("/slow",20);
            if(xhr.status!==0 || xhr.response!==null || xhr.readyState!==4) throw Error();
            xhr.onprogress=()=>xhr.abort();
            await send("/binary",0);
            if(xhr.status!==0 || xhr.response!==null || xhr.readyState!==0) throw Error();
            xhr.onprogress=null;
            await send("/binary",0);
            if (events.join()!=="timeout,loadend,abort,loadend,load,loadend" ||
                new Uint8Array(xhr.response)[0]!==255) throw Error();
            r.media.contentUrl="https://media.example/stream";
            return r;
          });
          c.start();
        "#,
        )
        .await;
        Mock::given(path("/slow"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(std::time::Duration::from_secs(2))
                    .set_body_bytes(vec![1]),
            )
            .mount(&server)
            .await;
        Mock::given(path("/binary"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![255; 200000]))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(path("/small"))
            .respond_with(ResponseTemplate::new(200).set_body_string("done"))
            .expect(12)
            .mount(&server)
            .await;
        // An abort can race delivery to the server. Both surviving readers must finish.
        Mock::given(path("/pair"))
            .respond_with(ResponseTemplate::new(200).set_body_string("done"))
            .expect(2..=4)
            .mount(&server)
            .await;
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        let media = session
            .resolve_media(&context(), &load("cancel"))
            .await
            .unwrap();
        assert_eq!(
            media.streams[0].source.as_url(),
            Some("https://media.example/stream")
        );
    }

    #[tokio::test]
    async fn credentialed_binary_post_skips_options_but_checks_the_actual_response() {
        use wiremock::matchers::{body_bytes, header, method};
        let cdn = MockServer::start().await;
        let (server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            const result=await fetch(r.media.contentId, {
              method:"POST", credentials:"include", body:Uint8Array.of(0,255)
            });
            r.media.contentUrl=await result.text();
            return r;
          });
          c.start();
        "#,
        )
        .await;
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        for (route, origin, allowed) in [
            ("/valid", server.uri(), true),
            ("/wildcard", "*".into(), false),
        ] {
            Mock::given(method("POST"))
                .and(path(route))
                .and(body_bytes(vec![0, 255]))
                .and(header("origin", server.uri().as_str()))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("access-control-allow-origin", origin.as_str())
                        .insert_header("access-control-allow-credentials", "true")
                        .set_body_string("https://media.example/stream"),
                )
                .expect(1)
                .mount(&cdn)
                .await;
            let response = session
                .resolve_media(&context(), &load(&format!("{}{route}", cdn.uri())))
                .await;
            assert_eq!(response.is_ok(), allowed);
        }
        assert_eq!(cdn.received_requests().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn xhr_preflights_explicit_content_type_and_exposes_loading_state() {
        use wiremock::matchers::{body_string, header, method};
        let other = MockServer::start().await;
        let (server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",r=>new Promise((resolve,reject)=>{
            const x=new XMLHttpRequest();
            let partial=false;
            x.open("POST",r.media.contentId);
            x.setRequestHeader("Content-Type","application/x-www-form-urlencoded");
            x.onreadystatechange=()=>{if(x.readyState===3 && x.responseText.length) partial=true};
            x.onerror=reject;
            x.onload=()=>{
              if (!partial || x.status!==201) return reject();
              r.media.contentUrl=x.responseText;
              resolve(r);
            };
            x.send("key=some+value");
          }));
          c.start();
        "#,
        )
        .await;
        Mock::given(method("POST"))
            .and(path("/session"))
            .and(header("origin", server.uri().as_str()))
            .and(header("content-type", "application/x-www-form-urlencoded"))
            .and(body_string("key=some+value"))
            .respond_with(
                ResponseTemplate::new(201).set_body_string("https://media.example/stream"),
            )
            .expect(1)
            .mount(&server)
            .await;
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        assert!(session
            .resolve_media(&context(), &load(&other.uri()))
            .await
            .is_err());
        let requests = other.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "OPTIONS");
        let media = session
            .resolve_media(&context(), &load("/session"))
            .await
            .unwrap();
        assert_eq!(
            media.streams[0].source.as_url(),
            Some("https://media.example/stream")
        );
    }

    #[tokio::test]
    async fn authorization_requires_explicit_cors_permission_and_stays_on_origin() {
        use wiremock::matchers::{header, method};
        let api = MockServer::start().await;
        let script = r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            const res=await fetch("API/"+r.media.contentId,{
              method:"POST", headers:{Authorization:"Bearer fixture"}, body:"{}"
            });
            if (!res.ok) throw Error();
            r.media.contentUrl=await res.text();
            return r;
          });
          c.start();
        "#
        .replace("API", &api.uri());
        let (server, resolver) = fixture(&script).await;
        for (route, allowed) in [
            ("/blocked", "*"),
            ("/start", "Authorization"),
            ("/next", "Authorization"),
        ] {
            Mock::given(method("OPTIONS"))
                .and(path(route))
                .and(header("access-control-request-headers", "authorization"))
                .respond_with(
                    ResponseTemplate::new(204)
                        .insert_header("access-control-allow-origin", "*")
                        .insert_header("access-control-allow-methods", "POST")
                        .insert_header("access-control-allow-headers", allowed),
                )
                .expect(1)
                .mount(&api)
                .await;
        }
        for (route, to) in [
            ("/start", "/next".to_owned()),
            ("/next", format!("{}/final", server.uri())),
        ] {
            Mock::given(method("POST"))
                .and(path(route))
                .and(header("authorization", "Bearer fixture"))
                .respond_with(
                    ResponseTemplate::new(307)
                        .insert_header("access-control-allow-origin", "*")
                        .insert_header("location", to.as_str()),
                )
                .expect(1)
                .mount(&api)
                .await;
        }
        Mock::given(method("POST"))
            .and(path("/final"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("access-control-allow-origin", "*")
                    .set_body_string("https://cdn.example/movie.mp4"),
            )
            .expect(1)
            .mount(&server)
            .await;
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        assert!(session
            .resolve_media(&context(), &load("blocked"))
            .await
            .is_err());
        session
            .resolve_media(&context(), &load("start"))
            .await
            .unwrap();
        let requests = api.received_requests().await.unwrap();
        assert_eq!(requests.len(), 5);
        assert!(requests
            .iter()
            .filter(|r| r.method == "OPTIONS")
            .all(|r| !r.headers.contains_key("authorization")));
        assert!(server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|r| !r.headers.contains_key("authorization")));
    }

    #[tokio::test]
    async fn xhr_preserves_query_and_checks_preflight_before_sending_headers() {
        use wiremock::matchers::{header, method};
        let catalog = MockServer::start().await;
        let script = r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",r=>new Promise((resolve,reject)=>{
            const x=new XMLHttpRequest();
            x.open("GET","CATALOG/"+r.media.contentId+"?q=a%20b&part=%2f");
            x.setRequestHeader("X-Format","video");
            x.responseType="json";
            x.onload=()=>{r.media.contentUrl=x.response.url;resolve(r)};
            x.onerror=reject;
            x.send();
          }));
          c.start();
        "#
        .replace("CATALOG", &catalog.uri());
        let (_server, resolver) = fixture(&script).await;
        for (route, allowed) in [("/ok", "X-Format"), ("/blocked", "X-Other")] {
            Mock::given(method("OPTIONS"))
                .and(path(route))
                .and(header("access-control-request-headers", "x-format"))
                .respond_with(
                    ResponseTemplate::new(204)
                        .insert_header("access-control-allow-origin", "*")
                        .insert_header("access-control-allow-methods", "GET")
                        .insert_header("access-control-allow-headers", allowed),
                )
                .expect(1)
                .mount(&catalog)
                .await;
        }
        Mock::given(method("GET"))
            .and(path("/ok"))
            .and(header("x-format", "video"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("access-control-allow-origin", "*")
                    .set_body_json(json!({"url":"https://cdn.example/movie.mp4"})),
            )
            .expect(1)
            .mount(&catalog)
            .await;
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        assert!(session
            .resolve_media(&context(), &load("blocked"))
            .await
            .is_err());
        let result = session
            .resolve_media(&context(), &load("ok"))
            .await
            .unwrap();
        assert_eq!(
            result.streams[0].source.as_url(),
            Some("https://cdn.example/movie.mp4")
        );
        let requests = catalog.received_requests().await.unwrap();
        assert_eq!(requests.len(), 3);
        assert!(requests
            .iter()
            .all(|r| r.url.query() == Some("q=a%20b&part=%2f")));
    }

    #[tokio::test]
    async fn iamf_requires_an_exact_player_profile_across_caf_and_mse() {
        let (_server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          const video=document.createElement("audio");
          c.getPlayerManager().setMessageInterceptor("LOAD",r=>{
            const probes=["iamf.000.000.Opus","iamf.001.001.opus","iamf.001.001.fLaC","iamf.256.000.opus"];
            const result=probes.map(codec=>{
              const type='audio/mp4; codecs="'+codec+'"';
              const allowed=c.canDisplayType("audio/mp4",codec);
              if(MediaSource.isTypeSupported(type)!==allowed || !!video.canPlayType(type)!==allowed)
                throw Error("inconsistent profile");
              return Number(allowed);
            });
            r.media.contentUrl="https://media.example/"+result.join("");
            return r;
          });
          c.start();
        "#,
        )
        .await;
        for (codecs, expected) in [
            (vec!["opus", "flac", "iamf"], "0000"),
            (vec!["iamf.000.000.opus"], "1000"),
            (
                vec![
                    "iamf.001.001.Opus",
                    "iamf.001.001.flac",
                    "iamf.256.000.opus",
                ],
                "0110",
            ),
        ] {
            let player = vibecast_sdk::PlayerCapabilities {
                audio_codecs: codecs.into_iter().map(str::to_owned).collect(),
                ..Default::default()
            };
            let session = resolver.prepare("ABCDEF01", &player).await.unwrap().session;
            let resolved = session
                .resolve_media(&context(), &load("id"))
                .await
                .unwrap();
            assert_eq!(
                resolved.streams[0].source.as_url().unwrap(),
                format!("https://media.example/{expected}")
            );
        }
    }

    #[tokio::test]
    async fn hevc_profile_probes_agree_across_caf_media_elements_and_mse() {
        let (_server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          const video=document.createElement("video");
          c.getPlayerManager().setMessageInterceptor("LOAD",r=>{
            const probes=["hvc1.1.2.L93.90","hev1.2.4.L93.90","hvc1.1.6.L93.90","hev1.4.10.L93.90"];
            const result=probes.map(codec=>{
              const type='video/mp4; codecs="'+codec+'"';
              const allowed=c.canDisplayType("video/mp4",codec);
              if(MediaSource.isTypeSupported(type)!==allowed || !!video.canPlayType(type)!==allowed)
                throw Error("inconsistent profile");
              return Number(allowed);
            });
            r.media.contentUrl="https://media.example/"+result.join("");
            return r;
          });
          c.start();
        "#,
        )
        .await;
        for (codecs, expected) in [
            (vec!["h264"], "0000"),
            (vec!["hevc"], "1111"),
            (vec!["hevc", "hevc-main"], "1010"),
            (vec!["hevc", "hevc-main10"], "0110"),
            (vec!["hevc", "hevc-main", "hevc-main10"], "1110"),
        ] {
            let player = vibecast_sdk::PlayerCapabilities {
                video_codecs: codecs.into_iter().map(str::to_owned).collect(),
                ..Default::default()
            };
            let session = resolver.prepare("ABCDEF01", &player).await.unwrap().session;
            let resolved = session
                .resolve_media(&context(), &load("id"))
                .await
                .unwrap();
            assert_eq!(
                resolved.streams[0].source.as_url().unwrap(),
                format!("https://media.example/{expected}")
            );
        }
    }

    #[tokio::test]
    async fn decoder_levels_are_independent_of_screen_size() {
        let (_server, resolver) = fixture(r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          const video=document.createElement("video");
          c.getPlayerManager().setMessageInterceptor("LOAD",r=>{
            const probes=["avc1.640029","avc3.64002A","hvc1.1.6.L120","hev1.1.6.L123","hvc1.1.6.L153",
              "vp09.00.41.08","vp09.02.50.10.01.09.16.09.00","av01.0.09M.08","av01.0.12M.10"];
            const result=probes.map(codec=>{
              const type='video/mp4; codecs="'+codec+'"';
              const allowed=c.canDisplayType("video/mp4",codec);
              if(MediaSource.isTypeSupported(type)!==allowed || !!video.canPlayType(type)!==allowed)
                throw Error("inconsistent decoder limits");
              if (codec.startsWith("vp09.") &&
                  MediaSource.isTypeSupported(type.replace("mp4","webm"))!==allowed)
                throw Error("inconsistent WebM limit");
              return Number(allowed);
            });
            r.media.contentUrl="https://media.example/"+result.join("");
            return r;
          });
          c.start();
        "#).await;
        for (size, avc, hevc, vp9, av1, expected) in [
            ([3840, 2160], 41, 120, 41, 9, "101001010"),
            ([1920, 1080], 42, 153, 50, 12, "111111111"),
        ] {
            let player = vibecast_sdk::PlayerCapabilities {
                max_resolution: vibecast_sdk::Resolution::new(size[0], size[1]),
                max_avc_level_idc: Some(avc),
                max_hevc_level_idc: Some(hevc),
                max_vp9_level: Some(vp9),
                max_av1_level_idx: Some(av1),
                video_codecs: vec!["h264".into(), "hevc".into(), "vp9".into(), "av1".into()],
                ..Default::default()
            };
            let session = resolver.prepare("ABCDEF01", &player).await.unwrap().session;
            let resolved = session
                .resolve_media(&context(), &load("id"))
                .await
                .unwrap();
            assert_eq!(
                resolved.streams[0].source.as_url().unwrap(),
                format!("https://media.example/{expected}")
            );
        }
    }

    #[tokio::test]
    async fn worker_decoding_respects_player_limits_without_key_system_access() {
        let (_server, resolver) = fixture(r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            const url=URL.createObjectURL(new Blob([`
              (async()=>{
                const mc=navigator.mediaCapabilities;
                const config={type:"media-source",video:{contentType:'video/mp4; codecs="avc1.42001e"',
                  width:640,height:360,framerate:24,bitrate:300000}};
                if(!(mc instanceof MediaCapabilities) || !(navigator instanceof WorkerNavigator) ||
                   !(await mc.decodingInfo(config)).supported) throw Error();
                config.video.width=3840;
                if((await mc.decodingInfo(config)).supported) throw Error();
                config.keySystemConfiguration={keySystem:"org.w3.clearkey"};
                try {await mc.decodingInfo(config);throw Error();}
                catch(e) {postMessage(e.name);}
              })().catch(()=>postMessage("failed"));
            `],{type:"text/javascript"}));
            const worker=new Worker(url);
            const result=await new Promise((resolve,reject)=>{
              worker.onmessage=e=>resolve(e.data);
              worker.onerror=reject;
            });
            worker.terminate();
            URL.revokeObjectURL(url);
            r.media.contentUrl="https://media.example/"+result;
            return r;
          });
          c.start();
        "#).await;
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        let resolved = session
            .resolve_media(&context(), &load("id"))
            .await
            .unwrap();
        assert_eq!(
            resolved.streams[0].source.as_url().unwrap(),
            "https://media.example/InvalidStateError"
        );
    }

    #[tokio::test]
    async fn decoding_info_selects_only_playable_renditions() {
        let (_server, resolver) = fixture(r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            const mc=navigator.mediaCapabilities;
            if (!(mc instanceof MediaCapabilities) || navigator.mediaCapabilities!==mc) throw Error();
            const video={contentType:'video/mp4; codecs="hvc1.2.4.L120"',width:1920,height:1080,
              framerate:30,bitrate:2500000};
            const audio={contentType:'audio/mp4; codecs="mp4a.40.2"'};
            const base={type:"media-source",audio,video};
            for (const invalid of [{},{type:"file"},{...base,video:{...video,framerate:0}},
              {...base,video:{...video,width:undefined}},{...base,audio:{contentType:"video/mp4"}},
              {...base,video:{...video,contentType:'video/mp4; codecs="avc1,mp4a.40.2"'}},
              {...base,video:{...video,transferFunction:"invalid"}},
              {type:"file",audio,keySystemConfiguration:{keySystem:"example",video:{}}}]) {
              try {await mc.decodingInfo(invalid);throw Error("accepted invalid");}
              catch(e) {if(!(e instanceof TypeError)) throw e;}
            }
            const query=mc.decodingInfo(base);
            video.width=4096;
            const result=await query;
            video.width=1920;
            if(!result.supported || result.keySystemAccess!==null || result.configuration.video.width!==1920 ||
               result.configuration.audio===audio || typeof result.smooth!=="boolean" ||
               typeof result.powerEfficient!=="boolean") throw Error("snapshot");
            for (const config of [{...base,video:{...video,framerate:120}},
              {...base,video:{...video,transferFunction:"hlg"}},
              {...base,audio:{contentType:'audio/mp4; codecs="ec-3"'}},
              {...base,keySystemConfiguration:{keySystem:"example"}}]) {
              const x=await mc.decodingInfo(config);
              if(x.supported || x.smooth || x.powerEfficient || x.keySystemAccess!==null) throw Error("unsupported");
            }
            for(const [name,params] of [
              ["uhd-hdr",{width:3840,height:2160,transferFunction:"pq",hdrMetadataType:"smpteSt2086"}],
              ["uhd",{width:3840,height:2160}],["hd",{}]]) {
              if((await mc.decodingInfo({...base,type:"file",video:{...video,...params}})).supported) {
                r.media.contentUrl="https://media.example/"+name;
                return r;
              }
            }
            throw Error("no rendition");
          });
          c.start();
        "#).await;
        for (size, hdr, codec, expected) in [
            ([1920, 1080], false, None, "hd"),
            ([3840, 2160], false, None, "uhd"),
            ([3840, 2160], true, None, "uhd-hdr"),
            ([3840, 2160], true, Some("hvc1"), "uhd-hdr"),
            ([3840, 2160], true, Some("vp09"), "uhd"),
        ] {
            let player = vibecast_sdk::PlayerCapabilities {
                max_resolution: vibecast_sdk::Resolution::new(size[0], size[1]),
                hdr_formats: if hdr { vec!["hdr10".into()] } else { vec![] },
                hdr_video_codecs: codec
                    .into_iter()
                    .map(|name| ("hdr10".into(), vec![name.into()]))
                    .collect(),
                ..Default::default()
            };
            let session = resolver.prepare("ABCDEF01", &player).await.unwrap().session;
            let resolved = session
                .resolve_media(&context(), &load("id"))
                .await
                .unwrap();
            assert_eq!(
                resolved.streams[0].source.as_url().unwrap(),
                format!("https://media.example/{expected}")
            );
        }
    }

    #[tokio::test]
    async fn rejected_websocket_emits_error_before_abnormal_close() {
        let (_server, resolver) = fixture(
            r#"
          const c = cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD", r=>new Promise((resolve,reject)=>{
            const ws = new WebSocket("/no-upgrade");
            let failed = false;
            ws.onerror = () => { failed = ws.readyState === WebSocket.CLOSED; };
            ws.onclose = e => {
              if (!failed || e.wasClean || e.code !== 1006 || e.reason !== "") return reject();
              r.media.contentUrl="https://media.example/ok";
              resolve(r);
            };
          }));
          c.start();
        "#,
        )
        .await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        app.session
            .resolve_media(&context(), &load("id"))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn receiver_websocket_exchanges_text_binary_and_close_during_load() {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::{
            handshake::server::{Request, Response},
            Message,
        };

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (server,resolver) = fixture(&r#"
          const c = cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD", r=>new Promise((resolve,reject)=>{
            for (const [url, protocols] of [["ftp://example.org"],["ws://example.org/#x"],
                ["ws://example.org",["one","one"]]]) {
              try { new WebSocket(url,protocols); return reject(); }
              catch (e) { if(e.name !== "SyntaxError") return reject(); }
            }
            const socket = new WebSocket("ws://ADDR/echo",["echo","other"]);
            if (socket.readyState !== WebSocket.CONNECTING) return reject();
            try { socket.send("early"); return reject(); }
            catch(e) { if (e.name !== "InvalidStateError") return reject(); }
            const received = [];
            socket.onopen = () => {
              if (socket.protocol !== "echo" || socket.readyState !== socket.OPEN) return reject();
              socket.send("Å");
              const data = Uint8Array.of(7,0,255,1);
              socket.send(data.subarray(1,3));
              data.fill(0);
              if (socket.bufferedAmount !== 4) reject();
            };
            socket.addEventListener("message", e=>{
              if (!e.isTrusted || e.origin !== "ws://ADDR" || !(e instanceof MessageEvent)) return reject();
              if (!received.length) {
                received.push(e.data);
                socket.binaryType = "arraybuffer";
              } else {
                received.push(...new Uint8Array(e.data));
                socket.close(4001,"done");
              }
            });
            socket.onerror = reject;
            socket.onclose = e=>{
              if (!e.wasClean || e.code !== 4001 || e.reason !== "done" || socket.bufferedAmount ||
                  socket.readyState !== WebSocket.CLOSED || received.join() !== "Å,0,255") return reject();
              r.media.contentUrl = "https://media.example/ok";
              resolve(r);
            };
          }));
          c.start();
        "#.replace("ADDR",&addr.to_string())).await;
        let origin = server.uri();
        let echo = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_hdr_async(
                stream,
                move |request: &Request, mut response: Response| {
                    assert_eq!(request.headers()["origin"], origin);
                    assert_eq!(request.headers()["sec-websocket-protocol"], "echo, other");
                    response
                        .headers_mut()
                        .insert("sec-websocket-protocol", "echo".parse().unwrap());
                    Ok(response)
                },
            )
            .await
            .unwrap();
            for expected in [Message::text("Å"), Message::binary(vec![0, 255])] {
                let message = socket.next().await.unwrap().unwrap();
                assert_eq!(message, expected);
                socket.send(message).await.unwrap();
            }
            assert!(socket.next().await.unwrap().unwrap().is_close());
            socket.flush().await.unwrap();
        });
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        let media = app
            .session
            .resolve_media(&context(), &load("id"))
            .await
            .unwrap();
        assert_eq!(
            media.streams[0].source.as_url(),
            Some("https://media.example/ok")
        );
        echo.await.unwrap();
    }

    #[tokio::test]
    async fn catalog_expands_friendly_name_without_rewriting_other_query_parameters() {
        let server = MockServer::start().await;
        let url = server.uri() + "/app?x=a%2Bb&name=${URL_ENCODED_FRIENDLY_NAME}&x=c+d";
        Mock::given(path("/registry"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "app_id":"ABCDEF01", "url":url
            })))
            .mount(&server)
            .await;
        Mock::given(path("/app"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                "<script>cast.framework.CastReceiverContext.getInstance().start()</script>",
            ))
            .mount(&server)
            .await;
        let identity = cast_receiver::LaunchIdentity {
            friendly_name: "Å & +#=".into(),
            ..Default::default()
        };
        Resolver::loopback(server.address().port())
            .prepare_launch("ABCDEF01", &Default::default(), &identity, None)
            .await
            .unwrap();
        let requests = server.received_requests().await.unwrap();
        assert_eq!(
            requests[1].url.query(),
            Some("x=a%2Bb&name=%C3%85%20%26%20%2B%23%3D&x=c+d")
        );
    }

    #[tokio::test]
    async fn one_page_observes_the_configured_profile_and_decoder_limits() {
        let (server,mut resolver) = fixture(r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            const {model}=await navigator.userAgentData.getHighEntropyValues(["model"]);
            const info=c.getDeviceInformation(), caps=c.getDeviceCapabilities();
            if (info["model-name"]!==model || info["brand-name"]!=="Example" ||
                info.environment!=="home" || info["metadata-from-firmware"]!==false ||
                typeof info["os-version"]!=="string" || typeof info["os-name"]!=="string" ||
                typeof info["device-id"]!=="string" || caps.audio_assistant!==false ||
                caps.bluetooth_supported!==true || caps.is_device_registered!==undefined ||
                caps.is_cbcs_supported!==undefined || caps.cast_lite_only!==undefined)
              throw Error("device information");
            if (model!=="Example TV" || navigator.language!=="sv-SE" ||
                navigator.userAgent!=="Example/2" || !c.getDeviceCapabilities().touch_input_supported ||
                !c.canDisplayType("video/mp4","hev1.1.6.L120.B0",1920,1080) ||
                c.canDisplayType("video/mp4","vp09")) throw Error("profile");
            const uhd=c.canDisplayType('video/mp4; codecs="hvc1.2.4.L153.B0"');
            if(!MediaSource.isTypeSupported('video/mp4; codecs="hev1.1.6.L120.B0"') ||
               !MediaSource.isTypeSupported("video/mp4") ||
               MediaSource.isTypeSupported('video/mp4; codecs="avc3.64001f"') ||
               MediaSource.isTypeSupported('video/mp4; codecs="hvc1.1.6.L93.badflag"') ||
               MediaSource.isTypeSupported('video/mp4; codecs="hvc1.2.4.L153.B0"')!==uhd)
              throw Error("MSE profile");
            if(uhd!==c.canDisplayType("video/mp4","hev1",3840,2160)) throw Error("dimensions");
            r.media.contentUrl="https://media.example/"+screen.height+"/"+uhd;
            return r;
          });
          c.start();
        "#).await;
        resolver.profile = DeviceProfile {
            model: "Example TV".into(),
            manufacturer: "Example".into(),
            firmware: "2".into(),
            user_agent: "Example/2".into(),
            locale: "sv-SE".into(),
            video_codecs: Some(vec!["hevc".into()]),
            device_capabilities: r#"{"touch_input_supported":true,"audio_assistant":false,"bluetooth_supported":true}"#.into(),
            ..Default::default()
        };
        for (size, suffix) in [([1920, 1080], "1080/false"), ([3840, 2160], "2160/true")] {
            resolver.profile.resolution = Some(size);
            let session = resolver
                .prepare("ABCDEF01", &Default::default())
                .await
                .unwrap()
                .session;
            let media = session
                .resolve_media(&context(), &load("logical"))
                .await
                .unwrap();
            assert_eq!(
                media.streams[0].source.as_url().unwrap(),
                format!("https://media.example/{suffix}")
            );
        }
        let requests = server.received_requests().await.unwrap();
        assert!(requests
            .iter()
            .all(|r| r.headers["user-agent"] == "Example/2"));
        assert!(requests.iter().all(|r| {
            r.headers["cast-device-capabilities"] == resolver.profile.device_capabilities.as_str()
        }));
        let query: std::collections::HashMap<_, _> = requests[0].url.query_pairs().collect();
        assert_eq!(query["m"], "Example TV");
        assert_eq!(query["M"], "Example");
        assert_eq!(query["b"], "2");
    }

    #[tokio::test]
    async fn cross_origin_cookies_require_consent_and_stay_with_one_receiver() {
        let catalog = MockServer::start().await;
        let script = r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            const [path,credentials]=r.media.contentId.split(":");
            const response=await fetch("CATALOG/"+path,{credentials});
            r.media.contentUrl="https://media.example/"+response.status;
            return r;
          });
          c.start();
        "#
        .replace("CATALOG", &catalog.uri());
        let (server, resolver) = fixture(&script).await;
        for route in ["grant", "wild", "denied", "read"] {
            let origin = if route == "wild" {
                "*".to_owned()
            } else {
                server.uri()
            };
            let mut response = ResponseTemplate::new(if route == "read" { 401 } else { 200 })
                .insert_header("access-control-allow-origin", origin.as_str());
            if route != "denied" {
                response = response.insert_header("access-control-allow-credentials", "true");
            }
            if route != "read" {
                response =
                    response.insert_header("set-cookie", format!("{route}=test; Path=/; HttpOnly"));
            }
            Mock::given(path(format!("/{route}")))
                .respond_with(response)
                .mount(&catalog)
                .await;
        }
        let first = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        for id in ["wild:include", "denied:include"] {
            assert!(first.resolve_media(&context(), &load(id)).await.is_err());
        }
        for id in [
            "read:include",
            "grant:include",
            "read:include",
            "read:omit",
            "read",
        ] {
            let media = first.resolve_media(&context(), &load(id)).await.unwrap();
            if id.starts_with("read") {
                assert_eq!(
                    media.streams[0].source.as_url(),
                    Some("https://media.example/401")
                );
            }
        }
        let second = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        second
            .resolve_media(&context(), &load("read:include"))
            .await
            .unwrap();
        let requests = catalog.received_requests().await.unwrap();
        let cookies: Vec<_> = requests
            .iter()
            .filter(|r| r.url.path() == "/read")
            .map(|r| r.headers.get("cookie").map(|v| v.to_str().unwrap()))
            .collect();
        assert_eq!(cookies, [None, Some("grant=test"), None, None, None]);
    }

    #[tokio::test]
    async fn binary_callback_returns_exact_view_beyond_json_limit() {
        let (_server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          const p=c.getPlayerManager();
          p.setMediaPlaybackInfoHandler((request, options)=>{
            if (request.media.contentId === "first") {
              options.segmentHandler = async data=>{
                if (!(data instanceof Uint8Array) || data.length !== 10000000) throw Error();
                data[1] = 255;
                return data.subarray(1, -1);
              };
            }
            return options;
          });
          p.setMediaUrlResolver(()=>"https://media.example/playlist.m3u8");
          c.start();
        "#,
        )
        .await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        let ctx = context();
        let first = app
            .session
            .resolve_media(&ctx, &load("first"))
            .await
            .unwrap()
            .network
            .unwrap();
        assert!(first.segment_response);
        let body = app
            .session
            .binary_response(
                &ctx,
                first.id,
                vibecast_sdk::NetworkResource::Segment,
                &Default::default(),
                vec![0; 10_000_000],
            )
            .await
            .unwrap();
        assert_eq!(body.len(), 9_999_998);
        assert_eq!(&body[..2], &[255, 0]);
        assert!(app
            .session
            .resolve_media(&ctx, &load("second"))
            .await
            .unwrap()
            .network
            .is_none());
    }

    #[tokio::test]
    async fn playlist_callbacks_keep_their_load_and_do_not_expose_cookies() {
        use vibecast_sdk::{HeaderMap, NetworkRequest};
        let (_server,resolver) = fixture(r#"
          const f=cast.framework, c=f.CastReceiverContext.getInstance();
          const p=c.getPlayerManager();
          p.setMediaPlaybackInfoHandler((request, options)=>{
            const key=request.media.contentId;
            options.manifestRequestHandler = info=>{
              if (!(info instanceof f.NetworkRequestInfo) || info.headers.cookie) throw Error();
              info.headers["x-item"] = key;
              info.timeoutInterval = 750;
            };
            options.manifestHandler = (text,info)=>{
              if (!(info instanceof f.NetworkResponseInfo) || info.headers["set-cookie"]) throw Error();
              return key + text;
            };
            return options;
          });
          p.setMediaUrlResolver(()=>"https://media.example/playlist.m3u8");
          c.start();
        "#).await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        let ctx = context();
        let first = app
            .session
            .resolve_media(&ctx, &load("first"))
            .await
            .unwrap()
            .network
            .unwrap();
        let next = app
            .session
            .resolve_media(&ctx, &load("second"))
            .await
            .unwrap()
            .network
            .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("cookie", "fixture".parse().unwrap());
        headers.insert("set-cookie", "fixture".parse().unwrap());
        for (hook, key) in [(first, "first"), (next, "second")] {
            let request = NetworkRequest {
                url: "https://media.example/child.m3u8".into(),
                headers: headers.clone(),
                timeout: None,
                content: None,
            };
            let out = app
                .session
                .network_request(
                    &ctx,
                    hook.id,
                    vibecast_sdk::NetworkResource::Manifest,
                    request,
                )
                .await
                .unwrap();
            assert_eq!(out.headers["x-item"], key);
            assert_eq!(out.timeout.unwrap().as_millis(), 750);
            let text = app
                .session
                .manifest_response(&ctx, hook.id, &headers, "-response".into())
                .await
                .unwrap();
            assert_eq!(text, format!("{key}-response"));
        }
        app.session
            .resolve_media(&ctx, &load("third"))
            .await
            .unwrap();
        assert!(app
            .session
            .manifest_response(&ctx, first.id, &headers, "expired".into())
            .await
            .is_err());
    }

    #[tokio::test]
    async fn license_forwarding_alone_never_grants_eme_access() {
        let (_server,resolver) = fixture(r#"
          const c=cast.framework.CastReceiverContext.getInstance();
          c.getPlayerManager().setMessageInterceptor("LOAD",async r=>{
            if (!isSecureContext) throw Error();
            const system = "com.widevine.alpha";
            const capability = {contentType:'audio/mp4; codecs="mp4a.40.2"'};
            for (const [candidate,expected] of [
              [{audioCapabilities:[capability]}, "NotSupportedError"],
              [{persistentState:"maybe"}, "TypeError"],
              [{videoCapabilities:42}, "TypeError"],
              [{sessionTypes:null}, "TypeError"]
            ]) {
              try {
                await navigator.requestMediaKeySystemAccess(system,[candidate]);
                throw Error("unexpected access");
              } catch(e) { if(e.name !== expected) throw e; }
            }
            const empty = new MediaEncryptedEvent("encrypted");
            if (empty.initData !== null || empty.initDataType !== "" || empty.isTrusted) throw Error();
            const data = new ArrayBuffer(4);
            const event = new MediaEncryptedEvent("encrypted",{initData:data,initDataType:"cenc"});
            if (event.initData !== data || event.initDataType !== "cenc") throw Error();
            r.media.contentUrl="https://cdn.example/clear";
            return r;
          });
          c.start();
        "#).await;
        let mut player = vibecast_sdk::PlayerCapabilities::default();
        player.drm.push(vibecast_sdk::DrmCapability::new(
            vibecast_sdk::DrmSystem::Widevine,
            None,
        ));
        let app = resolver.prepare("ABCDEF01", &player).await.unwrap();
        let media = app
            .session
            .resolve_media(&context(), &load("logical"))
            .await
            .unwrap();
        assert!(media.streams[0].drm.is_none());
    }

    #[tokio::test]
    async fn per_load_configuration_and_private_url_resolution() {
        let (_server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance(), p=c.getPlayerManager();
          p.setMessageInterceptor("LOAD", r=>({...r, intercepted:true}));
          p.setMediaPlaybackInfoHandler(async (r, config)=>{
            if (!r.intercepted || config.shakaConfig.drm.used) throw Error();
            config.shakaConfig.drm.used=true;
            switch (r.media.contentId) {
              case "cancel": return null;
              case "private": return {...config, licenseUrl:"https://license.example/route",
                protectionSystem:cast.framework.ContentProtection.WIDEVINE};
              default: return config;
            }
          });
          p.setMediaUrlResolver(r=>r.media.contentId==="bad" ? "file:///test" :
            "https://cdn.example/" + r.media.contentId + ".mp4");
          c.start({playbackConfig:{shakaConfig:{drm:{used:false}}}});
        "#,
        )
        .await;
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        for id in ["cancel", "bad"] {
            assert!(session.resolve_media(&context(), &load(id)).await.is_err());
        }
        let private = session
            .resolve_media(&context(), &load("private"))
            .await
            .unwrap();
        assert_eq!(private.content_id.as_deref(), Some("private"));
        assert_eq!(
            private.streams[0].source.as_url(),
            Some("https://cdn.example/private.mp4")
        );
        assert!(private.streams[0].drm.is_some());
        let clear = session
            .resolve_media(&context(), &load("clear"))
            .await
            .unwrap();
        assert!(clear.streams[0].drm.is_none());
    }

    #[tokio::test]
    async fn license_hooks_edit_bytes_and_reject_insecure_targets() {
        use vibecast_sdk::{NetworkRequest, NetworkResource::License};
        let (_server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance(), p=c.getPlayerManager();
          p.setMediaPlaybackInfoHandler((request, options)=>{
            options.licenseUrl = "https://license.example/initial";
            options.protectionSystem = cast.framework.ContentProtection.WIDEVINE;
            options.licenseRequestHandler = async info=>{
              if (!(info.content instanceof Uint8Array) || info.content[1] !== 255) throw Error();
              info.url = info.url.replace("/initial","/modified");
              info.content = info.content.subarray(1);
              info.headers["x-edited"] = "yes";
              info.timeoutInterval = 1800;
            };
            options.licenseHandler = async (data, info)=>{
              if (info.headers["x-fixture"] !== "1") throw Error();
              return Uint8Array.of(data[1],data[0]);
            };
            return options;
          });
          p.setMediaUrlResolver(()=>"https://media.example/movie.mpd");
          c.start();
        "#,
        )
        .await;
        let app = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap();
        let ctx = context();
        let hooks = app
            .session
            .resolve_media(&ctx, &load("first"))
            .await
            .unwrap()
            .network
            .unwrap();
        assert!(hooks.license_request && hooks.license_response);
        let request = |scheme: &str| NetworkRequest {
            url: format!("{scheme}://license.example/initial"),
            headers: Default::default(),
            content: Some(vec![0, 255, 0]),
            timeout: None,
        };
        let edited = app
            .session
            .network_request(&ctx, hooks.id, License, request("https"))
            .await
            .unwrap();
        assert_eq!(edited.url, "https://license.example/modified");
        assert_eq!(edited.headers["x-edited"], "yes");
        assert_eq!(edited.timeout.unwrap().as_millis(), 1800);
        assert_eq!(edited.content.unwrap(), [255, 0]);
        assert!(app
            .session
            .network_request(&ctx, hooks.id, License, request("http"))
            .await
            .is_err());
        let mut headers = vibecast_sdk::HeaderMap::new();
        assert!(app
            .session
            .binary_response(&ctx, hooks.id, License, &headers, vec![255, 0])
            .await
            .is_err());
        headers.insert("x-fixture", "1".parse().unwrap());
        let data = app
            .session
            .binary_response(&ctx, hooks.id, License, &headers, vec![255, 0])
            .await
            .unwrap();
        assert_eq!(data, [0, 255]);
    }

    #[tokio::test]
    async fn playback_config_hands_off_https_licenses_for_only_the_current_load() {
        let (server, resolver) = fixture(
            r#"
          const c=cast.framework.CastReceiverContext.getInstance(), p=c.getPlayerManager();
          p.setMessageInterceptor("LOAD", r=>{
            if(r.media.contentId!=="clear") {
              const config=p.getPlaybackConfig();
              config.licenseUrl=r.media.contentId;
              config.protectionSystem=cast.framework.ContentProtection.WIDEVINE;
              p.setPlaybackConfig(config);
            }
            r.media.contentUrl="https://media.example/movie.mpd";
            return r;
          });
          c.start();
        "#,
        )
        .await;
        let session = resolver
            .prepare("ABCDEF01", &Default::default())
            .await
            .unwrap()
            .session;
        let url = "https://license.example/route";
        let result = session.resolve_media(&context(), &load(url)).await.unwrap();
        let drm = result.streams[0].drm.as_ref().unwrap();
        assert_eq!(drm.license_url, url);
        assert_eq!(drm.system, vibecast_sdk::DrmSystem::Widevine);
        assert_eq!(drm.headers["Origin"], server.uri());
        let clear = session
            .resolve_media(&context(), &load("clear"))
            .await
            .unwrap();
        assert!(clear.streams[0].drm.is_none());
        assert!(session
            .resolve_media(&context(), &load("http://license.example/route"))
            .await
            .is_err());
    }

    /// Network opt-in. Never supplies account data. Optionally resolve a public media ID.
    #[tokio::test]
    #[ignore = "downloads and executes a remote receiver selected by VIBECAST_PROBE_APP"]
    async fn live_registry_launch() {
        let id = std::env::var("VIBECAST_PROBE_APP").expect("set VIBECAST_PROBE_APP");
        assert!(Resolver::remote().supports(&id));
        match worker::start(
            REGISTRY,
            &id,
            &Default::default(),
            &Default::default(),
            &Default::default(),
            None,
        )
        .await
        {
            Ok((worker, _, names)) => {
                println!("receiver started with {} custom namespaces", names.len());
                if let Ok(content) = std::env::var("VIBECAST_PROBE_MEDIA") {
                    let mut request = load(&content);
                    request.autoplay = true;
                    let session = Session(worker);
                    let ctx = context();
                    session.on_sender_connected(&ctx, "test").await;
                    let media = session
                        .resolve_media(&ctx, &request)
                        .await
                        .expect("receiver LOAD");
                    assert!(!media.streams.is_empty());
                    assert!(media.streams[0]
                        .source
                        .as_url()
                        .is_some_and(|url| url != content));
                    println!("receiver resolved media");
                }
            }
            Err(error) => panic!("receiver did not start: {error}"),
        }
    }

    #[tokio::test]
    async fn runaway_launch_does_not_block_another_receiver() {
        let (_bad, bad) = fixture("while(true){}").await;
        let (_good, good) =
            fixture("cast.framework.CastReceiverContext.getInstance().start();").await;
        let player = Default::default();
        let (bad, good) = tokio::join!(
            bad.prepare("ABCDEF01", &player),
            good.prepare("ABCDEF01", &player)
        );
        assert!(bad.is_err());
        assert!(good.is_ok());
    }
}
