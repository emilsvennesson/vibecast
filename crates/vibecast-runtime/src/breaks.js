// The host owns the playback timeline. Derive receiver events from the
// unmodified status so repeated sender polls never replay a transition.
globalThis.__breaks = (getMedia, update, emit, events, enqueue) => {
  class VastAdsRequest {}
  class CreativeInformation {}
  const creatives = new Map();
  let trackingInterceptor;
  function setCreatives(data) {
    for (const [id, info] of Object.entries(data))
      creatives.set(id,Object.assign(new CreativeInformation(),info));
  }
  async function tracking(urls) {
    if (!trackingInterceptor) return urls;
    const out = [];
    for (const url of urls) {
      try {
        const result = await trackingInterceptor(url);
        if (typeof result === "string" && result) out.push(result);
      } catch {
        // An unsuccessful callback suppresses only its own beacon.
      }
    }
    return out;
  }
  class Break {
    constructor(id, breakClipIds, position) {
      Object.assign(this,{id,breakClipIds,position,isWatched:false});
    }
  }
  class BreakClip {
    constructor(id) { this.id = id; }
  }
  class BreakStatus {
    constructor(currentBreakTime, currentBreakClipTime) {
      Object.assign(this,{currentBreakTime,currentBreakClipTime});
    }
  }
  class BreakSeekData {
    constructor(seekFrom, seekTo, breaks) { Object.assign(this,{seekFrom,seekTo,breaks}); }
  }
  class BreakClipLoadInterceptorContext {
    constructor(brk) { this.break = brk; }
  }
  let active, pending, seekInterceptor, clipInterceptor, prepared;
  let playWatched = false;
  const syncReplay = () => enqueue({type:"playWatchedBreak",data:playWatched});
  const resolved = new Map();
  function reset() {
    active = pending = prepared = undefined;
    resolved.clear();
    creatives.clear();
    if (playWatched) syncReplay();
  }
  async function prepare(br, clips) {
    if (!clipInterceptor || br.isEmbedded) return clips;
    const context = new BreakClipLoadInterceptorContext(br);
    const result = [];
    for (const original of clips) {
      // A receiver may resolve a signed URL. Keep it off the public MediaInformation.
      const copy = JSON.parse(JSON.stringify(original));
      try {
        const updated = await clipInterceptor(copy,context);
        for (const clip of Array.isArray(updated) ? updated : [updated]) {
          if (clip && typeof clip.id === "string" && clip.id) result.push(clip);
        }
      } catch (error) {
        await emit(new events.ErrorEvent(events.DetailedErrorCode.BREAK_CLIP_LOADING_ERROR,
          error,undefined,events.ErrorSeverity.RECOVERABLE));
      }
    }
    return result;
  }
  async function resolve(br, clips) {
    const current = manager.getBreakById(br.id) ?? br;
    const result = prepared?.br === current ? prepared.clips : await prepare(current,clips);
    if (prepared?.br === current) prepared = undefined;
    resolved.set(br.id,result);
    return result;
  }
  async function prepareNext(id) {
    const previous = manager.getBreakById(id);
    if (!clipInterceptor || !previous || previous.isEmbedded || previous.position < 0) return;
    const br = manager.getBreaks().filter(b => !b.isEmbedded && !b.isWatched &&
      (b.position === -1 || b.position > previous.position))
      .sort((a,b) => (a.position === -1 ? Infinity : a.position) -
                     (b.position === -1 ? Infinity : b.position))[0];
    if (!br || prepared?.br === br || resolved.has(br.id)) return;
    const clips = (br.breakClipIds ?? []).map(key => manager.getBreakClipById(key)).filter(Boolean);
    prepared = {br,clips:await prepare(br,clips)};
  }
  class BreakManager {
    getCreativeInfoByClipId(id) { return creatives.get(id) ?? null; }
    setVastTrackingInterceptor(callback) {
      if (callback != null && typeof callback !== "function") throw TypeError("expected tracking interceptor");
      trackingInterceptor = callback;
    }
    getPlayWatchedBreak() { return playWatched; }
    setPlayWatchedBreak(value) {
      playWatched = Boolean(value);
      if (getMedia()) syncReplay();
    }
    setBreakClipLoadInterceptor(callback) {
      if (callback != null && typeof callback !== "function") throw TypeError("expected clip interceptor");
      clipInterceptor = callback;
      prepared = undefined;
    }
    setBreakSeekInterceptor(callback) {
      if (callback != null && typeof callback !== "function") throw TypeError("expected seek interceptor");
      seekInterceptor = callback;
    }
    getBreaks() { return getMedia()?.breaks ?? []; }
    getBreakClips() { return getMedia()?.breakClips ?? []; }
    getBreakById(id) { return this.getBreaks().find(b => b.id === id) ?? null; }
    getBreakClipById(id) { return this.getBreakClips().find(c => c.id === id) ?? null; }
    getBreakClipCurrentTimeSec() { return active?.currentBreakClipTime ?? null; }
    getBreakClipDurationSec() { return active?.duration ?? null; }
    addBreak(data, clips, broadcast = true) {
      const media = getMedia();
      if (!media || media.vmapAdsRequest || this.getBreaks().some(b => !b.isEmbedded) ||
          !data?.isEmbedded || !data.expanded || !Number.isFinite(data.position) ||
          data.position < 0 || !data.id || this.getBreakById(data.id) ||
          !Array.isArray(clips) || !clips.length) return false;
      const ids = new Set();
      let duration = 0;
      for (const clip of clips) {
        if (!clip?.id || ids.has(clip.id) || this.getBreakClipById(clip.id) ||
            !Number.isFinite(clip.duration) || clip.duration <= 0) return false;
        ids.add(clip.id);
        duration += clip.duration;
      }
      if (!Number.isFinite(duration)) return false;
      Object.assign(data,{duration,breakClipIds:[...ids]});
      update({...media,breaks:[...this.getBreaks(),data].sort((a,b) => a.position-b.position),
        breakClips:[...this.getBreakClips(),...clips]},broadcast);
      return true;
    }
    removeBreakById(id) {
      const removed = this.getBreakById(id);
      if (!removed?.isEmbedded || !removed.expanded) return false;
      const breaks = this.getBreaks().filter(b => b.id !== id);
      const breakClips = this.getBreakClips().filter(c => !removed.breakClipIds?.includes(c.id) ||
        breaks.some(b => b.breakClipIds?.includes(c.id)));
      update({...getMedia(),breaks,breakClips},true);
      return true;
    }
  }
  const manager = new BreakManager();
  function select(message, from) {
    if (!seekInterceptor || message.type !== "SEEK") return;
    const to = Number.isFinite(message.relativeTime)
      ? Math.max(0,from + message.relativeTime) : message.currentTime;
    if (!Number.isFinite(to) || to < 0 || to === from) return;
    const crossed = manager.getBreaks().filter(b => b.position >= 0 &&
      (from < to ? from < b.position && b.position <= to : to <= b.position && b.position < from))
      .sort((a,b) => a.position-b.position);
    if (!crossed.length) return;
    const ids = new Set(crossed.map(b => b.id));
    function apply(choice) {
      if (choice == null) return [];
      if (!Number.isFinite(choice.seekTo) || choice.seekTo < 0 || !Array.isArray(choice.breaks))
        throw TypeError("invalid break selection");
      const selected = choice.breaks.map(b => {
        if (!ids.delete(b.id)) throw TypeError("unknown or duplicate break");
        return b.id;
      });
      message.currentTime = choice.seekTo;
      delete message.relativeTime;
      return selected;
    }
    async function failed(error) {
      await emit(new events.ErrorEvent(events.DetailedErrorCode.BREAK_SEEK_INTERCEPTOR_ERROR,error));
      return [];
    }
    try {
      const choice = seekInterceptor(new BreakSeekData(from,to,crossed));
      return typeof choice?.then === "function"
        ? Promise.resolve(choice).then(apply).catch(failed) : apply(choice);
    } catch (error) {
      return failed(error);
    }
  }
  function request({type, requestId}) {
    if (active && (type === "SKIP_AD" || type === "SEEK")) {
      pending = {requestId, reason:type === "SKIP_AD" ? "SKIPPED" : "BREAK_INTERRUPTED"};
    }
  }
  async function status(entry, requestId) {
    const media = getMedia();
    if (media && entry.media?.breaks && (media.vmapAdsRequest ||
        entry.media.breakClips?.some(c=>typeof c?.id === "string" && c.id.startsWith("GENERATED:")))) {
      media.breaks = entry.media.breaks;
      media.breakClips = entry.media.breakClips;
    }
    const next = entry.breakStatus;
    if (next && entry.playerState === "PLAYING") {
      const current = manager.getBreakById(next.breakId);
      if (current) current.isWatched = true;
    }
    const previous = active;
    const sameBreak = previous && next && previous.breakId === next.breakId;
    const sameClip = sameBreak && previous.breakClipId === next.breakClipId;
    const fire = (type, clip, reason) => emit(new events.BreaksEvent(type,entry.currentTime,
      clip.index,clip.total,clip.whenSkippable,reason,clip.breakClipId,clip.breakId));
    if (previous && !sameClip) {
      const interrupted = !manager.getBreakById(previous.breakId) ||
        (entry.idleReason && entry.idleReason !== "FINISHED");
      const reason = pending && pending.requestId === requestId ? pending.reason :
        interrupted ? "BREAK_INTERRUPTED" : !previous.started ? "ERROR" : "END_OF_STREAM";
      await fire("BREAK_CLIP_ENDED",previous,reason);
      if (!sameBreak) await fire("BREAK_ENDED",previous,reason);
    }
    if (!sameClip || pending?.requestId === requestId) pending = null;
    active = null;
    if (!next) {
      if (previous && entry.playerState !== "IDLE") await prepareNext(previous.breakId);
      return;
    }
    const br = manager.getBreakById(next.breakId);
    const clips = resolved.get(next.breakId)?.filter(c => !c.vastAdsRequest);
    const ids = clips?.some(c=>c.id === next.breakClipId) ? clips.map(c=>c.id) : br?.breakClipIds ?? [];
    active = {...next,index:ids.indexOf(next.breakClipId),total:ids.length,
      started:sameClip && previous.started,
      duration:clips?.find(c => c.id === next.breakClipId)?.duration ??
        manager.getBreakClipById(next.breakClipId)?.duration};
    if (!sameBreak) await fire("BREAK_STARTED",active);
    if (!sameClip && !br?.isEmbedded) await fire("BREAK_CLIP_LOADING",active);
    if (!active.started && (br?.isEmbedded || entry.playerState === "PLAYING")) {
      active.started = true;
      await fire("BREAK_CLIP_STARTED",active);
    }
  }
  return {CreativeInformation,setCreatives,tracking,BreakManager,BreakSeekData,BreakClipLoadInterceptorContext,resolve,reset,manager,status,request,select,messages:{Break,BreakClip,BreakStatus,VastAdsRequest}};
};
