// Reject a lossy adapter even if the native player can open the URL directly.
const context = cast.framework.CastReceiverContext.getInstance();
const player = context.getPlayerManager();
let app;
context.addEventListener(cast.framework.system.EventType.READY, () => {
  app = context.getApplicationData();
});
player.setMessageInterceptor("LOAD", request => {
  if (app?.id !== "CC1AD845" || !app.launchingSenderId ||
      app.sessionId !== request.customData.session) throw Error();
  const {media, queueData} = request;
  if (request.credentials !== "fixture-secret" || request.credentialsType !== "fixture" ||
      request.loadOptions?.fixture !== true || request.sequenceNumber !== 0 ||
      request.mediaSessionId !== 0 || request.customData?.source !== "request" ||
      media.customData?.source !== "media" || media.metadata?.studio !== "Fixture" ||
      media.tracks?.[0].isInband !== true || media.hlsSegmentFormat !== "FMP4" ||
      media.breaks?.[0].id !== "example" || media.extension?.value !== 42) throw Error();
  if (queueData) {
    if (queueData.id !== "playlist" || queueData.items[0].customData.source !== "item" ||
        request.currentTime !== 0 ||
        media.contentId !== "second") throw Error();
  } else if ("currentTime" in request || media.contentId !== "first") throw Error();
  media.metadata.title = "Received " + media.contentId;
  request.resolved = true;
  return request;
});
player.setMediaPlaybackInfoHandler(async (request, config) => {
  if (!request.resolved || config.shakaConfig.fixture.used) return null;
  config.shakaConfig.fixture.used = true;
  return config;
});
player.setMediaUrlResolver(request => request.customData.url);
player.addEventListener("PLAYING", () => {
  const info = player.getMediaInformation();
  if (!info || info.contentUrl || info.metadata.title !== "Received " + info.contentId) return;
  player.setMediaInformation({
    ...info,
    metadata: {...info.metadata, title:"Playing " + info.contentId, studio:"Updated"},
  }, true);
});
context.start({playbackConfig:{shakaConfig:{fixture:{used:false}}}});
