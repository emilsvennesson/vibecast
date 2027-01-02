// Reject a lossy adapter even if the native player can open the URL directly.
const context = cast.framework.CastReceiverContext.getInstance();
const player = context.getPlayerManager();
const {Command, ErrorData, ErrorType, ErrorReason} = cast.framework.messages;
const {ErrorEvent, DetailedErrorCode, ErrorSeverity} = cast.framework.events;
player.addEventListener("ERROR", e => {
  if (e instanceof ErrorEvent && e.severity === ErrorSeverity.CRITICAL &&
      e.detailedErrorCode === DetailedErrorCode.MEDIA_UNKNOWN && e.error === undefined)
    context.setApplicationState("Playback failed");
});
const beforeStart = player.getSupportedMediaCommands() | player.getCurrentSupportedMediaCommands();
function reject(type) {
  const data = new ErrorData(type);
  if (!("reason" in data) || data.requestId !== 0 || data.reason !== undefined ||
      ErrorReason.UNKNOWN_REASON !== undefined || ErrorType.UNKNOWN_TYPE !== undefined ||
      !Object.values(ErrorReason).includes("DUPLICATE_REQUEST_ID")) throw Error();
  return Object.assign(data, {
    reason: ErrorReason.NOT_AVAILABLE_IN_REGION, requestId:-1,
    severity:ErrorSeverity.RECOVERABLE,
    detailedErrorCode:DetailedErrorCode.DASH_NO_INIT, playerErrorCode:42, itemId:7,
    customData:{fixture:true}, privateField:"fixture-secret",
  });
}
let app, loadSender, profile;
const volumes = [];
const legacy = cast.receiver.CastReceiverManager.getInstance();
let initialVolume, initialDisplay;
const displayEvents = [], visibility = [];
document.addEventListener("visibilitychange", () => visibility.push(document.visibilityState));
context.addEventListener("STANDBY_CHANGED", e => {
  if (e instanceof cast.framework.system.StandbyChangedEvent)
    displayEvents.push(["standby", e.isStandby, context.getStandbyState()]);
});
context.addEventListener("VISIBILITY_CHANGED", e => {
  if (e instanceof cast.framework.system.VisibilityChangedEvent)
    displayEvents.push(["visible", e.isVisible, context.getVisibilityState(), document.hidden]);
});
context.addEventListener("SYSTEM_VOLUME_CHANGED", event => {
  const {level, muted} = legacy.getSystemVolume();
  if (event instanceof cast.framework.system.SystemVolumeChangedEvent &&
      event.data instanceof cast.framework.system.SystemVolumeData &&
      event.data.level === level && event.data.muted === muted) volumes.push([level, muted]);
});
const connected = new Set();
let disconnected = 0;
context.addEventListener("SENDER_CONNECTED", event => {
  const sender = context.getSender(event.senderId);
  if (sender instanceof cast.framework.system.Sender && sender.userAgent === "PyChromecast" &&
      sender.userAgent === event.userAgent && sender.id === event.senderId)
    connected.add(sender.id);
});
context.addEventListener("SENDER_DISCONNECTED", event => {
  if (event.reason === cast.framework.system.DisconnectReason.TRANSPORT_TOO_LONG_INACTIVE &&
      event.userAgent === "PyChromecast" && !context.getSender(event.senderId))
    context.setApplicationState("Sender timed out");
  if (event.reason === cast.framework.system.DisconnectReason.REQUESTED_BY_SENDER &&
      event.userAgent === "PyChromecast" && !context.getSender(event.senderId) &&
      connected.delete(event.senderId)) disconnected++;
});
const breaks = player.getBreakManager();
const transitions = [];
player.addEventListener(cast.framework.events.EventType.ALL, e => {
  if (e instanceof cast.framework.events.BreaksEvent) transitions.push(e.type);
});
player.addEventListener("REQUEST_LOAD", e => { loadSender = e.senderId; });
context.addEventListener(cast.framework.system.EventType.READY, event => {
  const {ReadyEvent, ApplicationData, LaunchedFrom} = cast.framework.system;
  if (!(event instanceof ReadyEvent) || !(event.data instanceof ApplicationData) ||
      event.data.launchedFrom !== LaunchedFrom.CAST) throw Error("missing launch data");
  const info = context.getDeviceInformation();
  const {DeviceInformation,DeviceCapabilities} = cast.framework.system;
  if (DeviceInformation.MODEL_NAME !== "model-name" || !info["model-name"] ||
      !/^[0-9a-f]{32}$/i.test(info["device-id"]) || info["metadata-from-firmware"] !== false ||
      DeviceCapabilities.APP_FOREGROUND !== "app_foreground") throw Error("device information");
  profile = {model:info["model-name"],manufacturer:info["brand-name"],
    resolution:[screen.width,screen.height],capabilities:context.getDeviceCapabilities()};
  app = event.data;
  initialDisplay = [context.getVisibilityState(), context.getStandbyState(), document.hidden];
  initialVolume = legacy.getSystemVolume().level;
  context.setApplicationState("Waiting for media");
});
player.setMessageInterceptor("LOAD", request => {
  if (request.media.contentId === "rejected") return reject(ErrorType.LOAD_FAILED);
  if (app?.id !== "CC1AD845" || !app.launchingSenderId ||
      !context.getSender(loadSender) || app.sessionId !== request.customData.session) throw Error();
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
  context.setApplicationState("Opening " + media.contentId);
  media.metadata.title = "Received " + media.contentId;
  request.resolved = true;
  return request;
});
player.setMediaPlaybackInfoHandler(async (request, config) => {
  if (!request.resolved || config.shakaConfig.fixture.used) return null;
  config.shakaConfig.fixture.used = true;
  // Supersede an in-flight request before acquiring the chosen range.
  const controller = new AbortController();
  const prior = fetch("/audio.wav", {signal:controller.signal});
  controller.abort();
  if (await prior.then(() => true, error => error.name !== "AbortError")) throw Error();
  // Read a RIFF header through each binary API before allowing the load.
  const range = await fetch("/audio.wav",{headers:{Range:"bytes=0-43"}});
  if (range.status !== 206 || !range.headers.get("content-range")?.startsWith("bytes 0-43/"))
    throw Error();
  const header = new DataView(await range.arrayBuffer());
  if (header.byteLength !== 44 || header.getUint32(0) !== 0x52494646) throw Error();
  await new Promise((resolve,reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open("GET","/audio.wav");
    xhr.responseType = "arraybuffer";
    xhr.setRequestHeader("Range","bytes=8-11");
    xhr.onload = () => {
      if (xhr.response.byteLength !== 4 || new DataView(xhr.response).getUint32(0) !== 0x57415645)
        reject(Error());
      else resolve();
    };
    xhr.onerror = reject;
    xhr.send();
  });
  if (request.customData.url.endsWith("/unresolved.mpd")) {
    config.segmentRequestHandler = async info => {
      if (!info.url.includes("/hook-")) throw Error();
      info.headers["X-Segment"] = "transform";
    };
    config.segmentHandler = async (data, response) => {
      if (!(data instanceof Uint8Array) || response.headers["x-encoded"] !== "1") throw Error();
      data[0] ^= 255;
      return data;
    };
    config.captionsRequestHandler = info => {
      info.headers["X-Caption"] = "fixture";
      info.url = info.url.replace("/pending.vtt", "/captions.vtt");
    };
    config.manifestRequestHandler = async info => {
      await Promise.resolve();
      info.url = info.url.replace("/unresolved.mpd", "/intercepted.mpd");
      info.headers["X-Playback"] = request.media.contentId;
      info.timeoutInterval = 5000;
    };
    config.manifestHandler = async (text, response) => {
      const prefix = response.headers["x-strip"];
      if (!prefix || !text.startsWith(prefix)) throw Error();
      return text.slice(prefix.length).replaceAll('initialization="', 'initialization="hook-')
        .replaceAll('media="', 'media="hook-');
    };
  }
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
  if (info.contentId !== "first") return;
  const mid = new cast.framework.messages.Break("mid", [], 10);
  const clip = new cast.framework.messages.BreakClip("promo");
  Object.assign(mid, {isEmbedded:true, expanded:true});
  clip.duration = 8;
  if (!breaks.addBreak(mid,[clip]) || breaks.addBreak(mid,[clip]) ||
      breaks.getBreakById("mid").duration !== 8 || breaks.removeBreakById("example")) throw Error();
});
context.start({maxInactivity:30, supportedCommands:Command.PAUSE, enforceSupportedCommands:true,
  playbackConfig:{shakaConfig:{fixture:{used:false}}}});

