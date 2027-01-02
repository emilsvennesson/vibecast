// Same-window messaging for receiver applications.
globalThis.__installMessaging = (enqueue, dispatch) => {
  class MessageEvent extends Event {
    constructor(type, init={}) {
      super(type,init);
      this.data = "data" in init ? init.data : null;
      this.origin = init.origin ?? "";
      this.source = init.source ?? null;
      this.ports = [];
      this.lastEventId = "";
    }
  }
  globalThis.MessageEvent = MessageEvent;
  // Receiver messages stay in this window. Snapshot the graph before
  // detaching any buffers so a failed clone leaves the sender intact.
  function snapshot(value, transfer) {
    const invalid = () => new DOMException("Cannot clone message","DataCloneError");
    const buffers = new Set();
    for (const buffer of transfer) {
      if (!(buffer instanceof ArrayBuffer) || buffer.detached || buffers.has(buffer)) throw invalid();
      buffers.add(buffer);
    }
    const seen = new Map();
    function copy(v) {
      if (typeof v === "function" || typeof v === "symbol" || v instanceof EventTarget) throw invalid();
      if (v === null || typeof v !== "object") return v;
      if (seen.has(v)) return seen.get(v);
      let result;
      if (v instanceof ArrayBuffer) {
        if (v.detached) throw invalid();
        result = v.slice(0);
      } else if (ArrayBuffer.isView(v)) {
        result = new v.constructor(copy(v.buffer),v.byteOffset,v instanceof DataView ? v.byteLength : v.length);
      } else if (v instanceof Date) result = new Date(v.getTime());
      else if (v instanceof RegExp) result = new RegExp(v.source,v.flags);
      else if (v instanceof Map || v instanceof Set) {
        result = v instanceof Map ? new Map() : new Set();
        seen.set(v,result);
        v.forEach((item,key)=> v instanceof Map ? result.set(copy(key),copy(item)) : result.add(copy(item)));
      } else {
        if (v instanceof Promise || v instanceof WeakMap || v instanceof WeakSet) throw invalid();
        result = Array.isArray(v) ? new Array(v.length) : {};
        seen.set(v,result);
        for (const key of Object.keys(v))
          Object.defineProperty(result,key,{value:copy(v[key]),writable:true,enumerable:true,configurable:true});
      }
      seen.set(v,result);
      return result;
    }
    const data = copy(value);
    for (const buffer of buffers) if (buffer.detached) throw invalid();
    for (const buffer of buffers) buffer.transfer(0);
    return data;
  }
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
};
