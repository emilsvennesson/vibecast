// The Cast session and main proxy survive physical player loads for ad clips.
use super::{vast, AppJob, DeviceHub, Session};
use cast_media::ClientBreak;
use cast_messages::{AdSchedule, IdleReason, PlayerState, StreamType};
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use vibecast_player_api::{PlaybackMediaPayload, PlayerCommand, PlayerReport};
use vibecast_sdk::{BreakClipError, PlaybackMedia, PlaybackStream};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Trigger {
    Load,
    Seek,
    Progress,
    End,
}

// A post-roll has a sentinel position of -1. Use the actual programme end
// for both the sender's clock and ad requests.
fn break_position(br: &Value, resume: f64) -> f64 {
    br["position"]
        .as_f64()
        .filter(|t| *t >= 0.)
        .unwrap_or(resume)
}

struct Clip {
    status: ClientBreak,
    media: PlaybackMedia,
}

struct Replacement {
    break_id: String,
    clip_id: String,
    reserves: vast::Reserves,
    limit: usize,
}

pub(super) struct Resolution {
    replacement: Option<Replacement>,
    generation: i64,
    request: i64,
    resume_time: f64,
    groups: Vec<(Value, Vec<Value>)>,
    generated: Vec<(String, String, Vec<vast::Ad>)>,
    failures: Vec<String>,
    ids: HashSet<String>,
}

impl Resolution {
    fn new(generation: i64, request: i64, ads: &AdSchedule, resume_time: f64) -> Self {
        Self {
            generation,
            request,
            resume_time,
            groups: vec![],
            replacement: None,
            generated: vec![],
            failures: vec![],
            ids: ads
                .break_clips
                .iter()
                .filter_map(|clip| clip["id"].as_str().map(str::to_owned))
                .collect(),
        }
    }

    pub(super) async fn resolve(
        &mut self,
        app: &dyn vibecast_sdk::AppSession,
        ctx: &vibecast_sdk::AppContext,
    ) {
        let mut resolver = vast::Resolver::new(&ctx.receiver.capabilities, &mut self.failures);
        let mut next = 0;
        let mut assign_ids = |generated: &mut Vec<vast::Ad>| {
            for item in generated {
                loop {
                    let name = format!("GENERATED:{next}");
                    next += 1;
                    if self.ids.insert(name.clone()) {
                        item.clip["id"] = name.into();
                        break;
                    }
                }
            }
        };
        if let Some(replacement) = &self.replacement {
            let mut generated = resolver
                .substitute(&replacement.reserves, replacement.limit)
                .await;
            if !generated.is_empty() {
                assign_ids(&mut generated);
                let clips = generated.iter().map(|ad| ad.clip.clone()).collect();
                self.groups
                    .push((serde_json::json!({"id":replacement.break_id}), clips));
                self.generated.push((
                    replacement.break_id.clone(),
                    replacement.clip_id.clone(),
                    generated,
                ));
            }
            return;
        }
        for (br, clips) in &mut self.groups {
            let content_time = break_position(br, self.resume_time);
            let intercepted = app
                .resolve_break_clips(ctx, br.clone(), std::mem::take(clips))
                .await;
            for mut clip in intercepted {
                let Some(request) = clip.get_mut("vastAdsRequest").map(Value::take) else {
                    clips.push(clip);
                    continue;
                };
                let (Some(id), Some(key)) = (br["id"].as_str(), clip["id"].as_str()) else {
                    continue;
                };
                let mut generated = resolver.resolve(request, content_time).await;
                assign_ids(&mut generated);
                clips.extend(generated.iter().map(|ad| ad.clip.clone()));
                self.generated.push((id.into(), key.into(), generated));
            }
        }
    }
}

pub(super) struct Stitched {
    pub(super) deferred: vast::Deferred,
    private: HashMap<String, Value>,
    generated: HashMap<String, vast::Ad>,
    active_tracking: Option<vast::Tracking>,
    impressions: HashSet<uuid::Uuid>,
    substitutions: usize,
    retry: Option<(std::time::Instant, PlaybackMedia)>,
    selected: Vec<usize>,
    omitted: Vec<String>,
    pub(super) main: PlaybackMediaPayload,
    clips: VecDeque<Clip>,
    post: bool,
    elapsed: f64,
}

