// Reject a lossy adapter even if the native player can open the URL directly.
const context = cast.framework.CastReceiverContext.getInstance();
const player = context.getPlayerManager();
player.setMessageInterceptor("LOAD", request => {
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
  media.contentUrl = request.customData.url;
  return request;
});
context.start();
