(href,name,host) => {
  globalThis.location = {href,toString(){return href;}};
  __prepareWorker();
  delete globalThis.__prepareWorker;
  const messages = __installMessaging(host.enqueue,__fireEvent);
  const run = __runScript, read = __script, xhr = __xhrEvent, abort = __abortRequests;
  const index = __workerIndex;
  for (const key of ["__installMessaging","__fireEvent","__workerIndex","__runScript","__script",
                     "__xhrEvent","__abortRequests"]) delete globalThis[key];
  class WorkerGlobalScope extends EventTarget {}
  class DedicatedWorkerGlobalScope extends WorkerGlobalScope {}
  class SharedWorkerGlobalScope extends WorkerGlobalScope {}
  const dedicated = host.kind === "dedicated";
  class ServiceWorkerGlobalScope extends WorkerGlobalScope {}
  const service = host.kind === "service";
  const Scope = service ? ServiceWorkerGlobalScope : dedicated ? DedicatedWorkerGlobalScope : SharedWorkerGlobalScope;
  Object.setPrototypeOf(globalThis,Scope.prototype);
  const timers = new Set();
  let stopped = false;
  function invoke(fn) {
    if (stopped) return;
    try { fn(); return true; } catch { host.error(); }
  }
  function schedule(fn,ms,args,repeat) {
    if (stopped) return;
    const id = (repeat ? host.setInterval : host.setTimeout)(()=>{
      if (!repeat) timers.delete(id);
      invoke(()=>fn(...args));
    },ms);
    timers.add(id);
    return id;
  }
  function clear(id) { if (timers.delete(id)) host.clearTimeout(id); }
  function load(url) {
    const source = read(url);
    if (source == null) throw new DOMException("Cannot load worker script","NetworkError");
    run(source);
  }
  const noop = ()=>{};
  Object.assign(globalThis,{
    WorkerGlobalScope,[Scope.name]:Scope,self:globalThis,name,origin:location.origin,
    console:{log:noop,debug:noop,info:noop,warn:noop,error:noop},
    addEventListener:EventTarget.prototype.addEventListener.bind(globalThis),
    removeEventListener:EventTarget.prototype.removeEventListener.bind(globalThis),
    dispatchEvent:EventTarget.prototype.dispatchEvent.bind(globalThis),
    close:()=>host.close(),
    setTimeout:(fn,ms,...args)=>schedule(fn,ms,args,false),
    setInterval:(fn,ms,...args)=>schedule(fn,ms,args,true),
    clearTimeout:clear,clearInterval:clear,
    importScripts(...urls) {
      for (const url of urls) load(new URL(url,href).href);
    },
  });
  function send(reply,data,options=[]) {
    const transfer = Array.isArray(options) ? options : options.transfer ?? [];
    if (!stopped) reply(messages.snapshot(data,transfer,host.destination));
  }
  class WorkerNavigator {
    constructor() { throw TypeError("Illegal constructor"); }
    get [Symbol.toStringTag]() { return "WorkerNavigator"; }
  }
  __exposeMedia(WorkerNavigator);
  globalThis.navigator = Object.create(WorkerNavigator.prototype);
  __installDecodingInfo(host.decoding,WorkerNavigator,true);
  delete globalThis.__installDecodingInfo;
  let release = noop;
  if (dedicated) {
    globalThis.postMessage = function(data,options) {
      if (!arguments.length) throw TypeError();
      send(host.send,data,options);
    };
    release = __installWorkerMedia(host,messages,invoke);
  } else {
    if (!service) globalThis.onconnect = null;
    else delete globalThis.close;
    delete globalThis.MediaSourceHandle;
    delete globalThis.__installChunks;
    delete globalThis.__mediaBytes;
  }
  delete globalThis.__installWorkerMedia;
  const lifetimes = new WeakMap();
  class ExtendableEvent extends Event {
    waitUntil(promise) {
      const tasks = lifetimes.get(this);
      if (!tasks) throw new DOMException("Event ended","InvalidStateError");
      tasks.push(Promise.resolve(promise));
    }
  }
  class ExtendableMessageEvent extends ExtendableEvent {}
  if (service) Object.assign(globalThis,{ExtendableEvent,ExtendableMessageEvent});
  async function extend(event) {
    const tasks = [];
    lifetimes.set(event,tasks);
    try {
      messages.dispatch(self,event);
      while (tasks.length) await Promise.all(tasks.splice(0));
    } finally { lifetimes.delete(event); }
  }
  const client = {postMessage:(data,options)=>send(host.send,data,options)};
  return {
    lifecycle:type=>extend(new ExtendableEvent(type)),
    serviceMessage(data,failed) {
      const event = new ExtendableMessageEvent(failed ? "messageerror" : "message");
      Object.assign(event,{data,source:client,origin:location.origin,ports:[]});
      extend(event).catch(host.error);
    },
    index,realm:messages.realm,
    start:source=>invoke(()=>run(source)),
    connect(reply) {
      const remote = messages.port((data,options)=>send(reply,data,options));
      host.enqueue(()=>invoke(()=>messages.dispatch(self,new MessageEvent("connect",{
        source:remote.port,ports:[remote.port],
      }))));
      return remote;
    },
    receive:data=>invoke(()=>messages.dispatch(self,new MessageEvent("message",{data}))),
    xhr:(raw,bytes)=>invoke(()=>xhr(raw,bytes && new Uint8Array(bytes))),
    stop() {
      stopped = true;
      for (const id of timers) clear(id);
      abort();
      release();
    },
  };
}