impl Session {
    pub(super) fn prepare_stitched(
        &mut self,
        payload: &mut PlaybackMediaPayload,
        ads: &mut cast_messages::AdSchedule,
        deferred: vast::Deferred,
    ) {
        self.stitched = None;
        if (ads.breaks.is_empty() && !deferred.pending())
            || ads.breaks.iter().any(|b| b["isEmbedded"] == true)
        {
            return;
        }
        let mut private = HashMap::new();
        for clip in &mut ads.break_clips {
            if let Some(fields) = clip
                .as_object_mut()
                .filter(|o| o.contains_key("vastAdsRequest"))
            {
                if let Some(key) = fields.get("id").and_then(Value::as_str) {
                    private.insert(key.to_owned(), Value::Object(fields.clone()));
                }
                fields.remove("vastAdsRequest");
            }
        }
        payload.gapless = false;
        payload.preload_id = None;
        self.stitched = Some(Stitched {
            deferred,
            private,
            generated: HashMap::new(),
            active_tracking: None,
            impressions: HashSet::new(),
            substitutions: 0,
            retry: None,
            main: payload.clone(),
            selected: vec![],
            omitted: vec![],
            clips: VecDeque::new(),
            post: false,
            elapsed: 0.,
        });
    }

    pub(super) fn track_skip(&mut self) {
        if let Some(t) = self
            .stitched
            .as_mut()
            .and_then(|s| s.active_tracking.as_mut())
        {
            let urls = t.skip();
            if !urls.is_empty() {
                let _ = self.jobs.try_send(AppJob::Tracking(urls));
            }
        }
    }

