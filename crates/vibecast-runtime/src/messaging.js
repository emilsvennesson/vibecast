// Message data is constructed with the receiving realm’s prototypes.
// Pending worker messages snapshot into the window before a realm exists.
globalThis.__messageTarget = (() => {
  const views = [DataView, Uint8Array, Uint8ClampedArray, Int8Array, Uint16Array, Int16Array,
    Uint32Array, Int32Array, Float32Array, Float64Array, BigUint64Array, BigInt64Array];
  // A transfer moves the right to attach a particular MediaSource. Each
  // realm has its own handle identity and the underlying resource is shared.
  const handles = new WeakMap();
  class MediaSourceHandle {
    constructor() { throw TypeError("Illegal constructor"); }
    get [Symbol.toStringTag]() { return "MediaSourceHandle"; }
  }
  Object.defineProperty(globalThis,"MediaSourceHandle",{value:MediaSourceHandle,writable:true,configurable:true});
  function handle(resource) {
    const value = Object.create(MediaSourceHandle.prototype);
    handles.set(value,{resource,assigned:false});
    return value;
  }
  const realm = {Array,Object,Map,Set,Date,RegExp,Uint8Array,views,handle};
  return {realm,views,handles};
})();
globalThis.__installMessaging = (enqueue, dispatch) => {
  class MessageEvent extends Event {
    constructor(type, init={}) {
      super(type,init);
      this.data = "data" in init ? init.data : null;
      this.origin = init.origin ?? "";
      this.source = init.source ?? null;
      this.ports = init.ports ?? [];
      this.lastEventId = "";
    }
  }
  globalThis.MessageEvent = MessageEvent;
  const {realm,views,handles} = __messageTarget;
  delete globalThis.__messageTarget;
  // Snapshot the graph before
  // detaching any buffers so a failed clone leaves the sender intact.
  function snapshot(value, transfer, target=realm, forwarded) {
    const invalid = () => new DOMException("Cannot clone message","DataCloneError");
    const buffers = new Set(), moved = new Map();
    for (const buffer of transfer) {
      const entry = handles.get(buffer);
      if (entry) {
        if (entry.assigned || !entry.resource || moved.has(buffer)) throw invalid();
        moved.set(buffer,entry);
        continue;
      }
      if (!(buffer instanceof ArrayBuffer) || buffer.detached || buffers.has(buffer)) throw invalid();
      buffers.add(buffer);
    }
    const seen = new Map();
    function copy(v) {
      if (typeof v === "function" || typeof v === "symbol" || v instanceof EventTarget) throw invalid();
      if (v === null || typeof v !== "object") return v;
      if (seen.has(v)) return seen.get(v);
      let result;
      if (handles.has(v)) {
        if (!moved.has(v)) throw invalid();
        result = target.handle(moved.get(v).resource);
        forwarded?.push(result);
      } else if (v instanceof ArrayBuffer) {
        if (v.detached) throw invalid();
        result = new target.Uint8Array(new Uint8Array(v)).buffer;
      } else if (ArrayBuffer.isView(v)) {
        const Type = target.views[views.findIndex(Type=>v instanceof Type)];
        if (!Type || v.buffer.detached) throw invalid();
        result = new Type(copy(v.buffer),v.byteOffset,v instanceof DataView ? v.byteLength : v.length);
      } else if (v instanceof Date) result = new target.Date(v.getTime());
      else if (v instanceof RegExp) result = new target.RegExp(v.source,v.flags);
      else if (v instanceof Map || v instanceof Set) {
        result = v instanceof Map ? new target.Map() : new target.Set();
        seen.set(v,result);
        v.forEach((item,key)=> v instanceof Map ? result.set(copy(key),copy(item)) : result.add(copy(item)));
      } else {
        if (v instanceof Promise || v instanceof WeakMap || v instanceof WeakSet) throw invalid();
        result = Array.isArray(v) ? new target.Array(v.length) : new target.Object();
        seen.set(v,result);
        for (const key of Object.keys(v))
          Object.defineProperty(result,key,{value:copy(v[key]),writable:true,enumerable:true,configurable:true});
      }
      seen.set(v,result);
      return result;
    }
    const data = copy(value);
    for (const buffer of buffers) if (buffer.detached) throw invalid();
    for (const entry of moved.values()) if (entry.assigned || !entry.resource) throw invalid();
    for (const buffer of buffers) buffer.transfer(0);
    for (const entry of moved.values()) entry.resource = null;
    return data;
  }
  // Separate heaps support the JSON subset. Reject unsupported values
  // instead of silently turning binary data or maps into plain objects.
  function json(value) {
    try {
      return JSON.stringify(snapshot(value,[]),(_,v)=>{
        if (v === undefined || typeof v === "number" && !Number.isFinite(v) ||
            v && typeof v === "object" && !Array.isArray(v) && Object.getPrototypeOf(v) !== Object.prototype)
          throw TypeError();
        return v;
      });
    } catch { throw new DOMException("Cannot serialize frame message","DataCloneError"); }
  }
  // Ports queue incoming events until start() or assignment to onmessage.
  const ports = new WeakMap();
  class MessagePort extends EventTarget {
    constructor() { throw TypeError("Illegal constructor"); }
    get onmessage() { return ports.get(this).handler; }
    set onmessage(fn) {
      ports.get(this).handler = typeof fn === "function" ? fn : null;
      this.start();
    }
    start() {
      const state = ports.get(this);
      if (!state.pending) return;
      const events = state.pending;
      state.pending = null;
      for (const event of events) state.receive(event);
    }
    close() {
      const state = ports.get(this);
      if (!state.send) return;
      state.pending = null;
      state.send = null;
      state.closed?.();
      state.closed = null;
    }
    postMessage(data,options=[]) {
      if (!arguments.length) throw TypeError();
      ports.get(this).send?.(data,options);
    }
  }
  globalThis.MessagePort = MessagePort;
  function port(send,closed) {
    const port = Object.create(MessagePort.prototype);
    const state = {send,closed,handler:null,pending:[],receive(event) {
      if (!state.send) return;
      if (state.pending) state.pending.push(event);
      else enqueue(()=>{if (state.send) dispatch(port,event);});
    }};
    ports.set(port,state);
    return {port,receive:(data,failed)=>state.receive(new MessageEvent(
      failed ? "messageerror" : "message",{data}
    ))};
  }
  const messaging = {snapshot,realm,dispatch,handles,json,port};
  if (globalThis.__workerIndex) return messaging;
  globalThis.postMessage = function(message, target="/", transfer=[]) {
    if (!arguments.length) throw TypeError();
    if (target && typeof target === "object") {
      transfer = target.transfer ?? [];
      target = target.targetOrigin ?? "/";
    }
    const origin = location.origin;
    if (target === "/") target = origin;
    else if (target !== "*") {
      try { target = new URL(target).origin; }
      catch { throw new DOMException("Invalid target origin","SyntaxError"); }
    }
    const data = snapshot(message,transfer);
    if (target !== "*" && target !== origin) return;
    enqueue(()=>{
      const event = new MessageEvent("message",{data,origin,source:window});
      dispatch(window,event);
    });
  };
  return messaging;
};
