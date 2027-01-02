const context = cast.framework.CastReceiverContext.getInstance();
const namespace = "urn:x-cast:test.eme";
const video = document.createElement("video");
const type = 'video/mp4; codecs="avc1.4D401E"';
let access, keys;
async function rejects(promise,name) {
  try { await promise; } catch (e) { if (e.name === name) return; throw e; }
  throw Error("expected rejection");
}
(async () => {
  const candidate = {
    initDataTypes:["cenc"],
    videoCapabilities:[{contentType:type,encryptionScheme:"cenc",robustness:"HW_SECURE_DECODE"}],
    audioCapabilities:[{contentType:'audio/mp4; codecs="mp4a.40.2"',robustness:"SW_SECURE_CRYPTO"}],
  };
  // The player registered its default profile first. Prefer the receiver's
  // earlier joint choice even when both tracks have supported fallbacks.
  const request = navigator.requestMediaKeySystemAccess("example.fixture",[{
    ...candidate,
    videoCapabilities:[...candidate.videoCapabilities,{contentType:type}],
    audioCapabilities:[...candidate.audioCapabilities,{contentType:candidate.audioCapabilities[0].contentType}],
  }]);
  const query = {
    type:"media-source",
    video:{contentType:type,width:640,height:360,framerate:30,bitrate:500000},
    audio:{contentType:candidate.audioCapabilities[0].contentType},
    keySystemConfiguration:{keySystem:"example.fixture",initDataType:"cenc",
      video:{robustness:"HW_SECURE_DECODE",encryptionScheme:"cenc"},
      audio:{robustness:"SW_SECURE_CRYPTO"}},
  };
  if (!location.search) {
    await rejects(request,"SecurityError");
    await rejects(navigator.mediaCapabilities.decodingInfo(query),"SecurityError");
    if (document.permissionsPolicy.allowsFeature("encrypted-media")) throw Error("policy");
    location.href = "/eme?enabled";
    return;
  }
  if (!document.permissionsPolicy.allowsFeature("encrypted-media")) throw Error("policy");
  access = await request;
  const copy = access.getConfiguration();
  if (copy.videoCapabilities[0].contentType !== type ||
      copy.videoCapabilities[0].robustness !== "HW_SECURE_DECODE" ||
      copy.audioCapabilities[0].robustness !== "SW_SECURE_CRYPTO") throw Error("profile");
  // Default video and secure audio were offered separately.
  await rejects(navigator.requestMediaKeySystemAccess("example.fixture",[
    {...candidate,videoCapabilities:[{contentType:type}]},
  ]),"NotSupportedError");
  const info = await navigator.mediaCapabilities.decodingInfo(query);
  if (!info.supported || !(info.keySystemAccess instanceof MediaKeySystemAccess) ||
      JSON.stringify(info.keySystemAccess.getConfiguration()) !== JSON.stringify(access.getConfiguration()))
    throw Error("decoding profile");
  // Both ten-bit codecs can play clear media. Only VP9 has a joint CDM profile.
  for (const [codec,encrypted] of [["av01.0.08M.10",false],["vp09.02.40.10",true]]) {
    const video = {...query.video,contentType:`video/mp4; codecs="${codec}"`,transferFunction:"pq"};
    const clear = await navigator.mediaCapabilities.decodingInfo({type:query.type,video});
    const protectedInfo = await navigator.mediaCapabilities.decodingInfo({...query,video});
    if (!clear.supported || protectedInfo.supported !== encrypted ||
        !!protectedInfo.keySystemAccess !== encrypted) throw Error("encrypted HDR");
  }
  query.keySystemConfiguration.video = {};
  const fallback = await navigator.mediaCapabilities.decodingInfo(query);
  if (fallback.supported || fallback.keySystemAccess !== null) throw Error("mixed profile");
  access = info.keySystemAccess;
  copy.videoCapabilities.length = 0;
  keys = await access.createMediaKeys();
  if (!(keys instanceof MediaKeys)) throw Error("creation");
  context.start();
})();
async function exerciseFrames() {
  const frame = document.createElement("iframe");
  document.body.append(frame);
  const proxy = frame.contentWindow;
  const remote = location.origin.replace("127.0.0.1","localhost");
  frame.allow = "encrypted-media *";
  for (const [origin,expected] of [[location.origin,"child1"],[remote,"SecurityError"],[location.origin,"child2"]]) {
    const message = new Promise(resolve=>addEventListener("message",resolve,{once:true}));
    frame.src = origin + "/eme-frame";
    const e = await message;
    if (e.origin !== origin || e.source !== proxy ||
        e.data !== expected)
      throw Error("frame policy");
  }
  frame.remove();
}
context.addCustomMessageListener(namespace,async event=>{
  const reply = type => context.sendCustomMessage(namespace,event.senderId,{type});
  try {
    await exerciseFrames();
    const cert = new Uint8Array([0,1,2,255,4]);
    const accepted = keys.setServerCertificate(cert.subarray(1,4));
    cert.fill(0);
    const policy = keys.getStatusForPolicy({minHdcpVersion:"2.2"});
    const result = await Promise.all([accepted,policy]);
    if (result[0] !== false || result[1] !== "output-restricted") throw Error("misrouted");
    await rejects(keys.setServerCertificate(new ArrayBuffer(0)),"TypeError");
    await exerciseSessions();
    const attach = video.setMediaKeys(keys);
    if (video.mediaKeys !== null) throw Error("early attachment");
    await rejects(video.setMediaKeys(null),"InvalidStateError");
    await attach;
    if (video.mediaKeys !== keys) throw Error("missing attachment");
    await rejects(document.createElement("audio").setMediaKeys(keys),"QuotaExceededError");
    const other = await access.createMediaKeys();
    await rejects(video.setMediaKeys(other),"NotSupportedError");
    if (video.mediaKeys !== keys) throw Error("lost previous keys");
    await video.setMediaKeys(null);
    if (video.mediaKeys !== null) throw Error("detach");
    reply("verified");
  } catch { reply("failed"); }
});

