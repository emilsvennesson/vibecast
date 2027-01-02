// Opaque clip IDs only become playable through this receiver's callback.
const context = cast.framework.CastReceiverContext.getInstance();
const player = context.getPlayerManager();
const manager = player.getBreakManager();
if (manager.getPlayWatchedBreak()) throw Error();
manager.setPlayWatchedBreak(true);
if (!manager.getPlayWatchedBreak()) throw Error();
const resolved = [];
const events = [];
manager.setBreakClipLoadInterceptor(async (clip, info) => {
  if (!(info instanceof cast.framework.breaks.BreakClipLoadInterceptorContext) ||
      !info.break.breakClipIds.includes(clip.id)) throw Error();
  await Promise.resolve();
  resolved.push(info.break.id + "/" + clip.id);
  if (resolved.filter(key => key === "mid/second").length === 2)
    manager.setPlayWatchedBreak(false);
  if (clip.id === "omit") return null;
  if (clip.id === "rejected") throw Error("private clip diagnostic");
  if (clip.contentId === "opaque") {
    clip.contentUrl = location.origin + "/second.wav";
    clip.contentType = "audio/wav";
  }
  return clip;
});
player.addEventListener(cast.framework.events.EventType.ALL, event => {
  if (event instanceof cast.framework.events.ErrorEvent)
    events.push([event.detailedErrorCode,event.severity]);
  if (event.type === "BREAK_CLIP_LOADING" || event.type === "BREAK_CLIP_STARTED")
    events.push(event.type + "/" + event.breakClipId);
});
player.setMessageInterceptor("MEDIA_STATUS", status => {
  status.customData = {resolved, events};
  return status;
});
context.start();