    pub(super) fn start_break(
        &mut self,
        position: f64,
        trigger: Trigger,
        autoplay: bool,
        selection: Option<&[String]>,
    ) -> bool {
        let Some(stitched) = &mut self.stitched else {
            return false;
        };
        let c = &mut self.coordinator;
        let Some(info) = &mut c.current_media else {
            return false;
        };
        let ads = &mut info.ads;
        // Players may report zero while a resume seek is still pending.
        // Only count progress past the requested start as another crossing.
        if trigger == Trigger::Seek {
            stitched.main.start_time = position;
        }
        let mut choices = Vec::new();
        for (i, br) in ads.breaks.iter().enumerate() {
            let Some(t) = br["position"].as_f64() else {
                continue;
            };
            if let Some(ids) = selection {
                if let Some(order) = ids.iter().position(|id| br["id"] == *id) {
                    choices.push((i, order as f64));
                }
            } else if (br["isWatched"] != true || self.play_watched_break)
                && match trigger {
                    Trigger::End if t == -1. => true,
                    Trigger::Load => t >= 0. && t == position,
                    // Exclude the departure point so resuming at the break
                    // boundary cannot immediately trigger the same break.
                    Trigger::Seek if position < c.current_time => {
                        t >= position && t < c.current_time
                    }
                    Trigger::Seek => t > c.current_time && t <= position,
                    Trigger::Progress | Trigger::End => {
                        t > c.current_time.max(stitched.main.start_time) && t <= position
                    }
                }
            {
                // Only a seek picks the nearest break. A sparse progress or
                // final report may cross several breaks before the post-roll.
                let order = match trigger {
                    Trigger::Seek => (position - t).abs(),
                    Trigger::End if t == -1. => f64::INFINITY,
                    _ => t,
                };
                choices.push((i, order));
            }
        }
        choices.sort_by(|a, b| a.1.total_cmp(&b.1));
        stitched.selected = choices
            .into_iter()
            .map(|(i, _)| i)
            .filter(|&i| {
                ads.breaks[i]["id"]
                    .as_str()
                    .is_some_and(|id| !stitched.omitted.iter().any(|key| key == id))
            })
            .collect();
        if selection.is_none() && trigger == Trigger::Seek {
            stitched.selected.truncate(1);
        }
        if stitched.selected.is_empty() {
            return false;
        }
        stitched.impressions.clear();
        stitched.substitutions = 0;
        stitched.post = trigger == Trigger::End;
        stitched.main.start_time = position;
        stitched.main.autoplay = autoplay;
        stitched.elapsed = 0.;
        self.discard_preload();
        true
    }
    pub(super) fn accept_break(&mut self, resolution: Resolution) -> Option<i64> {
        if self.coordinator.generation != resolution.generation {
            return None;
        }
        let stitched = self.stitched.as_mut()?;
        if !resolution.failures.is_empty() {
            let _ = self.jobs.try_send(AppJob::Tracking(resolution.failures));
        }
        if !resolution.generated.is_empty() {
            // A wrapper chain can emit several error beacons even when a fallback
            // succeeds. Count only requests that yielded no playable creative.
            let failed = resolution
                .generated
                .iter()
                .filter(|(_, _, ads)| ads.is_empty())
                .count();
            if failed > 0 {
                let _ = self.jobs.try_send(AppJob::BreakClipErrors(
                    BreakClipError::Resolution,
                    failed.min(vast::MAX_ADS),
                ));
            }
            let ads = &mut self.coordinator.current_media.as_mut()?.ads;
            let mut creatives = serde_json::Map::new();
            for (id, key, generated) in resolution.generated {
                let Some(keys) = ads
                    .breaks
                    .iter_mut()
                    .find(|b| b["id"] == id)
                    .and_then(|b| b["breakClipIds"].as_array_mut())
                else {
                    continue;
                };
                let Some(index) = keys.iter().position(|k| *k == key) else {
                    continue;
                };
                keys.splice(
                    index..=index,
                    generated.iter().map(|ad| ad.clip["id"].clone()),
                );
                for mut ad in generated {
                    let mut clip = ad.clip.clone();
                    let name = clip["id"].as_str()?.to_owned();
                    creatives.insert(name.clone(), ad.creative.take());
                    stitched.generated.insert(name.clone(), ad);
                    // Queue snapshots and status carry only a public identifier.
                    clip["contentId"] = name.into();
                    ads.break_clips.push(clip);
                }
            }
            let _ = self
                .jobs
                .try_send(AppJob::Creatives(Value::Object(creatives)));
            self.coordinator.sync_queue_metadata();
        }
        let queued = stitched.clips.len();
        for (br, clips) in resolution.groups {
            let Some(id) = br["id"].as_str() else {
                continue;
            };
            let before = stitched.clips.len();
            for clip in clips {
                let Some(key) = clip["id"].as_str() else {
                    continue;
                };
                let Some(url) = clip["contentUrl"]
                    .as_str()
                    .or_else(|| clip["contentId"].as_str())
                else {
                    continue;
                };
                let Some(mime) = clip["contentType"]
                    .as_str()
                    .filter(|v| !v.trim().is_empty())
                else {
                    continue;
                };
                if !vast::valid_url(url) {
                    continue;
                }
                let mut media = PlaybackMedia::new(
                    &self.channel.id,
                    vec![PlaybackStream::url(url, mime)],
                    StreamType::Buffered,
                );
                if let Some(ad) = stitched.generated.get(key) {
                    media.streams.extend(ad.alternatives.iter().cloned());
                }
                media.title = clip["title"].as_str().map(str::to_owned);
                media.duration = clip["duration"].as_f64();

                stitched.clips.push_back(Clip {
                    media,
                    status: ClientBreak {
                        break_id: id.to_owned(),
                        break_clip_id: key.to_owned(),
                        current_break_time: 0.,
                        current_break_clip_time: 0.,
                        when_skippable: clip["whenSkippable"].as_f64().filter(|t| *t >= 0.),
                    },
                });
            }
            if before == stitched.clips.len() {
                stitched.omitted.push(id.to_owned());
            }
        }
        if resolution.replacement.is_some() {
            // Keep the remaining pod in place behind the substitute.
            stitched.substitutions += stitched.clips.len() - queued;
            stitched.clips.rotate_left(queued);
        }
        Some(resolution.request)
    }
}

