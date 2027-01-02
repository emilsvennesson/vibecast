// The player owns the CDM. Handles are document-local and never reused,
// even when load() reopens the same persistent session ID.
(({internal,request,fail,bytes,encode,cancel,fire}) => {
  const sessions = new Map(), states = new WeakMap(), maps = new WeakMap();
  // Only active sessions need a strong reference for player events.
  // A CDM reset also settles closed on idle sessions and pending loads.
  const created = new Map(), observed = new WeakMap();
  const abandoned = new FinalizationRegistry(handle=>created.delete(handle));
  const unavailable = new Set();
  let next = 1;
  class MediaKeyStatusMap {
    constructor(token = null) {
      if (token !== internal) throw TypeError("Illegal constructor");
      maps.set(this,new Map());
    }
    get [Symbol.toStringTag]() { return "MediaKeyStatusMap"; }
    get size() { return maps.get(this).size; }
    has(key) { return maps.get(this).has(bytes(key).toBase64()); }
    get(key) { return maps.get(this).get(bytes(key).toBase64()); }
    *entries() {
      for (const [id,status] of maps.get(this)) yield [Uint8Array.fromBase64(id).buffer,status];
    }
    *keys() { for (const [id] of this) yield id; }
    values() { return maps.get(this).values(); }
    forEach(callback,thisArg = undefined) {
      if (typeof callback !== "function") throw TypeError("Expected a function");
      for (const [id,status] of this) callback.call(thisArg,status,id,this);
    }
  }
  Object.defineProperty(MediaKeyStatusMap.prototype,Symbol.iterator,{value:MediaKeyStatusMap.prototype.entries,writable:true,configurable:true});
  class MediaKeyMessageEvent extends Event {
    #message;
    #messageType;
    get message() { return this.#message; }
    get messageType() { return this.#messageType; }
    constructor(type,init) {
      const message = bytes.fixed(init?.message), messageType = init.messageType;
      if (!["license-request","license-renewal","license-release","individualization-request"].includes(messageType))
        throw TypeError("Invalid CDM message");
      super(type,init);
      this.#message = message;
      this.#messageType = messageType;
    }
    get [Symbol.toStringTag]() { return "MediaKeyMessageEvent"; }
  }
  function begin(session) {
    const state = states.get(session);
    if (state.phase !== "new") throw fail("InvalidStateError");
    state.phase = "initializing";
    return state;
  }
  function activate(session,state,id) {
    if (state.phase === "closed") throw fail("AbortError");
    if (!id) throw fail("OperationError");
    state.id = id;
    state.phase = "active";
    sessions.set(state.handle,session);
  }
  function active(session) {
    const state = states.get(session);
    if (state.phase !== "active") throw fail("InvalidStateError");
    return state;
  }
  function statuses(session,entries) {
    const target = states.get(session).statuses;
    const map = maps.get(target);
    const updated = new Map(entries.map(([id,status])=>[Uint8Array.fromBase64(id).toBase64(),status]));
    if (updated.size === map.size && [...updated].every(([id,status])=>map.get(id) === status)) return;
    maps.set(target,updated);
    setTimeout(()=>fire(session,new Event("keystatuseschange")),0);
  }
  function close(session,reason) {
    const state = states.get(session);
    if (state.phase === "closed") return;
    sessions.delete(state.handle);
    abandoned.unregister(created.get(state.handle));
    created.delete(state.handle);
    observed.delete(state.closed);
    state.phase = "closed";
    if (reason === "internal-error") unavailable.add(state.keysId);
    cancel(state.handle,reason);
    state.expiration = NaN;
    statuses(session,[]);
    state.resolve(reason);
  }
  function reset(reason,keysId) {
    for (const ref of created.values()) {
      const session = ref.deref();
      if (session && (keysId === undefined || states.get(session).keysId === keysId))
        close(session,reason);
    }
  }
  class MediaKeySession extends EventTarget {
    constructor(token = null,keysId,sessionType) {
      super();
      if (token !== internal) throw TypeError("Illegal constructor");
      const state = {keysId,sessionType,handle:next++,phase:"new",id:"",expiration:NaN,
        statuses:new MediaKeyStatusMap(internal)};
      state.closed = new Promise(resolve=>state.resolve=resolve);
      states.set(this,state);
      const ref = new WeakRef(this);
      created.set(state.handle,ref);
      abandoned.register(this,state.handle,ref);
    }
    get [Symbol.toStringTag]() { return "MediaKeySession"; }
    get sessionId() { return states.get(this).id; }
    get keyStatuses() { return states.get(this).statuses; }
    get expiration() { return states.get(this).expiration; }
    get closed() {
      const state = states.get(this);
      if (!state) return Promise.reject(TypeError("Invalid MediaKeySession receiver"));
      // A caller can retain just the promise while waiting for a reset.
      if (state.phase !== "closed") observed.set(state.closed,this);
      return state.closed;
    }
    async generateRequest(initDataType,initData) {
      if (arguments.length < 2) throw TypeError("Expected initialization data");
      const type = String(initDataType);
      const data = bytes(initData);
      const state = begin(this);
      if (!type) throw TypeError("Expected initialization data type");
      const {handle,keysId,sessionType} = state;
      const id = await request({name:"generateRequest",handle,keysId,sessionType,
        initDataType:type,initData:encode(data)},"session");
      activate(this,state,id);
    }
    async load(sessionId) {
      if (!arguments.length) throw TypeError("Expected session ID");
      const id = String(sessionId);
      const state = begin(this);
      if (!id || state.sessionType === "temporary") throw TypeError("Expected persistent session");
      const loaded = await request({name:"load",keysId:state.keysId,handle:state.handle,sessionId:id},"loaded");
      if (loaded) activate(this,state,id);
      return loaded;
    }
    async update(response) {
      const data = bytes(response);
      await request({name:"update",handle:active(this).handle,response:encode(data)});
    }
    async remove() {
      await request({name:"remove",handle:active(this).handle});
    }
    async close() {
      const state = states.get(this);
      if (state.phase === "closing" || state.phase === "closed") return;
      const {handle} = active(this);
      state.phase = "closing";
      try {
        await request({name:"close",handle});
      } catch (error) {
        if (state.phase === "closing") state.phase = "active";
        throw error;
      }
    }
  }
  function event(data) {
    const session = sessions.get(data.handle);
    if (!session) return;
    switch (data.name) {
      case "closed":
        if (data.reason === "hardware-context-reset" || data.reason === "internal-error")
          reset(data.reason,states.get(session).keysId);
        else close(session,data.reason);
        break;
      case "expiration": states.get(session).expiration = data.expiration ?? NaN; break;
      case "statuses": statuses(session,data.entries); break;
      case "message": {
        const message = Uint8Array.fromBase64(data.message).buffer;
        const event = new MediaKeyMessageEvent("message",{message,messageType:data.messageType});
        setTimeout(()=>{ if (sessions.has(data.handle)) fire(session,event); },0);
        break;
      }
    }
  }
  __exposeMedia(MediaKeySession,["message","keystatuseschange"]);
  __exposeMedia(MediaKeyStatusMap);
  __exposeMedia(MediaKeyMessageEvent);
  return {
    create(keysId,type) {
      if (unavailable.has(keysId)) throw fail("InvalidStateError");
      return new MediaKeySession(internal,keysId,type);
    },
    event, active:()=>sessions.size > 0,
    disconnect() { reset("internal-error"); },
  };
})
