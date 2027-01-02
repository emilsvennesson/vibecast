// WebCodecs chunk objects own immutable snapshots. Keep the payload private
// until it is copied into a caller-provided view or queued for MSE.
globalThis.__installChunks = bytes => {
  const values = new WeakMap();
  function integer(value) {
    const n = Math.trunc(+value);
    if (!Number.isSafeInteger(n)) throw TypeError("Invalid chunk time");
    return n;
  }
  function define(kind,name) {
    const Type = class {
      constructor(init) {
        const {type,data,transfer=[]} = init;
        if (type !== "key" && type !== "delta") throw TypeError("Invalid chunk type");
        const timestamp = integer(init.timestamp);
        const duration = init.duration === undefined ? null : integer(init.duration);
        if (duration < 0) throw TypeError("Negative duration");
        if (init.decryptConfig != null) throw new DOMException("Encrypted chunks","NotSupportedError");
        const buffers = Array.from(transfer);
        if (new Set(buffers).size !== buffers.length || buffers.some(b=>bytes.fixed(b).detached))
          throw new DOMException("Invalid transfer","DataCloneError");
        const payload = bytes(data).slice();
        for (const buffer of buffers) buffer.transfer(0);
        values.set(this,{kind,type,timestamp,duration,payload});
      }
      get type() { return values.get(this).type; }
      get timestamp() { return values.get(this).timestamp; }
      get duration() { return values.get(this).duration; }
      get byteLength() { return values.get(this).payload.byteLength; }
      copyTo(destination) {
        const target = bytes(destination), {payload} = values.get(this);
        if (target.length < payload.length) throw TypeError("Destination too small");
        target.set(payload);
      }
      get [Symbol.toStringTag]() { return name; }
    };
    Object.defineProperty(Type,"name",{value:name});
    __exposeMedia(Type);
  }
  define("video","EncodedVideoChunk");
  define("audio","EncodedAudioChunk");
  function batch(input,kind) {
    const list = values.has(input) ? [input] : [...input];
    if (list.length > 4096) throw new QuotaExceededError("Too many chunks");
    if (!list.length) throw TypeError("Empty chunk sequence");
    let size = 0;
    const records = list.map(chunk=>{
      const value = values.get(chunk);
      if (!value || value.kind !== kind || !value.duration) throw TypeError("Invalid encoded chunk");
      if (value.timestamp < 0 || value.duration > 0xffffffff)
        throw new DOMException("Chunk time out of range","NotSupportedError");
      size += value.payload.length;
      if (size > 16*1024*1024) throw new QuotaExceededError("Append too large");
      return [value.type === "key",value.timestamp,value.duration,value.payload.toBase64()];
    });
    return {size,records};
  }
  function config(input) {
    // Preserve the core MSE DOMString overload for null.
    if (input === null || typeof input === "string") return null;
    const {audioConfig:audio,videoConfig:video} = input;
    if ((audio === undefined) === (video === undefined)) throw TypeError("Expected one decoder configuration");
    const options = audio ?? video;
    if (typeof options?.codec !== "string" || !options.codec.trim()) throw TypeError("Missing codec");
    if (audio && (!(audio.sampleRate > 0) || !(audio.numberOfChannels > 0))) throw TypeError("Invalid audio config");
    const codec = options.codec.toLowerCase();
    const vp9 = /^vp09\.00\.(\d{2})\.08$/.exec(codec);
    if (options.encryptionScheme || options.description != null ||
        (audio ? codec !== "opus" || audio.sampleRate !== 48000 || ![1,2].includes(audio.numberOfChannels) : !vp9))
      throw new DOMException("Unsupported decoder configuration","NotSupportedError");
    const kind = audio ? "audio" : "video";
    return {kind,parameter:audio ? audio.numberOfChannels : Number(vp9[1]),mime:kind+'/mp4; codecs="'+codec+'"'};
  }
  return {batch,config};
};
