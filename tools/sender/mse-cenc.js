const context = cast.framework.CastReceiverContext.getInstance();
const namespace = "urn:x-cast:test.fragments";
const video = document.createElement("video");
const source = new MediaSource();
let reply;
context.addCustomMessageListener(namespace, async event => {
  reply = type => context.sendCustomMessage(namespace, event.senderId, {type});
  if (event.data.clearKey) {
    await prepareClearKey();
  } else if (event.data.direct) {
    const late = event.data.late;
    if (late) delete playbackConfig.licenseUrl;
    let count = 0;
    video.onwaitingforkey = async event => {
      if (++count !== 1 || !event.isTrusted || event.target !== video || event.cancelable ||
          event.bubbles || video.readyState !== HTMLMediaElement.HAVE_METADATA)
        reply("invalidWait");
      else {
        if (late) {
          if (video.mediaKeys) return reply("invalidWait");
          await video.setMediaKeys(await access.createMediaKeys());
        }
        reply("waitingForKey");
      }
    };
    const access = await navigator.requestMediaKeySystemAccess("example.fixture",[{
      initDataTypes:["cenc"],videoCapabilities:[{contentType:'video/mp4; codecs="avc1.4d401e"',encryptionScheme:"cenc"}],
    }]);
    if (!late) await video.setMediaKeys(await access.createMediaKeys());
  }
  const headers = [];
  video.onencrypted = event => {
    if (event instanceof MediaEncryptedEvent && event.isTrusted && event.target === video &&
        !event.bubbles && !event.cancelable && event.initDataType === "cenc" &&
        event.initData instanceof ArrayBuffer) headers.push(new Uint8Array(event.initData));
  };
  const opened = new Promise(resolve => source.onsourceopen = resolve);
  video.src = URL.createObjectURL(source);
  await opened;
  for (const kind of ["video", "audio"]) {
    const buffer = source.addSourceBuffer(kind === "video"
      ? 'video/mp4; codecs="avc1.4d401e"' : 'audio/mp4; codecs="mp4a.40.2"');
    const bytes = await (await fetch("/" + kind)).arrayBuffer();
    await new Promise((resolve, reject) => {
      buffer.onupdateend = resolve;
      buffer.onerror = reject;
      buffer.appendBuffer(bytes);
    });
    // Each pinned movie has two adjacent PSSH boxes. Compare locally to
    // keep the initialization data out of Cast messages.
    const raw = new Uint8Array(bytes), view = new DataView(bytes);
    const pos = raw.findIndex((_,j) => j+4 <= raw.length && view.getUint32(j) === 0x70737368) - 4;
    const length = view.getUint32(pos) + view.getUint32(pos + view.getUint32(pos));
    const header = headers.shift();
    if (headers.length || header?.length !== length || !header.every((v,j) => v === raw[pos+j])) {
      reply("invalidEvents");
      return;
    }
  }
  reply("encrypted");
  source.endOfStream();
  video.play().catch(() => {});
});
const playbackConfig = {
  licenseUrl:"https://license.invalid/reject",
  protectionSystem:cast.framework.ContentProtection.WIDEVINE,
  licenseRequestHandler(info) {
    if (info.url === "https://license.invalid/reject" && info.content instanceof Uint8Array &&
        info.content.length === 2 && info.content[0] === 0 && info.content[1] === 255) reply("challenge");
    // The receiver must reject this downgrade before making a request.
    info.url = "http://license.invalid/reject";
  },
};
context.start({playbackConfig});

// The public WPT page supplies two test keys through its own message handler.
// Complete the session exchange before the player sees either media track.
async function prepareClearKey() {
  const item = content["mp4-av-multikey"];
  const system = "org.w3.clearkey";
  const handler = new MessageHandler(system,item);
  const access = await navigator.requestMediaKeySystemAccess(system,[{
    initDataTypes:["keyids"],
    videoCapabilities:[{contentType:item.video.type,encryptionScheme:"cenc"}],
    audioCapabilities:[{contentType:item.audio.type,encryptionScheme:"cenc"}],
  }]);
  const keys = await access.createMediaKeys();
  const session = keys.createSession();
  const message = new Promise(resolve => session.onmessage = resolve);
  await session.generateRequest("keyids",getInitData(item,"keyids"));
  const request = await message;
  const response = await handler.messagehandler(request.messageType,request.message);
  await session.update(response);
  if (session.keyStatuses.size !== 2 || [...session.keyStatuses.values()].some(s=>s !== "usable"))
    throw Error("missing fixture license");
  await video.setMediaKeys(keys);
  video.addEventListener("timeupdate",function progress() {
    if (video.currentTime < 4) return;
    video.removeEventListener("timeupdate",progress);
    reply("played");
  });
  video.onseeked = async () => {
    if (video.seeking || video.currentTime < 2 || video.currentTime >= 2.05 ||
        session.keyStatuses.size !== 2 || video.mediaKeys !== keys) return reply("invalidSeek");
    await session.close();
    if (await session.closed === "closed-by-application" && !session.keyStatuses.size) reply("closed");
  };
}
