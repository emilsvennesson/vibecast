const f = cast.framework, context = f.CastReceiverContext.getInstance();
const player = context.getPlayerManager();
let storing, resuming, resumed;
player.addEventListener(f.events.EventType.REQUEST_STORE_SESSION, event => {
  storing = event.requestData;
});
player.addEventListener(f.events.EventType.REQUEST_RESUME_SESSION, event => {
  resuming = event.requestData.requestId;
});
player.setMessageInterceptor("SESSION_STATE", async snapshot => {
  if (!storing || snapshot.loadRequestData.media.contentUrl) throw Error();
  snapshot.customData = {fixture: true};
  if (storing.customData?.large) snapshot.customData.padding = 'x'.repeat(70000);
  snapshot.loadRequestData.customData = {source: "snapshot"};
  return snapshot;
});
player.setMessageInterceptor("RESUME_SESSION", async request => {
  if (request.requestId !== resuming || !request.sessionState?.customData?.fixture)
    return new f.messages.ErrorData("INVALID_REQUEST");
  resumed = request.requestId;
  return request;
});
player.setMessageInterceptor("LOAD", request => {
  if (resumed && (request.requestId !== resumed || request.customData?.source !== "snapshot"))
    throw Error();
  request.media.contentUrl = location.origin + (resumed ? "/second.wav" : "/audio.wav");
  resumed = null;
  return request;
});
context.start({supportedCommands:f.messages.Command.ALL_BASIC_MEDIA |
  f.messages.Command.QUEUE_NEXT | f.messages.Command.STREAM_TRANSFER});