function once(session,type) {
  return new Promise(resolve=>session.addEventListener(type,resolve,{once:true}));
}

async function exchange(event,kind) {
  if (!(event instanceof MediaKeyMessageEvent) || !event.isTrusted || event.messageType !== kind)
    throw Error("message");
  const response = await fetch("/eme-license",{method:"POST",body:event.message});
  if (!response.ok) throw Error("license");
  return response.arrayBuffer();
}

async function exerciseSessions() {
  const invalid = keys.createSession();
  await rejects(invalid.close(),"InvalidStateError");
  await rejects(invalid.load("saved"),"TypeError");
  await rejects(invalid.generateRequest("cenc",Uint8Array.of(1)),"InvalidStateError");
  await rejects(keys.createSession().generateRequest("cenc",new Uint8Array()),"TypeError");
  const a = keys.createSession(), b = keys.createSession();
  const map = a.keyStatuses;
  if (a.sessionId || !Number.isNaN(a.expiration) || map.size) throw Error("initial");
  // Conversion errors must leave the session available for the valid request below.
  for (const backing of [new SharedArrayBuffer(4),new ArrayBuffer(4,{maxByteLength:8})]) {
    Object.defineProperty(backing,"resizable",{value:false});
    let rejected = false;
    try { new MediaKeyMessageEvent("message",{messageType:"license-request",message:backing}); }
    catch (e) { rejected = e instanceof TypeError; }
    if (!rejected) throw Error("invalid message accepted");
    for (const data of [backing,new Uint8Array(backing),new DataView(backing)]) {
      if (ArrayBuffer.isView(data)) Object.defineProperty(data,"buffer",{value:new ArrayBuffer(4)});
      await rejects(a.generateRequest("cenc",data),"TypeError");
      await rejects(a.update(data),"TypeError");
      await rejects(keys.setServerCertificate(data),"TypeError");
      for (const method of ["has","get"]) {
        try { map[method](data); } catch (e) { if (e instanceof TypeError) continue; throw e; }
        throw Error("invalid key ID accepted");
      }
    }
  }
  const first = once(a,"message"), second = once(b,"message");
  const init = Uint8Array.of(0,1,0);
  const started = a.generateRequest("cenc",init.subarray(1,2));
  init.fill(0);
  await Promise.all([started,b.generateRequest("cenc",Uint8Array.of(2))]);
  if (a.sessionId !== "first" || b.sessionId !== "second") throw Error("session");
  const denied = await exchange(await second,"license-request");
  await rejects(b.update(denied),"TypeError");
  if (b.keyStatuses.size) throw Error("denied");
  const response = await exchange(await first,"license-request");
  const changed = once(a,"keystatuseschange"), renewal = once(a,"message");
  await a.update(response);
  await changed;
  if (map !== a.keyStatuses || map.size !== 1 || map.get(Uint8Array.of(1)) !== "usable" ||
      a.expiration !== 1234567890000) throw Error("status");
  const rotated = once(a,"keystatuseschange");
  await a.update(await exchange(await renewal,"license-renewal"));
  await rotated;
  if (map.has(Uint8Array.of(1)) || map.get(Uint8Array.of(2)) !== "usable" ||
      [...map].length !== 1 || !Number.isNaN(a.expiration)) throw Error("rotation");
  await b.remove();
  if (await b.closed !== "resource-evicted") throw Error("eviction");
  await exercisePersistent();
  if (map.get(Uint8Array.of(2)) !== "usable") throw Error("unrelated reset");
  await a.close();
  if (await a.closed !== "closed-by-application" || map.size) throw Error("close");
  await a.close();
  await rejects(a.update(Uint8Array.of(1)),"InvalidStateError");
}

