const context = cast.framework.CastReceiverContext.getInstance();
const player = context.getPlayerManager();
player.setMessageInterceptor("LOAD", request => {
  const ads = new cast.framework.messages.VastAdsRequest();
  ads.adTagUrl = location.origin + "/schedule.xml";
  request.media.vmapAdsRequest = ads;
  return request;
});
player.setMessageInterceptor("MEDIA_STATUS", entry => {
  const clip = player.getBreakManager().getBreakClipById(entry.breakStatus?.breakClipId);
  entry.customData = {title:clip?.title};
  return entry;
});
context.start();
