// Cooperative classic workers share the session's scheduler and network quotas.
globalThis.__installWorkers = (enqueue, launches, messages, media, lookupBlob, decoding) => {
  const read = __script, receivers = new Map([[0,__xhrEvent]]);
  const serviceScript = globalThis.__serviceScript;
  delete globalThis.__serviceScript;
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
  // One scheduler and quota for all classic worker types. Keep access to
  // the other realm private, including when a client posts before startup.
  function launch(script, options, kind, client) {
    const url = new URL(script,location.href);
    if (url.origin !== location.origin) throw new DOMException("Worker origin","SecurityError");
    if (options.type && options.type !== "classic")
      throw new DOMException("Classic workers only","NotSupportedError");
    const name = String(options.name ?? "");
    const source = url.protocol === "blob:" ? blobScript(url.href) : undefined;
    if (receivers.size - 1 + launches.size >= 32 || started + launches.size >= 64)
      throw new QuotaExceededError("Worker limit");
    let scope, terminated = false;
    const pending = [];
    function stop() {
      pending.length = 0;
      launches.delete(agent);
      if (!scope) return;
      receivers.delete(scope.index);
      scope.stop();
      scope = null;
      client.closed?.();
    }
    function ready(task) {
      if (scope) task(scope);
      else if (launches.has(agent)) pending.push(task);
    }
    const agent = {
      ready,
      terminate() { terminated = true; stop(); },
      post(data,options,receive) {
        if (!scope && !launches.has(agent)) return;
        const transfer = Array.isArray(options) ? options : options.transfer ?? [];
        // Snapshot synchronously so transferables detach before returning.
        // Never reconstruct a MediaSourceHandle in a different agent cluster.
        const handles = [];
        const direct = scope && kind === "dedicated";
        const copy = messages.snapshot(data,transfer,direct ? scope.realm : messages.realm,handles);
        const failed = kind !== "dedicated" && handles.length > 0;
        ready(target=>{
          const value = failed ? null : direct ? copy : messages.snapshot(copy,handles,target.realm);
          enqueue(()=>{if (scope) receive(target,value,failed);});
        });
      },
    };
    launches.set(agent,()=>{
      const script = kind === "service" ? serviceScript(url.href) : source === undefined ? read(url.href) : source;
      if (script == null) {
        stop();
        client.error();
        return;
      }
      const factory = available;
      available = null;
      started++;
      const deliver = task => enqueue(()=>{if (!terminated) task();});
      scope = factory(url.href,name,{
        kind,enqueue:deliver,destination:messages.realm,media,decoding,MediaSource,ManagedMediaSource,
        send:data=>deliver(()=>client.send(data)),error:()=>deliver(client.error),
        close:stop,setTimeout,setInterval,clearTimeout
      });
      receivers.set(scope.index,scope.xhr);
      if (!scope.start(script)) {
        stop();
        return;
      }
      for (const task of pending.splice(0)) if (scope) task(scope);
    });
    return agent;
  }
  globalThis.Worker = class Worker extends EventTarget {
    #agent;
    constructor(script,options={}) {
      super();
      if (!arguments.length) throw TypeError();
      this.#agent = launch(script,options,"dedicated",{
        send:data=>messages.dispatch(this,new MessageEvent("message",{data})),
        error:()=>messages.dispatch(this,new Event("error")),
      });
    }
    postMessage(data,options=[]) {
      if (!arguments.length) throw TypeError();
      this.#agent.post(data,options,(scope,value)=>scope.receive(value));
    }
    terminate() { this.#agent.terminate(); }
  };
  const shared = new Map();
  globalThis.SharedWorker = class SharedWorker extends EventTarget {
    constructor(script,options={}) {
      super();
      if (!arguments.length) throw TypeError();
      if (typeof options === "string") options = {name:options};
      const url = new URL(script,location.href);
      url.hash = "";
      const key = JSON.stringify([url.href,String(options.name ?? "")]);
      let entry = shared.get(key);
      if (!entry) {
        const clients = new Set();
        const agent = launch(url.href,options,"shared",{
          error() {
            shared.delete(key);
            for (const client of clients) messages.dispatch(client,new Event("error"));
          },
          closed:()=>shared.delete(key),
        });
        shared.set(key,entry={agent,clients});
      }
      const {agent,clients} = entry;
      clients.add(this);
      let remote;
      const local = messages.port((data,options)=>
        agent.post(data,options,(_,value,failed)=>remote?.receive(value,failed)),()=>{
          clients.delete(this);
          remote?.port.close();
          remote = null;
        });
      this.port = local.port;
      agent.ready(scope=>{
        if (clients.has(this)) remote = scope.connect(local.receive);
      });
    }
  };
  if (serviceScript) __installServiceWorkers(launch,enqueue,messages.dispatch);
  delete globalThis.__installServiceWorkers;
  // Private handoff between the window scheduler and the QuickJS host.
  return factory=>{
    if (factory) available = factory;
    return launches.size > 0 && !available;
  };
};
