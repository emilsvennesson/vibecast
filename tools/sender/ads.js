const context = cast.framework.CastReceiverContext.getInstance();
const player = context.getPlayerManager();
const manager = player.getBreakManager();
let decisions = 0;
manager.setBreakSeekInterceptor(data => {
  if (!(data instanceof cast.framework.breaks.BreakSeekData)) throw Error();
  decisions++;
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
player.setMessageInterceptor("MEDIA_STATUS", status => {
  status.customData = {decisions};
  return status;
});
context.start();
