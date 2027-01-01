const context = cast.framework.CastReceiverContext.getInstance();
const player = context.getPlayerManager();
const changes = [];
player.addEventListener(cast.framework.events.EventType.ALL, event => {
  if (event instanceof cast.framework.events.LiveStatusEvent) {
    if (!(event.liveSeekableRange instanceof cast.framework.messages.LiveSeekableRange)) throw Error();
    changes.push(event.type);
  }
});
player.setMessageInterceptor("MEDIA_STATUS", status => {
  if (status.liveSeekableRange) {
    const range = player.getLiveSeekableRange();
    if (!(range instanceof cast.framework.messages.LiveSeekableRange) ||
        range.start !== status.liveSeekableRange.start ||
        player.getRawSeekableRange().end !== range.end ||
        player.getStartAbsoluteTime() !== 1700000000 ||
        player.getMediaTimeForAbsoluteTime(1700000012) !== 12 ||
        player.getAbsoluteTimeForMediaTime(12) !== 1700000012) throw Error();
    status.customData = changes;
  }
  return status;
});
context.start();
