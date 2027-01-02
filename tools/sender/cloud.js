// The sender knows only the collection ID. Each page has non-sequential IDs.
const f = cast.framework, context = f.CastReceiverContext.getInstance();
const player = context.getPlayerManager();
const manager = player.getQueueManager();
let current = 0, loads = 0, changes = [];
async function page(ids) {
  await new Promise(resolve => setTimeout(resolve, 20));
  return ids.map(id => {
    const item = new f.messages.QueueItem(id);
    item.media = new f.messages.MediaInformation();
    item.media.contentId = "episode-" + id;
    item.media.contentType = "audio/wav";
    item.media.metadata = {title:"Episode " + id};
    return item;
  });
}
class Collection extends f.QueueBase {
  async initialize(request) {
    if (request.media?.entity === "resolved-playlist")
      return new f.messages.QueueData("catalogue", "Catalogue", "", "REPEAT_OFF",
        await page([601,602,603]), 1, 5);
    if (request.media?.entity === "resolved-invalid")
      return new f.messages.QueueData("bad", "", "", "REPEAT_OFF", await page([604,604]), 0);
    if (request.queueData?.id === "preparation") {
      trace.length = 0;
      const items = await page([401,402]);
      items[1].preloadTime = 10;
      return new f.messages.QueueData("preparation", "Prepare", "", "REPEAT_OFF", items, 0, 55);
    }
    if (request.queueData?.id === "boundary") {
      const items = await page([501]);
      return new f.messages.QueueData("boundary", "Continue", "", "REPEAT_OFF", items, 0, 57);
    }
    if (request.queueData?.id === "long") {
      const items = await page(Array.from({length: 28}, (_, i) => 200 + i));
      for (const item of items) item.customData = {padding:"x".repeat(3000)};
      return new f.messages.QueueData("long", "Long", "", "REPEAT_OFF", items, 16);
    }
    if (request.queueData?.id !== "collection") return null;
    const queue = new f.messages.QueueData("collection", "Episodes", "Test",
      f.messages.RepeatMode.REPEAT_OFF, await page([30, 50]), 1, 0);
    queue.containerMetadata = {title:"Season"};
    return queue;
  }
  async nextItems(id) {
    if (id === 501) {
      const items = await page([502]);
      items[0].autoplay = false;
      return items;
    }
    if (id === 90) {
      const response = await fetch(location.origin + "/page");
      return page(await response.json());
    }
    return id === 50 ? page([70,90]) : null;
  }
  async fetchItems(id,next,prev) {
    if (id === 50 && next === 3 && prev === 3) return page([15,25,30,50,60,80,95]);
    if (id === 50 && next === 2 && !prev) return page([60,80]);
    if (id === 30 && prev === 1 && !next) return page([25]);
    return [];
  }
  async shuffle() { return manager.getItems().reverse(); }
  async unshuffle() { return manager.getItems().sort((a,b)=>a.itemId-b.itemId); }
  async prevItems(id) { return id === 30 ? page([10,20]) : null; }
  onCurrentItemIdChanged(id) { current = id; }
  onItemsInserted(items,before) { changes.push(["insert",items.map(i=>i.itemId),before]); }
  onItemsRemoved(ids) { changes.push(["remove",ids]); }
  onItemsReordered(items,before) { changes.push(["reorder",items.map(i=>i.itemId),before]); }
}
const trace = [];
for (const name of ["REQUEST_PRELOAD", "PLAYER_PRELOADING", "PLAYER_PRELOADING_CANCELLED"])
  player.addEventListener(name, event => {
    const media = event.requestData?.media ?? event.media;
    if (media?.contentId === "episode-402") trace.push(name);
  });
