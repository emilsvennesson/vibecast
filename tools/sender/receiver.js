// Synthetic Viaplay-shaped receiver for deterministic protocol tests only.
import { lookup } from "./catalog.js";
const context = cast.framework.CastReceiverContext.getInstance();
const player = context.getPlayerManager();
const ns = "urn:x-cast:tv.viaplay.chromecast";
let ready = false;
context.addCustomMessageListener(ns, async ({senderId, data}) => {
  if (!context.getSender(senderId)) throw Error("missing sender");
  if (data.type === "EXIT") {
    context.stop(cast.framework.common.CloseReason.APP_CUSTOM_STOP);
    context.stop();
    context.setApplicationState("late status");
    return;
  }
  if (data.type === "LEGACY_EXIT") {
    // A slow shutdown callback must not hold the receiver indefinitely.
    context.addEventListener("SHUTDOWN", () => new Promise(resolve => setTimeout(resolve,15000)));
    cast.receiver.CastReceiverManager.getInstance().stop();
    return;
  }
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
const system = cast.framework.system;
let legacyShutdown = false;
cast.receiver.CastReceiverManager.getInstance().onShutdown = () => { legacyShutdown = true; };
context.addEventListener(system.EventType.SHUTDOWN, async event => {
  if (legacyShutdown && event instanceof system.ShutdownEvent &&
      !context.isSystemReady() && context.getSystemState() === system.SystemState.STOPPING) {
    await fetch("/track/shutdown");
  }
});
const text = "urn:x-cast:test.text";
context.addCustomMessageListener(text, ({senderId, data}) => {
  context.sendCustomMessage(text, senderId, "raw|" + data);
  context.sendCustomMessage(text, null, "all|" + data);
});
context.start({customNamespaces:{[text]:system.MessageType.STRING}});
