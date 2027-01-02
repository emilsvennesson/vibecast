const context = cast.framework.CastReceiverContext.getInstance();
const namespace = "urn:x-cast:test.fragments";
const video = document.createElement("video");
const source = new MediaSource();
let reply, closeSessions;
context.addCustomMessageListener(namespace, async event => {
  reply = type => context.sendCustomMessage(namespace, event.senderId, {type});
  if (event.data.type === "close") return closeSessions();
  const chunks = event.data.chunks ? chunkFixture(event.data.rotation) : null;
  const surround = event.data.surroundCodec;
  const audioType = `audio/mp4; codecs="${surround || "mp4a.40.2"}"`;
  if (event.data.clearKey) {
    const item = chunks ?? {...content["mp4-av-multikey"],audio:{type:audioType}};
    if (event.data.sampleGroups) {
      // Keep the WPT audio key. Each generated video key has its own session.
      const [first,second] = await (await fetch("/test-keys")).json();
      item.keys = [first,item.keys[1],second];
      item.rotation = true;
    }
    if (event.data.cbcs) item.keys = await (await fetch("/test-keys")).json();
    await prepareClearKey(item,event.data.cbcs ? "cbcs" : "cenc",event.data.browser);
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
    if (chunks) {
      await appendChunks(kind,chunks);
      continue;
    }
    const buffer = source.addSourceBuffer(kind === "video"
      ? 'video/mp4; codecs="avc1.4d401e"' : audioType);
    const bytes = await (await fetch("/" + kind)).arrayBuffer();
    await new Promise((resolve, reject) => {
      buffer.onupdateend = resolve;
      buffer.onerror = reject;
      buffer.appendBuffer(bytes);
    });
    if (event.data.sampleGroups && kind === "video") {
      // GPAC emits no PSSH for this keyids-only track.
      if (headers.length) return reply("invalidEvents");
      continue;
    }
    // The pinned movies have two adjacent PSSH boxes, Shaka emits one.
    // Keep the initialization data out of Cast messages.
    const raw = new Uint8Array(bytes), view = new DataView(bytes);
    const pos = raw.findIndex((_,j) => j+4 <= raw.length && view.getUint32(j) === 0x70737368) - 4;
    let length = view.getUint32(pos);
    if (!event.data.cbcs && (!surround || kind === "video")) length += view.getUint32(pos + length);
    const header = headers.shift();
    if (headers.length || header?.length !== length || !header.every((v,j) => v === raw[pos+j])) {
      reply("invalidEvents");
      return;
    }
  }
  const flag = cast.framework.system.DeviceCapabilities.IS_CBCS_SUPPORTED;
  const cbcs = context.getDeviceCapabilities()[flag];
  context.sendCustomMessage(namespace, event.senderId, {type:"encrypted", cbcs});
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

// The synthetic fixture owns its keys. Use fresh counters for every sample.
function chunkFixture(rotation) {
  const random = () => crypto.getRandomValues(new Uint8Array(16));
  return {
    rotation,
    keys: Array.from({length:rotation ? 3 : 2},()=>({kid:random(),key:random()})),
    video:{type:"video/mp4;codecs=vp09.00.20.08"},
    audio:{type:"audio/mp4;codecs=opus"},
  };
}

async function appendChunks(kind,item) {
  const video = kind === "video";
  const slots = video && item.rotation ? [0,2] : [video ? 0 : 1];
  const encoders = await Promise.all(slots.map(async index=>{
    const {kid,key} = item.keys[index];
    return {kid,encoder:await crypto.subtle.importKey("raw",key,"AES-CTR",false,["encrypt"])};
  }));
  const config = video
    ? {videoConfig:{codec:"vp09.00.20.08",codedWidth:160,codedHeight:90,encryptionScheme:"cenc"}}
    : {audioConfig:{codec:"opus",numberOfChannels:2,sampleRate:48000,encryptionScheme:"cenc"}};
  const buffer = source.addSourceBuffer(config);
  const frames = await (await fetch("/"+kind)).json();
  const duration = video ? 100000 : 20000;
  const Chunk = video ? EncodedVideoChunk : EncodedAudioChunk;
  let batch = [];
  for (const [i,[type,encoded]] of frames.entries()) {
    // Rotate at the two- and four-second keyframes, across append batches.
    const {kid,encoder} = encoders[Math.floor(i/20) % encoders.length];
    const data = Uint8Array.fromBase64(encoded);
    const counter = new Uint8Array(16);
    new DataView(counter.buffer).setUint32(0,i);
    const clearBytes = video && i%2 ? 1 : 0;
    const cipher = await crypto.subtle.encrypt({name:"AES-CTR",counter,length:128},
      encoder,data.subarray(clearBytes));
    data.set(new Uint8Array(cipher),clearBytes);
    batch.push(new Chunk({type,data,timestamp:i*duration,duration,decryptConfig:{
      encryptionScheme:"cenc",keyId:kid,initializationVector:counter,
      subsampleLayout:clearBytes ? [{clearBytes,cypherBytes:cipher.byteLength}] : [],
    }}));
    if (batch.length === 13 || i+1 === frames.length) {
      await buffer.appendEncodedChunks(batch);
      batch = [];
    }
  }
}

// Complete the session exchange before the player sees either media track.
async function prepareClearKey(item,encryptionScheme,browser) {
  const system = "org.w3.clearkey";
  const handler = new MessageHandler(system,item);
  const access = await navigator.requestMediaKeySystemAccess(system,[{
    initDataTypes:["keyids"],
    videoCapabilities:[{contentType:item.video.type,encryptionScheme}],
    audioCapabilities:[{contentType:item.audio.type,encryptionScheme}],
  }]);
  const keys = await access.createMediaKeys();
  const groups = item.rotation ? [item.keys.slice(0,2),item.keys.slice(2)] : [item.keys];
  const usable = (session,group) => session.keyStatuses.size === group.length &&
    group.every(({kid})=>session.keyStatuses.get(new Uint8Array(kid)) === "usable");
  const sessions = await Promise.all(groups.map(async (group,index)=>{
    const session = keys.createSession();
    const message = new Promise(resolve => session.onmessage = resolve);
    await session.generateRequest("keyids",getInitData({keys:group},"keyids"));
    const request = await message;
    const response = await handler.messagehandler(request.messageType,request.message);
    if (browser && index === 0) {
      // The native CDM must reject malformed input on this session only.
      let rejected = false;
      try { await session.update(Uint8Array.of(0xff)); }
      catch (error) { rejected = error instanceof TypeError; }
      if (!rejected || usable(session,group)) throw Error("invalid license result");
    }
    const changed = new Promise(resolve => {
      session.onkeystatuseschange = () => { if (usable(session,group)) resolve(); };
    });
    await session.update(response);
    if (browser) await changed;
    if (!usable(session,group)) throw Error("missing fixture license");
    return session;
  }));
  await video.setMediaKeys(keys);
  closeSessions = async () => {
    if (video.mediaKeys !== keys) return reply("invalidSeek");
    for (const [i,session] of sessions.entries()) {
      if (!usable(session,groups[i])) return reply("invalidSeek");
      await session.close();
      if (await session.closed !== "closed-by-application" || session.keyStatuses.size)
        return reply("invalidSeek");
    }
    reply("closed");
  };
  if (browser) return;
  video.addEventListener("timeupdate",function progress() {
    if (video.currentTime < 4) return;
    video.removeEventListener("timeupdate",progress);
    reply("played");
  });
  video.onseeked = async () => {
    if (video.seeking || video.currentTime < 2 || video.currentTime >= 2.05)
      return reply("invalidSeek");
    await closeSessions();
  };
}
