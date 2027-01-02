const context = cast.framework.CastReceiverContext.getInstance();
const player = context.getPlayerManager();
const changes = [];
player.setMessageInterceptor("LOAD",async request=>{
  if (!request.media.customData?.probeHdr) return request;
  if (!context.canDisplayType("video/mp4", '"avc1.64002A, mp4a.40.2"') ||
      !context.canDisplayType('video/mp4; codecs="avc1.64002A, mp4a.40.2"') ||
      context.canDisplayType("video/mp4", '"avc1.64002A, unknown"') ||
      context.canDisplayType("video/mp4", '"avc1.64002A, "') ||
      context.canDisplayType("video/webm", "avc1.64002A") ||
      context.canDisplayType("audio/webm", "mp4a.40.2"))
    throw Error("container codec list");
  for (const [codec,width,height,framerate,bitrate,supported,smooth] of [
    ["avc1.64002A",1920,1080,59.94,8000000,true,true],
    ["avc1.640033",3840,2160,30,20000000,true,false],
    ["avc1.640034",3840,2160,60,35000000,false,false],
  ]) {
    const video = {contentType:`video/mp4; codecs="${codec}"`,width,height,framerate,bitrate};
    const info = await navigator.mediaCapabilities.decodingInfo({type:"media-source",video});
    if (context.canDisplayType("video/mp4",codec,width,height,framerate)!==supported ||
        context.canDisplayType("video/mp4",'"'+codec+', mp4a.40.2"',width,height,framerate)!==supported ||
        info.supported!==supported || info.smooth!==smooth || info.powerEfficient!==smooth)
      throw Error("frame rate");
    if (info.powerEfficient) {
      const file = await navigator.mediaCapabilities.decodingInfo({type:"file",video});
      const other = await navigator.mediaCapabilities.decodingInfo({
        type:"media-source",video:{...video,bitrate:bitrate*2},
      });
      if (file.powerEfficient || other.powerEfficient) throw Error("mismatched prediction");
    }
  }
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