player.setMessageInterceptor("PRELOAD", async request => {
  if (request.media.contentId === "episode-402") trace.push(request.type);
  await new Promise(resolve => setTimeout(resolve, 20));
  if (request.customData?.rejectPreload) throw Error("preload failed");
  request.media.contentUrl = location.origin + "/audio.wav";
  if (request.media.contentId === "episode-402") request.media.metadata.title = "Prepared 402";
  return request;
});
let replayEvent, replayed = false;
player.addEventListener("REQUEST_PLAY_AGAIN", event => { replayEvent = event.requestData.requestId; });
player.setMessageInterceptor("PLAY_AGAIN", async request => {
  replayed = request.requestId === replayEvent;
  return request;
});
let entityRequest;
player.addEventListener("REQUEST_LOAD_BY_ENTITY", event => {
  entityRequest = event.requestData.entity;
});
player.setMessageInterceptor("SET_CREDENTIALS", async request => {
  if (request.credentials === "reject") return new f.messages.ErrorData("LOAD_FAILED");
  return request;
});
player.setMessageInterceptor("LOAD_BY_ENTITY", async request => {
  if (entityRequest !== request.entity) throw Error();
  if (request.entity === "blocked") {
    const error = new f.messages.ErrorData("LOAD_FAILED");
    error.reason = "NOT_AUTHORIZED";
    return error;
  }
  return {...request,entity:"resolved-" + request.entity};
});
player.setMessageInterceptor("LOAD", request => {
  if (request.media.entity) {
    const authenticated = request.media.entity === "resolved-member";
    if (authenticated) {
      if (request.credentials !== "fixture-only" || request.credentialsType !== "cloud" ||
          request.queueData?.repeatMode !== "REPEAT_ALL_AND_SHUFFLE" ||
          request.loadOptions?.contentFilteringMode !== f.messages.ContentFilteringMode.FILTER_EXPLICIT)
        throw Error();
    } else if (request.credentials || request.credentialsType) throw Error();
    request.media.metadata = {title:request.media.entity};
  }
  loads++;
  request.media.contentUrl = location.origin + "/audio.wav";
  return request;
});
player.setMessageInterceptor("GET_STATUS", async request => {
  switch (request.customData?.edit) {
    case "limit": manager.setQueueStatusLimit(true); break;
    case "insert":
      manager.setQueueStatusLimit(false);
      manager.insertItems(await page([40]),50);
      break;
    case "update":
      manager.updateItems([{itemId:40, autoplay:false}]);
      manager.setContainerMetadata({title:"Edited"});
      break;
    case "remove": manager.removeItems([40]); break;
  }
  return request;
});
player.setMessageInterceptor("MEDIA_STATUS", status => {
  status.customData = {current,loads,changes,index:manager.getCurrentItemIndex(),
    active:manager.getCurrentItem()?.itemId, title:manager.getContainerMetadata()?.title,
    order:manager.getItems().map(item=>item.itemId)};
  if (replayed) status.customData.replayed = true;
  if ([401,402].includes(status.currentItemId)) {
    status.customData.trace = trace;
    status.customData.visible = player.getMediaInformation()?.contentId;
  }
  return status;
});
let lastEvent, actions = 0;
for (const type of ["USER_ACTION","CUSTOM_COMMAND","DISPLAY_STATUS"])
  player.addEventListener("REQUEST_" + type, event => {
    lastEvent = [type,event.requestData.requestId];
  });
function checkEvent(request) {
  if (lastEvent?.[0] !== request.type || lastEvent[1] !== request.requestId) throw Error();
}
player.setMessageInterceptor("USER_ACTION", async request => {
  checkEvent(request);
  if (request.userAction !== f.messages.UserAction.LIKE ||
      request.userActionContext !== f.messages.UserActionContext.EPISODE) throw Error();
  await new Promise(resolve => setTimeout(resolve, 10));
  const info = player.getMediaInformation();
  const state = new f.messages.UserActionState(request.userAction);
  state.customData = {count:++actions};
  info.userActionStates = request.clear ? [] : [state];
  player.setMediaInformation(info, true);
});
player.setMessageInterceptor("CUSTOM_COMMAND", async request => {
  checkEvent(request);
  if (JSON.parse(request.data).count !== actions) throw Error();
});
player.setMessageInterceptor("DISPLAY_STATUS", request => {
  checkEvent(request);
  player.addSupportedMediaCommands(f.messages.Command.LIKE);
});
context.start({queue:new Collection()});
