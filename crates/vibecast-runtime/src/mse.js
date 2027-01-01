// One attached media element per receiver. Native storage outlives the URL.
globalThis.__installMediaSource = (canDisplayType, load) => {
  const lookup = __objectURL, open = __openMedia, append = __appendMedia, end = __endMedia;
  for (const key of ["__objectURL","__openMedia","__appendMedia","__endMedia"]) delete globalThis[key];
  const fire = (target,type) => target.dispatchEvent({type,target});
  const ranges = range => ({
    length:range ? 1 : 0,
    start(i) { if (!range || i!==0) throw RangeError(); return range[0]; },
    end(i) { if (!range || i!==0) throw RangeError(); return range[1]; },
  });
  let active;
  function start(source) {
    if (!source.requested || source.sent || !source.sourceBuffers.length ||
        source.sourceBuffers.some(b => !b.buffered.length)) return;
    source.sent = true;
    load(source.element,source.id);
  }
  class SourceBuffer extends EventTarget {
    #generation = 0;
    updating = false;
    buffered = ranges(null);
    mode = "segments";
    timestampOffset = 0;
    appendWindowStart = 0;
    appendWindowEnd = Infinity;
    constructor(source,kind) {
      super();
      this.source = source;
      this.kind = kind;
    }
    abort() {
      if (this.source.readyState !== "open") throw Error("InvalidStateError");
      append(this.source.id,this.kind,null);
      this.#generation++;
      if (this.updating) {
        this.updating = false;
        fire(this,"abort");
        fire(this,"updateend");
      }
    }
    appendBuffer(data) {
      if (this.updating || this.source.readyState !== "open") throw Error("InvalidStateError");
      if (this.mode !== "segments" || this.timestampOffset !== 0 ||
          this.appendWindowStart !== 0 || this.appendWindowEnd !== Infinity)
        throw Error("NotSupportedError");
      if (!(data instanceof ArrayBuffer || ArrayBuffer.isView(data))) throw TypeError();
      if (data.byteLength > 16*1024*1024) throw Error("QuotaExceededError");
      const bytes = data instanceof ArrayBuffer ? new Uint8Array(data) :
        new Uint8Array(data.buffer,data.byteOffset,data.byteLength);
      const encoded = bytes.toBase64(), generation = this.#generation;
      this.updating = true;
      Promise.resolve().then(() => {
        if (generation !== this.#generation) return;
        fire(this,"updatestart");
        if (generation !== this.#generation) return;
        const range = append(this.source.id,this.kind,encoded);
        this.updating = false;
        if (range?.length) {
          this.buffered = ranges(range);
          const tracks = this.source.sourceBuffers;
          if (tracks.every(b => b.buffered.length)) {
            const a = Math.max(...tracks.map(b => b.buffered.start(0)));
            const b = Math.min(...tracks.map(b => b.buffered.end(0)));
            this.source.element.buffered = ranges(b>a ? [a,b] : null);
          }
          start(this.source);
        }
        fire(this,range ? "update" : "error");
        fire(this,"updateend");
      });
    }
  }
  class MediaSource extends EventTarget {
    static isTypeSupported(type) {
      return typeof type === "string" && /^(video\/mp4\s*;\s*codecs\s*=\s*"?avc1(\.[\da-f]{6})?"?|audio\/mp4\s*;\s*codecs\s*=\s*"?mp4a\.40\.2"?)$/i.test(type.trim()) && canDisplayType(type);
    }
    readyState = "closed";
    sourceBuffers = [];
    activeSourceBuffers = this.sourceBuffers;
    duration = NaN;
    addSourceBuffer(type) {
      if (this.readyState !== "open") throw Error("InvalidStateError");
      if (!MediaSource.isTypeSupported(type)) throw Error("NotSupportedError");
      const kind = type.split("/")[0].toLowerCase();
      if (this.sent || this.sourceBuffers.some(b => b.kind === kind)) throw Error("QuotaExceededError");
      const buffer = new SourceBuffer(this,kind);
      this.sourceBuffers.push(buffer);
      return buffer;
    }
    endOfStream(error) {
      if (error || this.readyState !== "open" || this.sourceBuffers.some(b=>b.updating) ||
          !end(this.id,false)) throw Error("InvalidStateError");
      this.readyState = "ended";
      this.duration = Math.max(...this.sourceBuffers.map(b => b.buffered.end(0)));
      fire(this,"sourceended");
    }
  }
  const proto = HTMLMediaElement.prototype;
  const set = proto.setAttribute, remove = proto.removeAttribute;
  function attach(el) {
    const source = lookup(el.src);
    if (active?.element === el || source instanceof MediaSource) {
      if (active) {
        const old = active;
        active = undefined;
        if (old.readyState === "open") for (const buffer of old.sourceBuffers) buffer.abort();
        old.sourceBuffers.length = 0;
        end(old.id,true);
        old.readyState = "closed";
        fire(old,"sourceclose");
      }
      if (!(source instanceof MediaSource)) return;
      active = source;
      source.id = open();
      source.element = el;
      el.currentSrc = el.src;
      source.requested = el.autoplay || el.hasAttribute("autoplay");
      source.sent = false;
      Promise.resolve().then(() => {
        if (active !== source) return;
        source.readyState = "open";
        fire(source,"sourceopen");
      });
    }
  }
  proto.setAttribute = function(key,value) {
    set.call(this,key,value);
    if (key === "src") attach(this);
  };
  proto.removeAttribute = function(key) {
    remove.call(this,key);
    if (key === "src") attach(this);
  };
  Object.assign(globalThis,{MediaSource,SourceBuffer});
  return el => {
    if (active?.element !== el || active.sent) return false;
    active.requested = true;
    el.paused = false;
    start(active);
    return true;
  };
};
