// WebCodecs chunk objects own immutable snapshots. Keep the payload private
// until it is copied into a caller-provided view or queued for MSE.
globalThis.__installChunks = (bytes,supportsOpusHeader) => {
  const values = new WeakMap();
  function integer(value) {
    const n = Math.trunc(+value);
    if (!Number.isSafeInteger(n)) throw TypeError("Invalid chunk time");
    return n;
  }
  function protection(config,size) {
    if (config == null) return null;
    if (config.encryptionScheme !== "cenc")
      throw new DOMException("Unsupported encryption scheme","NotSupportedError");
    const id = bytes(config.keyId), iv = bytes(config.initializationVector);
    if (id.length !== 16 || ![8,16].includes(iv.length))
      throw new DOMException("Unsupported MP4 key ID or IV size","NotSupportedError");
    const pairs = [];
    let remaining = size;
    for (const entry of config.subsampleLayout ?? []) {
      const clear = integer(entry.clearBytes), encrypted = integer(entry.cypherBytes ?? entry.cipherBytes);
      if (clear < 0 || clear > 65535 || encrypted < 0 || clear + encrypted > remaining)
        throw TypeError("Invalid subsample size");
      remaining -= clear + encrypted;
      pairs.push([clear,encrypted]);
      if (iv.length + 2 + pairs.length*6 > 255)
        throw new DOMException("Sample auxiliary data too large","NotSupportedError");
    }
    if (pairs.length && remaining) throw TypeError("Incomplete subsamples");
    return [Array.from(id),Array.from(iv),pairs];
  }
  function define(kind,name) {
    const Type = class {
      constructor(init) {
        const {type,data,transfer=[]} = init;
        if (type !== "key" && type !== "delta") throw TypeError("Invalid chunk type");
        const timestamp = integer(init.timestamp);
        const duration = init.duration === undefined ? null : integer(init.duration);
        if (duration < 0) throw TypeError("Negative duration");
        const buffers = Array.from(transfer);
        if (new Set(buffers).size !== buffers.length || buffers.some(b=>bytes.fixed(b).detached))
          throw new DOMException("Invalid transfer","DataCloneError");
        const payload = bytes(data).slice();
        const cenc = protection(init.decryptConfig,payload.length);
        for (const buffer of buffers) buffer.transfer(0);
        values.set(this,{kind,type,timestamp,duration,payload,cenc});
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
    let size = 0, encrypted;
    const records = list.map(chunk=>{
      const value = values.get(chunk);
      if (!value || value.kind !== kind || !value.duration) throw TypeError("Invalid encoded chunk");
      if (value.timestamp < 0 || value.duration > 0xffffffff)
        throw new DOMException("Chunk time out of range","NotSupportedError");
      encrypted ??= value.cenc !== null;
      if (encrypted !== (value.cenc !== null)) throw TypeError("Mixed encryption schemes");
      size += value.payload.length;
      if (size > 16*1024*1024) throw new QuotaExceededError("Append too large");
      return [value.type === "key",value.timestamp,value.duration,value.payload.toBase64(),value.cenc];
    });
    return {size,records,encrypted};
  }
  function config(input) {
    // Preserve the core MSE DOMString overload for null.
    if (input === null || typeof input === "string") return null;
    const {audioConfig:audio,videoConfig:video} = input;
    if ((audio === undefined) === (video === undefined)) throw TypeError("Expected one decoder configuration");
    const options = audio ?? video;
    if (typeof options?.codec !== "string" || !options.codec.trim()) throw TypeError("Missing codec");
    const codec = options.codec.toLowerCase();
    const vp9 = /^vp09\.00\.(\d{2})\.08$/.exec(codec);
    const channels = audio?.numberOfChannels;
    const unsupported = () => new DOMException("Unsupported decoder configuration","NotSupportedError");
    if (audio && (!(audio.sampleRate > 0) || !(channels > 0))) throw TypeError("Invalid audio config");
    if (options.encryptionScheme != null && options.encryptionScheme !== "cenc") throw unsupported();
    const header = options.description;
    let description = null;
    if (header != null) {
      const view = bytes(header);
      // Version 1 OpusHead has at most eight channel mapping entries.
      if (!audio || view.length > 29) throw unsupported();
      description = Array.from(view);
    }
    if (audio) {
      if (codec !== "opus" || audio.sampleRate !== 48000 || !Number.isInteger(channels) ||
          channels > 8 || (description ? !supportsOpusHeader(channels,description) : channels > 2))
        throw unsupported();
    } else if (!vp9) throw unsupported();
    const kind = audio ? "audio" : "video";
    let dimensions = null;
    if (video && (video.codedWidth !== undefined || video.codedHeight !== undefined)) {
      dimensions = [integer(video.codedWidth),integer(video.codedHeight)];
      if (dimensions.some(n=>n<1 || n>65535)) throw TypeError("Invalid coded dimensions");
    }
    const parameter = [audio ? channels : Number(vp9[1]),dimensions,description];
    return {kind,parameter,encrypted:options.encryptionScheme === "cenc",mime:kind+'/mp4; codecs="'+codec+'"'};
  }
  return {batch,config};
};
