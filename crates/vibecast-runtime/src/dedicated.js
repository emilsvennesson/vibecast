// Cooperative classic workers share the session's scheduler and network quotas.
globalThis.__installWorkers = (enqueue, launches, messages, media, lookupBlob) => {
  const read = __script, factories = __workers, receivers = new Map([[0,__xhrEvent]]);
  delete globalThis.__workers;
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
    #factory;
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
      this.#factory = factories.shift();
      if (!this.#factory) throw new QuotaExceededError("Worker limit");
      launches.set(this,()=>{
        const script = source === undefined ? read(url.href) : source;
        if (script == null) {
          this.#stop();
          messages.dispatch(this,new Event("error"));
          return;
        }
        // Once code runs this realm must never be given to another worker.
        const factory = this.#factory;
        this.#factory = null;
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
        for (const data of this.#pending) this.#deliver(data);
        this.#pending = [];
      });
    }
    postMessage(data,options=[]) {
      if (!arguments.length) throw TypeError();
      const target = this.#scope ?? this.#factory;
      if (!target) return;
      const copy = messages.snapshot(data, Array.isArray(options) ? options : options.transfer ?? [],target.realm);
      if (this.#factory) this.#pending.push(copy);
      else this.#deliver(copy);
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
      if (this.#factory) {
        launches.delete(this);
        factories.push(this.#factory);
        this.#factory = null;
      }
      const scope = this.#scope;
      if (!scope) return;
      this.#scope = null;
      receivers.delete(scope.index);
      scope.stop();
    }
  };
};
