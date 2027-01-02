// Web IDL exposes enumerable members on prototypes and non-enumerable
// interface objects in each realm. Handler slots belong to each instance.
globalThis.__exposeMedia = function expose(Type,events=[]) {
  Object.defineProperty(globalThis,Type.name,{value:Type,writable:true,configurable:true});
  for (const key of Object.getOwnPropertyNames(Type.prototype)) {
    if (key !== "constructor") Object.defineProperty(Type.prototype,key,{enumerable:true});
  }
  for (const event of events) {
    const handlers = new WeakMap();
    const key = "on"+event;
    const slot = {
      get [key]() {
        if (!(this instanceof Type)) throw TypeError();
        return handlers.get(this) ?? null;
      },
      set [key](fn) {
        if (!(this instanceof Type)) throw TypeError();
        if (typeof fn === "function") handlers.set(this,fn);
        else handlers.delete(this);
      },
    };
    Object.defineProperty(Type.prototype,key,Object.getOwnPropertyDescriptor(slot,key));
  }
};
globalThis.__exposeSourceTypes = (expose,MediaSource,SourceBuffer,SourceBufferList) => {
  expose(MediaSource,["sourceopen","sourceended","sourceclose"]);
  for (const key of ["isTypeSupported","canConstructInDedicatedWorker"])
    Object.defineProperty(MediaSource,key,{enumerable:true});
  expose(SourceBuffer,["updatestart","update","updateend","abort","error"]);
  expose(SourceBufferList,["addsourcebuffer","removesourcebuffer"]);
};
