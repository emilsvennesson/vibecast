const context = cast.framework.CastReceiverContext.getInstance();
const player = context.getPlayerManager();
const manager = player.getBreakManager();
const failures = [];
player.addEventListener("ERROR", event => {
  if (event instanceof cast.framework.events.ErrorEvent)
    failures.push([event.detailedErrorCode, event.severity, event.error === undefined]);
});
manager.setVastTrackingInterceptor(async url => url.endsWith("/wrapper") ? null : url + "?ok");
player.setMessageInterceptor("LOAD", request => {
  const ads = new cast.framework.messages.VastAdsRequest();
  ads.adTagUrl = location.origin + "/schedule.xml";
  request.media.vmapAdsRequest = ads;
  return request;
});
player.setMessageInterceptor("MEDIA_STATUS", entry => {
  const clip = player.getBreakManager().getBreakClipById(entry.breakStatus?.breakClipId);
  const info = manager.getCreativeInfoByClipId(clip?.id);
  entry.customData = {title:clip?.title,creative:info?.creativeId,ad:info?.creativeAdId};
  if (failures.length) entry.customData.failures = failures;
  return entry;
});
context.start();
