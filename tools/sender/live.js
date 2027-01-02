const context = cast.framework.CastReceiverContext.getInstance();
const player = context.getPlayerManager();
const changes = [];
player.setMessageInterceptor("LOAD",async request=>{
  if (!request.media.customData?.probeHdr) return request;
  const results = [];
  for (const [codec,transferFunction] of [
    ["hvc1.2.4.L120","pq"],["hvc1.1.6.L120","pq"],["hvc1.2.4.L120","hlg"],
    ["vp09.02.40.10","hlg"],["vp09.00.40.08","hlg"],["av01.0.08M.10","pq"],
  ]) {
    const video = {contentType:`video/mp4; codecs="${codec}"`,width:1920,height:1080,
      framerate:30,bitrate:6000000,transferFunction};
    const result = await navigator.mediaCapabilities.decodingInfo({type:"media-source",video});
    if (result.supported) results.push(codec+" "+transferFunction);
  }
  request.media.metadata = {metadataType:0,title:results.join(", ")};
  return request;
});
player.addEventListener(cast.framework.events.EventType.ALL, event => {
  if (event instanceof cast.framework.events.LiveStatusEvent) {
    if (!(event.liveSeekableRange instanceof cast.framework.messages.LiveSeekableRange)) throw Error();
    changes.push(event.type);
  }
});
player.setMessageInterceptor("MEDIA_STATUS", status => {
  if (status.videoInfo) {
    const {VideoInformation,HdrType} = cast.framework.messages;
    const {width,height,hdrType} = status.videoInfo;
    if (!(status.videoInfo instanceof VideoInformation) ||
        new VideoInformation(width,height,hdrType).hdrType !== hdrType ||
        ![HdrType.SDR,HdrType.HDR,HdrType.DV].includes(hdrType)) throw Error();
  }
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
