// Cooperative classic workers share the session's scheduler and network quotas.
globalThis.__installWorkers = (enqueue, launches, messages, media, lookupBlob) => {
  const read = __script, receivers = new Map([[0,__xhrEvent]]);
  let available, started = 0;
  delete globalThis.__abortRequests;
  globalThis.__xhrEvent = (raw, bytes) => {
    const index = Math.floor(JSON.parse(raw).id / 0x1000000);
    receivers.get(index)?.(raw,bytes);
  };
  function blobScript(url) {
    try {
      const {type,bytes} = lookupBlob(url);
      if (!/^(application|text)\/(java|ecma)script$/.test(type.split(";")[0].trim())) return null;
      return __decodeUtf8(bytes.toBase64());
    } catch { return null; }
  }
  globalThis.Worker = class Worker extends EventTarget {
    #terminated = false;
    #scope;
    #pending = [];
    constructor(script, options={}) {
      super();
      if (!arguments.length) throw TypeError();
      const url = new URL(script,location.href);
      if (url.origin !== location.origin) throw new DOMException("Worker origin","SecurityError");
      if (options.type && options.type !== "classic")
        throw new DOMException("Classic workers only","NotSupportedError");
      const name = String(options.name ?? "");
      // Resolve before returning. A creator may revoke the URL immediately.
      const source = url.protocol === "blob:" ? blobScript(url.href) : undefined;
      if (receivers.size - 1 + launches.size >= 32 || started + launches.size >= 64)
        throw new QuotaExceededError("Worker limit");
      launches.set(this,()=>{
        const script = source === undefined ? read(url.href) : source;
        if (script == null) {
          this.#stop();
          messages.dispatch(this,new Event("error"));
          return;
        }
        // Once code runs this realm must never be given to another worker.
        const factory = available;
        available = null;
        started++;
        // close() stops future worker tasks. Already posted messages belong
        // to the window queue unless the parent explicitly terminates us.
        const deliver = task => enqueue(()=>{if (!this.#terminated) task();});
        const scope = factory(url.href,name,{
          destination:messages.realm,media,MediaSource,ManagedMediaSource,
          send:data=>deliver(()=>messages.dispatch(this,new MessageEvent("message",{data}))),
          error:()=>deliver(()=>messages.dispatch(this,new Event("error"))),
          close:()=>this.#stop(), setTimeout, setInterval, clearTimeout
        });
        this.#scope = scope;
        receivers.set(scope.index,scope.xhr);
        scope.start(script);
        for (const {data,handles} of this.#pending)
          this.#deliver(messages.snapshot(data,handles,scope.realm));
        this.#pending = [];
      });
    }
    postMessage(data,options=[]) {
      if (!arguments.length) throw TypeError();
      if (!this.#scope && !launches.has(this)) return;
      const transfer = Array.isArray(options) ? options : options.transfer ?? [];
      if (this.#scope) {
        this.#deliver(messages.snapshot(data,transfer,this.#scope.realm));
      } else {
        // Detach transfers now, then construct the receiving prototypes at startup.
        const handles = [];
        const copy = messages.snapshot(data,transfer,messages.realm,handles);
        this.#pending.push({data:copy,handles});
      }
    }
    #deliver(copy) {
      enqueue(()=>this.#scope?.receive(copy));
    }
    terminate() {
      this.#terminated = true;
      this.#stop();
    }
    #stop() {
      this.#pending = [];
      launches.delete(this);
      const scope = this.#scope;
      if (!scope) return;
      this.#scope = null;
      receivers.delete(scope.index);
      scope.stop();
    }
  };
  // Private handoff between the window scheduler and the QuickJS host.
  return factory=>{
    if (factory) available = factory;
    return launches.size > 0 && !available;
  };
};
