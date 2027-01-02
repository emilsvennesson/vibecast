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

// MSE and EME accept Web IDL BufferSource arguments without AllowShared or
// AllowResizable. Check the backing buffer before accessing a view's bytes.
globalThis.__mediaBytes = (() => {
  // Read internal slots with the built-in accessors. User-defined properties
  // on a view or its prototype must not redirect an append to another buffer.
  const getter = (proto,key) => Function.call.bind(Object.getOwnPropertyDescriptor(proto,key).get);
  const resizable = getter(ArrayBuffer.prototype,"resizable");
  const size = getter(ArrayBuffer.prototype,"byteLength");
  const viewSlots = proto => ({
    buffer:getter(proto,"buffer"),offset:getter(proto,"byteOffset"),size:getter(proto,"byteLength"),
  });
  const typed = viewSlots(Object.getPrototypeOf(Uint8Array.prototype));
  const view = viewSlots(DataView.prototype);
  const {isView} = ArrayBuffer;
  function fixed(buffer) {
    // The ArrayBuffer accessor also rejects SharedArrayBuffer and impostors.
    if (resizable(buffer)) throw TypeError("Expected a fixed ArrayBuffer");
    return buffer;
  }
  function bytes(data) {
    let buffer = data, slots;
    if (isView(data)) {
      try { buffer = typed.buffer(data); slots = typed; }
      catch { buffer = view.buffer(data); slots = view; }
    }
    // Reading byteLength on a detached DataView throws. MSE consumes no bytes.
    if (!size(fixed(buffer))) return new Uint8Array();
    return slots ? new Uint8Array(buffer,slots.offset(data),slots.size(data)) : new Uint8Array(buffer);
  }
  bytes.fixed = fixed;
  return bytes;
})();
