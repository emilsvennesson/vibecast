// Cooperative classic workers share the session's scheduler and network quotas.
globalThis.__installWorkers = (enqueue, messages, media, lookupBlob) => {
  const factories = __workers, receivers = new Map([[0,__xhrEvent]]);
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
    #scope;
    constructor(script, options={}) {
      super();
      if (!arguments.length) throw TypeError();
      const url = new URL(script,location.href);
      if (url.origin !== location.origin) throw new DOMException("Worker origin","SecurityError");
      if (options.type && options.type !== "classic")
        throw new DOMException("Classic workers only","NotSupportedError");
      const factory = factories.shift();
      if (!factory) throw new QuotaExceededError("Worker limit");
      const deliver = task => enqueue(()=>{if (this.#scope) task();});
      const error = () => deliver(()=>messages.dispatch(this,new Event("error")));
      const scope = factory(url.href,String(options.name ?? ""),{
        destination:messages.realm,media,MediaSource,ManagedMediaSource,
        send:data=>deliver(()=>messages.dispatch(this,new MessageEvent("message",{data}))),
        error, close:()=>this.terminate(), setTimeout, setInterval, clearTimeout
      });
      this.#scope = scope;
      receivers.set(scope.index,scope.xhr);
      // Resolve before returning. A creator may revoke the URL immediately.
      const source = url.protocol === "blob:" ? blobScript(url.href) : undefined;
      deliver(()=>scope.start(source));
    }
    postMessage(data,options=[]) {
      if (!arguments.length) throw TypeError();
      const scope = this.#scope;
      if (!scope) return;
      const copy = messages.snapshot(data, Array.isArray(options) ? options : options.transfer ?? [],scope.realm);
      enqueue(()=>{if (this.#scope) scope.receive(copy);});
    }
    terminate() {
      const scope = this.#scope;
      if (!scope) return;
      this.#scope = null;
      receivers.delete(scope.index);
      scope.stop();
    }
  };
};
