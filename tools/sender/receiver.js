// Synthetic Viaplay-shaped receiver for deterministic protocol tests only.
import { lookup } from "./catalog.js";
const context = cast.framework.CastReceiverContext.getInstance();
const player = context.getPlayerManager();
const ns = "urn:x-cast:tv.viaplay.chromecast";
let ready = false;
context.addCustomMessageListener(ns, async ({senderId, data}) => {
  if (!context.getSender(senderId)) throw Error("missing sender");
  if (data.type === "SETUP_INFO") {
    const account = await lookup(data.contentRoot + "/chromecast-fixture");
    ready = account.user.userId === data.userId;
    context.sendCustomMessage(ns, senderId, {type: ready ? "SESSION_OK" : "ERROR"});
  }
  if (ready && data.type === "START") {
    setTimeout(async () => player.load({media: await lookup(data.url)}), 30);
  }
});
player.setMessageInterceptor("LOAD", async request => {
  if (!ready) throw Error("setup required");
  Object.assign(request.media, await lookup(request.customData.playUrl));
  return request;
});
player.addEventListener("TIME_UPDATE", () => {
  context.sendCustomMessage(ns, null, {type: "RECEIVER_STATE", state: player.getPlayerState()});
  context.sendCustomMessage(ns, null, {type: "POSDUR", position: player.getCurrentTimeSec()});
});
context.start();
