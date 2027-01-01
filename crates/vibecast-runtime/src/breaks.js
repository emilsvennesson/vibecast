// The host owns the playback timeline. Derive receiver events from the
// unmodified status so repeated sender polls never replay a transition.
globalThis.__breaks = (getMedia, update, emit, events) => {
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
  let active, pending, seekInterceptor;
  class BreakManager {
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
    const choice = seekInterceptor(new BreakSeekData(from,to,crossed));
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
  function request({type, requestId}) {
    if (active && (type === "SKIP_AD" || type === "SEEK")) {
      pending = {requestId, reason:type === "SKIP_AD" ? "SKIPPED" : "BREAK_INTERRUPTED"};
    }
  }
  async function status(entry, requestId) {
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
        interrupted ? "BREAK_INTERRUPTED" : "END_OF_STREAM";
      await fire("BREAK_CLIP_ENDED",previous,reason);
      if (!sameBreak) await fire("BREAK_ENDED",previous,reason);
    }
    if (!sameClip || pending?.requestId === requestId) pending = null;
    active = null;
    if (!next) return;
    const ids = manager.getBreakById(next.breakId)?.breakClipIds ?? [];
    active = {...next,index:ids.indexOf(next.breakClipId),total:ids.length,
      duration:manager.getBreakClipById(next.breakClipId)?.duration};
    if (!sameBreak) await fire("BREAK_STARTED",active);
    if (!sameClip) await fire("BREAK_CLIP_STARTED",active);
  }
  return {BreakManager,BreakSeekData,manager,status,request,select,messages:{Break,BreakClip,BreakStatus}};
};
