const context = cast.framework.CastReceiverContext.getInstance();
const namespace = "urn:x-cast:test.fragments";
const video = document.createElement("video");
const source = new MediaSource();
let reply;
context.addCustomMessageListener(namespace, async event => {
  reply = type => context.sendCustomMessage(namespace, event.senderId, {type});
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
  }
  source.endOfStream();
  video.play().catch(() => {});
});
context.start({playbackConfig:{
  licenseUrl:"https://license.invalid/reject",
  protectionSystem:cast.framework.ContentProtection.WIDEVINE,
  licenseRequestHandler(info) {
    if (info.url === "https://license.invalid/reject" && info.content instanceof Uint8Array &&
        info.content.length === 2 && info.content[0] === 0 && info.content[1] === 255) reply("challenge");
    // The receiver must reject this downgrade before making a request.
    info.url = "http://license.invalid/reject";
  },
}});