impl DeviceHub {
    pub(super) async fn resolve_break(&mut self, id: &str, request: i64) {
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        let Some(stitched) = session.stitched.as_mut() else {
            return;
        };
        let c = &mut session.coordinator;
        let Some(info) = &c.current_media else { return };
        let ads = &info.ads;
        let groups = stitched
            .selected
            .drain(..)
            .filter_map(|index| {
                let br = ads.breaks.get(index)?;
                let mut seen = std::collections::HashSet::new();
                let clips = br["breakClipIds"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .filter(|id| seen.insert(*id))
                    .filter_map(|id| {
                        stitched
                            .generated
                            .get(id)
                            .map(|ad| &ad.clip)
                            .or_else(|| stitched.private.get(id))
                            .or_else(|| ads.break_clips.iter().find(|clip| clip["id"] == id))
                            .cloned()
                    })
                    .collect();
                Some((br.clone(), clips))
            })
            .collect();
        // Ignore late reports from the programme as well as late resolutions
        // after another LOAD or STOP. The ordered worker runs receiver JS off-hub.
        c.generation += 1;
        let mut job = Resolution::new(c.generation, request, ads, stitched.main.start_time);
        job.groups = groups;
        if c.player_state == PlayerState::Playing && !stitched.post {
            self.player
                .send(PlayerCommand::Pause {
                    session_id: id.into(),
                })
                .await;
        }
        if let Err(err) = session.jobs.try_send(AppJob::ResolveBreak(job)) {
            if let AppJob::ResolveBreak(mut failed) = err.into_inner() {
                for (_, clips) in &mut failed.groups {
                    clips.clear();
                }
                session.accept_break(failed);
            }
            self.next_clip(id, request).await;
        }
    }

    pub(super) async fn next_clip(&mut self, id: &str, request: i64) {
        let route = format!("{id}-ad");
        self.proxy.unregister_manifest(&route);
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        let Some(stitched) = &mut session.stitched else {
            return;
        };
        let c = &mut session.coordinator;
        let previous = c.client_break.take();
        if previous.is_some()
            && matches!(c.player_state, PlayerState::Playing | PlayerState::Paused)
        {
            stitched.main.autoplay = c.player_state == PlayerState::Playing;
        }
        c.generation += 1;
        let generation = c.generation;
        stitched.active_tracking = None;
        stitched.retry = None;
        let clip = stitched.clips.pop_front();
        let mut payload = if let Some(mut clip) = clip {
            if let Some(prev) = previous.filter(|p| p.break_id == clip.status.break_id) {
                stitched.elapsed = prev.current_break_time;
            } else {
                stitched.elapsed = clip.status.current_break_time;
            }
            clip.media.autoplay = stitched.main.autoplay;
            clip.status.current_break_time = stitched.elapsed;
            c.current_time = c
                .current_media
                .as_ref()
                .and_then(|m| {
                    m.ads
                        .breaks
                        .iter()
                        .find(|br| br["id"] == clip.status.break_id)
                })
                .map(|br| break_position(br, stitched.main.start_time))
                .unwrap_or(stitched.main.start_time);
            stitched.active_tracking = stitched
                .generated
                .get(&clip.status.break_clip_id)
                .map(|ad| ad.tracking.clone());
            c.client_break = Some(clip.status);
            // Give each candidate a fresh load ID so late error callbacks
            // cannot end the replacement or advance to the next ad.
            if clip.media.streams.len() > 1 {
                let remaining = clip.media.streams.split_off(1);
                let mut retry = clip.media.clone();
                retry.streams = remaining;
                stitched.retry = Some((std::time::Instant::now(), retry));
            }
            self.attach_proxies(id, &route, generation, clip.media).1
        } else if stitched.post {
            let end = stitched.main.start_time;
            self.player
                .send(PlayerCommand::Stop {
                    session_id: id.into(),
                })
                .await;
            if request != 0 {
                let status = c.status_response(request);
                self.broadcast(id, cast_receiver::namespace::MEDIA, &status)
                    .await;
            }
            self.apply_state(
                id,
                PlayerState::Idle,
                end,
                None,
                Some(IdleReason::Finished),
                true,
            )
            .await;
            return;
        } else {
            c.current_time = stitched.main.start_time;
            let mut main = stitched.main.clone();
            main.playback_rate = c.playback_rate;
            if c.track_control {
                main.active_track_ids = Some(c.player_track_ids());
            }
            main
        };
        payload.load_id = Some(generation);
        self.transition(id, request, |c| {
            c.player_state = PlayerState::Buffering;
            c.buffered_until = None;
            c.idle_reason = None;
        })
        .await;
        self.load_player(id, payload).await;
        self.notify_app(id).await;
    }

    async fn clip_failed(&mut self, id: &str) {
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        let Some(stitched) = session.stitched.as_mut() else {
            return;
        };
        if let Some((_, media)) = stitched.retry.take() {
            if let Some(mut status) = session.coordinator.client_break.take() {
                status.current_break_time = stitched.elapsed;
                status.current_break_clip_time = 0.;
                stitched.clips.push_front(Clip { media, status });
            }
            self.next_clip(id, 0).await;
            return;
        }
        let _ = session
            .jobs
            .try_send(AppJob::BreakClipErrors(BreakClipError::Playback, 1));
        if let Some(tracking) = stitched.active_tracking.take() {
            let urls = tracking.playback_failed();
            if !urls.is_empty() {
                let _ = session.jobs.try_send(AppJob::Tracking(urls));
            }
            let c = &mut session.coordinator;
            if let (Some(status), Some(info)) = (&c.client_break, &c.current_media) {
                if let Some(ad) = stitched
                    .generated
                    .get(&status.break_clip_id)
                    .filter(|ad| stitched.substitutions < vast::MAX_ADS && ad.reserves.available())
                {
                    // Invalidate duplicate failures before the worker fetches
                    // a replacement. A later stop or load cancels its result.
                    c.generation += 1;
                    let mut job =
                        Resolution::new(c.generation, 0, &info.ads, stitched.main.start_time);
                    job.replacement = Some(Replacement {
                        break_id: status.break_id.clone(),
                        clip_id: status.break_clip_id.clone(),
                        reserves: ad.reserves.clone(),
                        limit: vast::MAX_ADS - stitched.substitutions,
                    });
                    if session.jobs.try_send(AppJob::ResolveBreak(job)).is_ok() {
                        return;
                    }
                }
            }
        }
        self.next_clip(id, 0).await;
    }

    pub(super) async fn clip_report(&mut self, id: &str, report: PlayerReport) {
        let PlayerReport::State {
            video_info,
            player_state,
            current_time,
            duration,
            idle_reason,
            ..
        } = report
        else {
            if matches!(report, PlayerReport::Error { .. }) {
                self.clip_failed(id).await;
            }
            return;
        };
        if idle_reason == Some(IdleReason::Error) {
            self.clip_failed(id).await;
            return;
        }
        if matches!(
            idle_reason,
            Some(IdleReason::Cancelled | IdleReason::Interrupted)
        ) {
            self.stop_playback(id, 0).await;
            return;
        }
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        let Some(stitched) = session.stitched.as_mut() else {
            return;
        };
        let c = &mut session.coordinator;
        c.set_video_info(video_info);
        let Some(ad) = &mut c.client_break else {
            return;
        };
        // Some decoders report PLAYING at zero and then EOF for an
        // unopenable file. Wait for progress before discarding alternatives
        // or firing impressions. Short clips can legitimately end between
        // samples, so only retry when EOF arrives before the clip could end.
        if let Some((opened, candidate)) = &stitched.retry {
            if current_time == 0. {
                if player_state == PlayerState::Playing {
                    return;
                }
                if idle_reason == Some(IdleReason::Finished)
                    && candidate
                        .duration
                        .is_some_and(|d| opened.elapsed().as_secs_f64() < d / 2.)
                {
                    self.clip_failed(id).await;
                    return;
                }
            }
        }
        // Some players report their last periodic sample at EOF.
        let elapsed = if idle_reason == Some(IdleReason::Finished) {
            duration.unwrap_or(current_time).max(current_time)
        } else {
            current_time
        };
        let finished = idle_reason == Some(IdleReason::Finished);
        if player_state == PlayerState::Playing || finished {
            stitched.retry = None;
        }
        if let Some(t) = &mut stitched.active_tracking {
            if player_state == PlayerState::Playing && !finished {
                t.started(&mut stitched.impressions);
            }
            let urls = t.report(player_state, elapsed, finished);
            if !urls.is_empty() {
                let _ = session.jobs.try_send(AppJob::Tracking(urls));
            }
        }
        ad.current_break_clip_time = elapsed;
        ad.current_break_time = stitched.elapsed + elapsed;
        if player_state == PlayerState::Idle {
            self.next_clip(id, 0).await;
            return;
        }
        if player_state == PlayerState::Playing {
            if let Some(media) = &mut c.current_media {
                if let Some(br) = media
                    .ads
                    .breaks
                    .iter_mut()
                    .find(|br| br["id"] == ad.break_id && br["isWatched"] != true)
                {
                    br["isWatched"] = true.into();
                    c.sync_queue_metadata();
                }
            }
        }
        self.transition(id, 0, |c| c.player_state = player_state)
            .await;
        self.notify_app(id).await;
    }
}
