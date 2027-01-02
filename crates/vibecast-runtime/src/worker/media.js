// Both realms use the same presentation. Keep the Window element, native
// bindings and event targets private to the realm that owns them.
globalThis.__installWorkerMedia = (host,messages,invoke) => {
  const mediaBytes = __mediaBytes;
  const chunks = __installChunks(mediaBytes);
  delete globalThis.__installChunks;
  delete globalThis.__mediaBytes;
  const links = new WeakMap(), wrappers = new WeakMap();
  const owner = {active:new Set(),closed:false};
  const internal = Symbol();
  const ranges = __timeRanges;
  const BufferedChangeEvent = __bufferedChangeEvent(ranges);
  delete globalThis.__bufferedChangeEvent;
  delete globalThis.__installManaged;
  function localRanges(remote) {
    const data = [];
    for (let i=0; i<remote.length; ++i) data.push(remote.start(i),remote.end(i));
    return ranges(data);
  }
  function forward(target,remote,events) {
    links.set(target,remote);
    wrappers.set(remote,target);
    for (const type of events) remote.addEventListener(type,event=>invoke(()=>{
      const local = type === "bufferedchange" ? new BufferedChangeEvent(type,{
        addedRanges:localRanges(event.addedRanges),removedRanges:localRanges(event.removedRanges),
      }) : new Event(type);
      messages.dispatch(target,local);
    }));
  }
  function call(operation) {
    try { return operation(); }
    catch (e) {
      if (e.name === "TypeError") throw TypeError(e.message);
      throw new DOMException(e.message,e.name);
    }
  }
  class SourceBufferList extends EventTarget {
    constructor(key = null, remote) {
      super();
      if (key !== internal) throw TypeError("Illegal constructor");
      const list = new Proxy(this,{
        get(target,key,receiver) {
          if (typeof key === "string" && /^(0|[1-9]\d*)$/.test(key))
            return wrappers.get(remote[key]);
          return Reflect.get(target,key,receiver);
        },
      });
      forward(list,remote,["addsourcebuffer","removesourcebuffer"]);
      return list;
    }
    get length() { return links.get(this).length; }
    [Symbol.iterator]() { return Array.prototype.values.call(this); }
  }
  class SourceBuffer extends EventTarget {
    constructor(key = null, remote) {
      super();
      if (key !== internal) throw TypeError("Illegal constructor");
      forward(this,remote,["updatestart","update","updateend","abort","error","bufferedchange"]);
    }
    get buffered() { return call(()=>localRanges(links.get(this).buffered)); }
    get updating() { return links.get(this).updating; }
    abort() { call(()=>links.get(this).abort()); }
    changeType(type) { call(()=>links.get(this).changeType(type)); }
    remove(start,end) { call(()=>links.get(this).remove(start,end)); }
    async appendEncodedChunks(input) {
      const target = links.get(this);
      const batch = chunks.batch(input,target.kind);
      try { await host.media.appendBatch(target,batch); }
      catch (e) { throw new DOMException(e.message,e.name); }
    }
    appendBuffer(data) {
      const bytes = mediaBytes(data);
      call(()=>links.get(this).appendBuffer(new host.destination.Uint8Array(bytes)));
    }
  }
  for (const key of ["mode","timestampOffset","appendWindowStart","appendWindowEnd"]) {
    const slot = {
      get [key]() { return links.get(this)[key]; },
      set [key](value) { call(()=>{links.get(this)[key] = value;}); },
    };
    Object.defineProperty(SourceBuffer.prototype,key,Object.getOwnPropertyDescriptor(slot,key));
  }
  class ManagedSourceBuffer extends SourceBuffer {}
  class MediaSource extends EventTarget {
    #handle;
    #all;
    #active;
    constructor() {
      super();
      const source = this instanceof ManagedMediaSource ? new host.ManagedMediaSource() : new host.MediaSource();
      const resource = {source,owner,used:false};
      this.#handle = messages.realm.handle(resource);
      this.#all = new SourceBufferList(internal,source.sourceBuffers);
      this.#active = new SourceBufferList(internal,source.activeSourceBuffers);
      forward(this,source,["sourceopen","sourceended","sourceclose","startstreaming","endstreaming"]);
    }
    static get canConstructInDedicatedWorker() { return true; }
    static isTypeSupported(type) { return call(()=>host.MediaSource.isTypeSupported(type)); }
    get handle() { return this.#handle; }
    get sourceBuffers() { return this.#all; }
    get activeSourceBuffers() { return this.#active; }
    get readyState() { return links.get(this).readyState; }
    get duration() { return links.get(this).duration; }
    set duration(value) { call(()=>{links.get(this).duration = value;}); }
    addSourceBuffer(type) {
      const buffer = call(()=>links.get(this).addSourceBuffer(type));
      return this instanceof ManagedMediaSource ? new ManagedSourceBuffer(internal,buffer) : new SourceBuffer(internal,buffer);
    }
    removeSourceBuffer(buffer) { call(()=>links.get(this).removeSourceBuffer(links.get(buffer))); }
    endOfStream(error = undefined) { call(()=>links.get(this).endOfStream(error)); }
    setLiveSeekableRange(start,end) { call(()=>links.get(this).setLiveSeekableRange(start,end)); }
    clearLiveSeekableRange() { call(()=>links.get(this).clearLiveSeekableRange()); }
  }
  class ManagedMediaSource extends MediaSource {
    get streaming() { return links.get(this).streaming; }
  }
  __exposeSourceTypes(__exposeMedia,MediaSource,SourceBuffer,SourceBufferList);
  __exposeMedia(ManagedMediaSource,["startstreaming","endstreaming"]);
  __exposeMedia(ManagedSourceBuffer,["bufferedchange"]);
  __exposeMedia(BufferedChangeEvent);
  delete globalThis.__exposeMedia;
  delete globalThis.__exposeSourceTypes;
  return ()=>{
    owner.closed = true;
    for (const resource of owner.active) host.media.release(resource);
  };
};