async function exercisePersistent() {
  let denied = false;
  try { keys.createSession("persistent-license"); } catch (e) { denied = e.name === "NotSupportedError"; }
  if (!denied) throw Error("unnegotiated storage");
  const access = await navigator.requestMediaKeySystemAccess("example.fixture",[{
    videoCapabilities:[{contentType:type,encryptionScheme:"cenc"}],
    sessionTypes:["persistent-license"],persistentState:"required",
  }]);
  const persistent = await access.createMediaKeys();
  const missing = persistent.createSession("persistent-license");
  if (await missing.load("missing") || missing.sessionId) throw Error("missing");
  await rejects(missing.load("saved"),"InvalidStateError");
  const session = persistent.createSession("persistent-license");
  if (!await session.load("saved") || session.sessionId !== "saved") throw Error("load");
  const sibling = persistent.createSession("persistent-license");
  if (!await sibling.load("sibling")) throw Error("sibling");
  const idle = persistent.createSession("persistent-license");
  const observed = persistent.createSession("persistent-license").closed;
  const pending = persistent.createSession("persistent-license");
  const loading = rejects(pending.load("pending"),"AbortError");
  await rejects(session.update(Uint8Array.of(1)),"AbortError");
  await loading;
  for (const affected of [session,sibling,idle,pending,missing]) {
    if (await affected.closed !== "hardware-context-reset" || affected.keyStatuses.size)
      throw Error("incomplete reset");
  }
  if (await observed !== "hardware-context-reset") throw Error("unsettled closure");
  await rejects(idle.load("saved"),"InvalidStateError");
  if (pending.sessionId) throw Error("late activation");

  // A stale event from before the reset cannot retire a replacement session.
  const recovered = persistent.createSession("persistent-license");
  if (!await recovered.load("recovered")) throw Error("recovery");
  await rejects(recovered.update(Uint8Array.of(2)),"AbortError");
  if (await recovered.closed !== "internal-error") throw Error("fatal closure");
  try { persistent.createSession("persistent-license"); throw Error("fatal reuse"); }
  catch (error) { if (error.name !== "InvalidStateError") throw error; }
  keys.createSession(); // A different MediaKeys instance remains usable.
}
