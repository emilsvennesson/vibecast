// Both realms use the same presentation. Keep the Window element, native
// bindings and event targets private to the realm that owns them.
globalThis.__installWorkerMedia = (host,messages,invoke) => {
  const links = new WeakMap(), wrappers = new WeakMap();
  const owner = {active:new Set(),closed:false};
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
    constructor(remote) {
      super();
      forward(this,remote,["addsourcebuffer","removesourcebuffer"]);
    }
    get length() { return links.get(this).length; }
    get 0() { return wrappers.get(links.get(this)[0]); }
    get 1() { return wrappers.get(links.get(this)[1]); }
    [Symbol.iterator]() { return Array.prototype.values.call(this); }
  }
  class SourceBuffer extends EventTarget {
    constructor(remote) {
      super();
      forward(this,remote,["updatestart","update","updateend","abort","error","bufferedchange"]);
    }
    get buffered() { return call(()=>localRanges(links.get(this).buffered)); }
    get updating() { return links.get(this).updating; }
    abort() { call(()=>links.get(this).abort()); }
    changeType(type) { call(()=>links.get(this).changeType(type)); }
    remove(start,end) { call(()=>links.get(this).remove(start,end)); }
    appendBuffer(data) {
      if (!(data instanceof ArrayBuffer || ArrayBuffer.isView(data))) throw TypeError();
      const bytes = !data.byteLength ? new Uint8Array() : data instanceof ArrayBuffer ?
        new Uint8Array(data) : new Uint8Array(data.buffer,data.byteOffset,data.byteLength);
      call(()=>links.get(this).appendBuffer(new host.destination.Uint8Array(bytes)));
    }
  }
  for (const key of ["mode","timestampOffset","appendWindowStart","appendWindowEnd"]) {
    Object.defineProperty(SourceBuffer.prototype,key,{
      enumerable:true,configurable:true,
      get() { return links.get(this)[key]; },
      set(value) { call(()=>{links.get(this)[key] = value;}); },
    });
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
      this.#all = new SourceBufferList(source.sourceBuffers);
      this.#active = new SourceBufferList(source.activeSourceBuffers);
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
      return this instanceof ManagedMediaSource ? new ManagedSourceBuffer(buffer) : new SourceBuffer(buffer);
    }
    removeSourceBuffer(buffer) { call(()=>links.get(this).removeSourceBuffer(links.get(buffer))); }
    endOfStream(error) { call(()=>links.get(this).endOfStream(error)); }
    setLiveSeekableRange(start,end) { call(()=>links.get(this).setLiveSeekableRange(start,end)); }
    clearLiveSeekableRange() { call(()=>links.get(this).clearLiveSeekableRange()); }
  }
  class ManagedMediaSource extends MediaSource {
    get streaming() { return links.get(this).streaming; }
  }
  Object.assign(globalThis,{MediaSource,SourceBuffer,SourceBufferList,ManagedMediaSource,
    ManagedSourceBuffer,BufferedChangeEvent});
  return ()=>{
    owner.closed = true;
    for (const resource of owner.active) host.media.release(resource);
  };
};
