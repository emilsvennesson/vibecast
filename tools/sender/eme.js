const context = cast.framework.CastReceiverContext.getInstance();
const namespace = "urn:x-cast:test.eme";
const video = document.createElement("video");
const type = 'video/mp4; codecs="avc1.4d401e"';
let access, keys;
async function rejects(promise,name) {
  try { await promise; } catch (e) { if (e.name === name) return; throw e; }
  throw Error("expected rejection");
}
(async () => {
  access = await navigator.requestMediaKeySystemAccess("example.fixture",[{
    initDataTypes:["cenc"],videoCapabilities:[{contentType:type,encryptionScheme:"cenc"}],
  }]);
  const copy = access.getConfiguration();
  copy.videoCapabilities.length = 0;
  keys = await access.createMediaKeys();
  if (!(keys instanceof MediaKeys)) throw Error("creation");
  context.start();
})();
context.addCustomMessageListener(namespace,async event=>{
  const reply = type => context.sendCustomMessage(namespace,event.senderId,{type});
  try {
    const cert = new Uint8Array([0,1,2,255,4]);
    const accepted = keys.setServerCertificate(cert.subarray(1,4));
    cert.fill(0);
    const policy = keys.getStatusForPolicy({minHdcpVersion:"2.2"});
    const result = await Promise.all([accepted,policy]);
    if (result[0] !== false || result[1] !== "output-restricted") throw Error("misrouted");
    await rejects(keys.setServerCertificate(new ArrayBuffer(0)),"TypeError");
    await exerciseSessions();
    await exercisePersistent();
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
  await rejects(session.update(Uint8Array.of(1)),"AbortError");
  if (await session.closed !== "hardware-context-reset") throw Error("reset");
}
