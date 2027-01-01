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
  let provider, sessionId, current, container, sequence;
  const pending = [];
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
  // Commit a complete playlist atomically. Sender summaries can omit all items
  // or include just the current item, even when the queue has many more.
  let incoming = [], snapshotId;
  function snapshot({id,start,last,items:page}) {
    if (!start) incoming = [];
    if (start !== incoming.length) throw Error("incomplete queue snapshot");
    incoming.push(...page.map(item => Object.assign(new QueueItem(),item)));
    if (last) {
      items = incoming;
      incoming = [];
      snapshotId = id;
    }
  }
  async function status(entry) {
    const changed = entry.mediaSessionId !== sessionId;
    if (changed || (entry.playerState === "IDLE" && !entry.extendedStatus)) {
      if (!changed || snapshotId !== entry.mediaSessionId) {
        items = [];
        snapshotId = undefined;
      }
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
      if (snapshotId !== sessionId || entry.items.length === items.length) {
        items = entry.items.map(item => Object.assign(new QueueItem(),item));
      } else {
        for (const item of entry.items) {
          const index = items.findIndex(old => old.itemId === item.itemId);
          if (index >= 0) items[index] = Object.assign(new QueueItem(),item);
        }
      }
    }
    while (pending.length && (pending[0].mediaSessionId !== sessionId ||
           pending[0].sequenceNumber <= sequence || entry.playerState === "IDLE")) {
      const event = pending.shift();
      if (event.mediaSessionId !== sessionId) continue;
      const {changeType,itemIds,insertBefore,reorderItemIds} = event;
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
    if (!provider) return message;
    // The host accepts page contents and shuffle order only from the queue provider.
    if (message.type === "QUEUE_GET_ITEM_RANGE") delete message.items;
    const shuffle = message.type === "QUEUE_SHUFFLE" ? message.shuffle ?? true
      : message.type === "QUEUE_UPDATE" ? message.shuffle : undefined;
    if (shuffle != null) delete message.itemIds;
    if (message.mediaSessionId !== sessionId || !items.length ||
        (message.sequenceNumber && message.sequenceNumber !== sequence)) return message;
    if (message.type === "QUEUE_GET_ITEM_RANGE") {
      const index = items.findIndex(item => item.itemId === message.itemId);
      const next = message.nextCount ?? 0, prev = message.prevCount ?? 0;
      if (index < 0 || !Number.isSafeInteger(next) || !Number.isSafeInteger(prev) ||
          next < 0 || prev < 0 || next + prev > 1000) return message;
      if (index + next >= items.length || index < prev) {
        const page = await provider.fetchItems?.(message.itemId,next,prev);
        if (page?.length) {
          const known = new Set(items.map(item => item.itemId));
          message.items = page.filter(item => !known.has(item.itemId) ||
            (prev && next && item.itemId === message.itemId));
          message.sequenceNumber = sequence;
        }
      }
      return message;
    }
    if (shuffle != null) {
      const order = shuffle ? await provider.shuffle?.() : await provider.unshuffle?.();
      if (order != null) {
        if (order.length !== items.length) throw Error("invalid receiver order");
        message.itemIds = order.map(item => item.itemId);
        message.sequenceNumber = sequence;
      }
    }
    if (message.type !== "QUEUE_UPDATE" || !message.jump) return message;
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
  return {QueueBase, QueueData, QueueItem, QueueManager, manager, initialize, snapshot, status, request,
    nextItems: id => provider?.nextItems?.(id),
    bind(send) { enqueue = send; },
    change(event) { if (provider) pending.push(event); },
    enabled: () => !!provider, start(value) { provider = value; }};
})();
