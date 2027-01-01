// The native media session owns item selection, sequence numbers and edits.
globalThis.__queue = (() => {
  class QueueData {
    constructor(id, name, description, repeatMode, items, startIndex, startTime) {
      Object.assign(this,{id,name,description,repeatMode,items,startIndex,startTime});
    }
  }
  class QueueItem {
    constructor(itemId) { this.itemId = itemId; }
  }
  class QueueBase {
    initialize() { return null; }
    nextItems() { return null; }
    prevItems() { return null; }
    fetchItems() { return []; }
    shuffle() { return null; }
    unshuffle() { return null; }
    onCurrentItemIdChanged() {}
    onItemsInserted() {}
    onItemsRemoved() {}
    onItemsReordered() {}
  }
  let provider, sessionId, current, container, pending, sequence;
  let items = [], enqueue, limit = true;
  function edit(type, fields) {
    if (sessionId != null) enqueue({type:"queue", sessionId, data:{type,...fields}});
  }
  class QueueManager {
    constructor() { throw TypeError("use getQueueManager()"); }
    getItems() { return items.slice(); }
    getCurrentItemIndex() { return items.findIndex(item => item.itemId === current); }
    getCurrentItem() { return items[this.getCurrentItemIndex()] ?? null; }
    getContainerMetadata() { return container ?? null; }
    insertItems(items,insertBefore) { edit("INSERT",{items,insertBefore}); }
    removeItems(itemIds) { edit("REMOVE",{itemIds}); }
    updateItems(items) { edit("UPDATE",{items}); }
    setContainerMetadata(containerMetadata) { edit("METADATA",{containerMetadata}); }
    setQueueStatusLimit(enabled) {
      limit = !!enabled;
      edit("LIMIT",{enabled:limit});
    }
  }
  const manager = Object.create(QueueManager.prototype);
  async function initialize(request) {
    const data = await provider?.initialize?.(request);
    if (!data) return request;
    if (!data.items?.length) data.items = await provider.nextItems?.();
    if (!Array.isArray(data.items) || !data.items.length) throw Error("empty receiver queue");
    return {...request, queueData:data};
  }
  async function status(entry) {
    const changed = entry.mediaSessionId !== sessionId;
    if (changed || (entry.playerState === "IDLE" && !entry.extendedStatus)) {
      items = [];
      current = container = sequence = undefined;
      sessionId = entry.mediaSessionId;
      if (changed && !limit) edit("LIMIT",{enabled:false});
    }
    const data = entry.queueData;
    if (data) {
      sequence = data.sequenceNumber;
      container = data.containerMetadata;
    }
    if (entry.items?.every(item => item.media)) {
      items = entry.items.map(item => Object.assign(new QueueItem(),item));
    }
    if (pending && pending.mediaSessionId === sessionId && pending.sequenceNumber === sequence) {
      const {changeType,itemIds,insertBefore,reorderItemIds} = pending;
      pending = undefined;
      const selected = ids => ids.map(id=>items.find(item=>item.itemId===id)).filter(Boolean);
      if (changeType === "INSERT") await provider?.onItemsInserted?.(selected(itemIds), insertBefore);
      if (changeType === "REMOVE") await provider?.onItemsRemoved?.(itemIds);
      if (reorderItemIds) await provider?.onItemsReordered?.(selected(reorderItemIds), insertBefore);
    }
    if (entry.currentItemId != null && current !== entry.currentItemId) {
      current = entry.currentItemId;
      await provider?.onCurrentItemIdChanged?.(current);
    }
  }
  async function request(message) {
    if (!provider || message.type !== "QUEUE_UPDATE" || !message.jump ||
        message.mediaSessionId !== sessionId || !items.length ||
        (message.sequenceNumber && message.sequenceNumber !== sequence)) return message;
    const target = manager.getCurrentItemIndex() + message.jump;
    const previous = target < 0;
    if (!previous && target < items.length) return message;
    const first = items[0].itemId;
    const page = previous ? await provider.prevItems?.(first)
      : await provider.nextItems?.(items.at(-1).itemId);
    if (!page?.length) return message;
    const index = previous ? page.length + target : target - items.length;
    return {type:"QUEUE_INSERT", mediaSessionId:sessionId, requestId:message.requestId,
      sequenceNumber:sequence, items:page, currentItemIndex:index,
      insertBefore:previous ? first : undefined};
  }
  return {QueueBase, QueueData, QueueItem, QueueManager, manager, initialize, status, request,
    bind(send) { enqueue = send; },
    change(event) { pending = event; },
    enabled: () => !!provider, start(value) { provider = value; }};
})();
