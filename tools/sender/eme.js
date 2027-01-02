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
