const context = cast.framework.CastReceiverContext.getInstance();
const player = context.getPlayerManager();
let url;
player.setMessageInterceptor("LOAD", async request => {
  if (!url) {
    const response = await fetch("/audio.wav");
    url = URL.createObjectURL(await response.blob());
    const partial = await fetch(url, {headers:{Range:"bytes=8-11"}});
    if (partial.status !== 206 || await partial.text() !== "WAVE") throw Error("bad range");
  }
  request.media.contentUrl = url;
  return request;
});
player.addEventListener("PLAYER_LOAD_COMPLETE", () => URL.revokeObjectURL(url));
context.start();
