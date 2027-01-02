Object.assign((href,name,host) => {
  globalThis.location = {href,toString(){return href;}};
  __prepareWorker();
  delete globalThis.__prepareWorker;
  const messages = __installMessaging(null,__fireEvent);
  const run = __runScript, read = __script, xhr = __xhrEvent, abort = __abortRequests;
  const index = __workerIndex;
  for (const key of ["__installMessaging","__fireEvent","__workerIndex","__runScript","__script",
                     "__xhrEvent","__abortRequests"]) delete globalThis[key];
  class WorkerGlobalScope extends EventTarget {}
  class DedicatedWorkerGlobalScope extends WorkerGlobalScope {}
  Object.setPrototypeOf(globalThis,DedicatedWorkerGlobalScope.prototype);
  const timers = new Set();
  let stopped = false;
  function invoke(fn) {
    if (stopped) return;
    try { fn(); } catch { host.error(); }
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
    WorkerGlobalScope,DedicatedWorkerGlobalScope,self:globalThis,name,origin:location.origin,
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
    postMessage(data, options=[]) {
      if (!arguments.length) throw TypeError();
      const transfer = Array.isArray(options) ? options : options.transfer ?? [];
      if (!stopped) host.send(messages.snapshot(data,transfer,host.destination));
    },
  });
  const release = __installWorkerMedia(host,messages,invoke);
  delete globalThis.__installWorkerMedia;
  return {
    index,realm:messages.realm,
    start:source=>invoke(()=>run(source)),
    receive:data=>invoke(()=>messages.dispatch(self,new MessageEvent("message",{data}))),
    xhr:(raw,bytes)=>invoke(()=>xhr(raw,bytes && new Uint8Array(bytes))),
    stop() {
      stopped = true;
      for (const id of timers) clear(id);
      abort();
      release();
    },
  };
},{realm:__messageTarget.realm})
