// CAF counters live for the receiver session. An element's frame counters
// and an item's completion percentage have shorter lifetimes.
globalThis.__playbackStats = (() => {
  const videoCounts = __videoCounts;
  delete globalThis.__videoCounts;
  const sessionFrames = {};
  let lastQuality;
  // Players send cumulative counters. Repeated state notifications must not
  // inflate them, and a physical reload can continue the same MSE attachment.
  function observeQuality(q,activeElement) {
    if (!q) return;
    if (q.loadId !== lastQuality?.loadId) {
      const owner = activeElement instanceof HTMLVideoElement ? new WeakRef(activeElement) : null;
      lastQuality = {loadId:q.loadId,owner};
    }
    const element = lastQuality.owner?.deref();
    const counts = element && {...videoCounts.get(element)};
    for (const [input,key] of [["totalVideoFrames","decodedFrames"],
      ["droppedVideoFrames","droppedFrames"],["corruptedVideoFrames","corruptedFrames"]]) {
      if (q[input] == null) continue;
      const delta = q[input] - (lastQuality[input] ?? 0);
      if (delta < 0) continue;
      lastQuality[input] = q[input];
      sessionFrames[key] = (sessionFrames[key] ?? 0) + delta;
      if (counts) counts[key] = (counts[key] ?? 0) + delta;
    }
    if (element) videoCounts.set(element,counts);
  }

  // Wall time labels transitions. Only the monotonic clock measures duration.
  const history = [];
  const elapsed = {playing:0,paused:0,buffering:0};
  let active, since, video, metrics, duration, completionPercent = NaN;
  function transition(next) {
    if (active?.state === next) return;
    const now = performance.now();
    if (active) {
      active.duration = (now - since) / 1000;
      if (active.state !== "ended") elapsed[active.state] += active.duration;
    }
    active = undefined;
    if (!next) return;
    since = now;
    active = {state:next,timestamp:Date.now()/1000,duration:0};
    // Keep totals independent of the history window on long-lived receivers.
    if (history.length === 256) history.shift();
    history.push(active);
  }
  function begin() {
    completionPercent = NaN;
    duration = video = metrics = undefined;
  }
  function observe(state,element,measurements) {
    observeQuality(state.videoQuality,element);
    const idle = state.playerState === "IDLE";
    const ended = idle && state.idleReason === "FINISHED";
    transition(idle ? (ended ? "ended" : undefined) : state.playerState.toLowerCase());
    metrics = idle ? undefined : measurements;
    video = idle ? undefined : state.videoInfo;
    if (Number.isFinite(state.duration) && state.duration > 0) duration = state.duration;
    if ((!idle || ended) && duration && Number.isFinite(state.currentTime)) {
      const percent = Math.min(100,100 * state.currentTime / duration);
      completionPercent = Math.max(completionPercent || 0,percent);
    }
  }
  function snapshot() {
    const stateHistory = history.map(entry=>({...entry}));
    const times = {...elapsed};
    if (active) {
      const seconds = (performance.now() - since) / 1000;
      stateHistory.at(-1).duration = seconds;
      if (active.state !== "ended") times[active.state] += seconds;
    }
    const stats = {...metrics,...sessionFrames,stateHistory,completionPercent,
      absolutePlayTime:times.playing,pauseTime:times.paused,bufferingTime:times.buffering,
      playTime:times.playing + times.paused};
    if (metrics?.switchHistory) stats.switchHistory = metrics.switchHistory.map(entry=>({...entry}));
    if (video) {
      stats.width = video.width;
      stats.height = video.height;
    }
    return stats;
  }
  return {begin,observe,snapshot,detach:el=>videoCounts.delete(el)};
})();
