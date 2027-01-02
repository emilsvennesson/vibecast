const context = cast.framework.CastReceiverContext.getInstance();
const player = context.getPlayerManager();
const manager = player.getBreakManager();
let decisions = 0;
const failures = [];
player.addEventListener("ERROR", e => {
  if (e instanceof cast.framework.events.ErrorEvent)
    failures.push(e.detailedErrorCode);
});
manager.setBreakSeekInterceptor(async data => {
  await Promise.resolve();
  if (!(data instanceof cast.framework.breaks.BreakSeekData)) throw Error();
  decisions++;
  if (data.seekTo === 38) {
    await new Promise(resolve => setTimeout(resolve, 20));
    return {...data, seekTo:39, breaks:[]};
  }
  if (data.seekTo === 35) {
    if (data.breaks.map(b => b.id).join() !== "early,late") throw Error();
    // Play both, including the previously watched one.
    return data;
  }
  if (data.seekTo === 3) return null;
  if (data.seekTo === 36) {
    data.breaks = data.breaks.filter(b => b.id === "early");
    data.seekTo = 37;
    return data;
  }
  throw Error();
});
player.setMessageInterceptor("GET_STATUS", request => {
  if (request.customData?.scriptSeek) player.seek(38);
  return request;
});
player.setMessageInterceptor("MEDIA_STATUS", status => {
  status.customData = {decisions, failures};
  return status;
});
context.start();