let seeks = 0;
player.setMessageInterceptor("PAUSE", request => {
  context.setApplicationState("");
  player.addSupportedMediaCommands(Command.SEEK);
  return request;
});
player.setMessageInterceptor("PLAY", request => {
  if (breaks.getBreakById("mid") && !breaks.removeBreakById("mid")) throw Error();
  cast.receiver.CastReceiverManager.getInstance().setApplicationState("Resumed");
  player.removeSupportedMediaCommands(Command.SEEK, false);
  return request;
});
player.setMessageInterceptor("SEEK", async request => {
  seeks++;
  if (request.currentTime === 44) return reject(ErrorType.INVALID_REQUEST);
  if (request.currentTime === 45) throw Error();
  if (request.currentTime === 40) return null;
  await new Promise(resolve => setTimeout(resolve, 10));
  return {...request, requestId:-1, currentTime:12};
});
player.addEventListener("REQUEST_GET_STATUS", ({requestData:r,senderId}) => {
  switch (r.customData?.delivery) {
    case "heartbeat":
      context.setInactivityTimeout(1);
      player.sendStatus(senderId,r.requestId,false,{delivery:"heartbeat"},true);
      break;
    case "target":
      // JSON escaping takes the status beyond the Cast frame budget.
      context.setApplicationState('"'.repeat(34000));
      player.sendStatus(senderId,r.requestId,false,{delivery:"target"},true);
      break;
    case "all":
      context.setApplicationState("Active");
      player.broadcastStatus(true,r.requestId,{delivery:"all"});
      break;
    case "error":
      player.sendError(senderId,r.requestId,ErrorType.INVALID_REQUEST,ErrorReason.APP_ERROR,{delivery:"error"});
      break;
  }
});
player.setMessageInterceptor("GET_STATUS", r => r.customData?.delivery ? null : r);
function statsSnapshot() {
  const snapshot = player.getStats();
  if (snapshot.switchHistory?.length) {
    snapshot.switchHistory[0].timestamp = -1;
    snapshot.switchHistory.length = 0;
  }
  return player.getStats();
}
player.setMessageInterceptor("MEDIA_STATUS", status => ({
  ...status, customData:{...status.customData,seeks,beforeStart, transitions,profile,stats:statsSnapshot(),
    senderCount:connected.size, disconnected, initialVolume, volumes, initialDisplay, displayEvents, visibility,
    clipTime:player.getBreakClipCurrentTimeSec(), clipDuration:player.getBreakClipDurationSec(),
    promo:!!breaks.getBreakClipById("promo"),
    configured:player.getSupportedMediaCommands(), current:player.getCurrentSupportedMediaCommands()},
}));
