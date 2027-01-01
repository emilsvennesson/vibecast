// One attached media element per receiver. Native storage outlives the URL.
globalThis.__installMediaSource = (canDisplayType, position, load, durationChanged) => {
  const lookup = __objectURL, open = __openMedia, append = __appendMedia, end = __endMedia;
  const makeRoom = __makeMediaRoom, reset = __resetMedia;
  for (const key of ["__resetMedia","__makeMediaRoom","__objectURL","__openMedia","__appendMedia","__endMedia"]) delete globalThis[key];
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
    const el = source.element;
    if (source.refill != null && (!el.buffered.length ||
        el.buffered.start(0) > el.currentTime || el.buffered.end(0) <= el.currentTime)) return;
    source.sent = true;
    load(el,source.id,source.duration,source.refill);
    source.refill = null;
  }
  function setDuration(source, duration) {
    const el = source.element;
    const changed = !Object.is(el.duration,duration);
    el.duration = duration;
    const end = duration === Infinity && el.buffered.length ? el.buffered.end(0) : duration;
    el.seekable = ranges(Number.isFinite(end) ? [0,end] : null);
    if (changed) {
      if (source.sent && Number.isFinite(duration)) durationChanged(el,duration);
      fire(el,"durationchange");
    }
  }
  function updateRanges(source) {
    const tracks = source.sourceBuffers;
    if (tracks.every(b => b.buffered.length)) {
      const a = Math.max(...tracks.map(b => b.buffered.start(0)));
      const b = Math.min(...tracks.map(b => b.buffered.end(0)));
      source.element.buffered = ranges(b>a ? [a,b] : null);
      const duration = Number.isNaN(source.duration) ? Infinity : source.duration;
      setDuration(source,Math.max(duration,...tracks.map(t => t.buffered.end(0))));
    }
  }
  class SourceBuffer extends EventTarget {
    #pending = 0;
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
      this.#pending = 0;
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
      const source = this.source;
      const incoming = source.sourceBuffers.reduce((size,b) => size + b.#pending,data.byteLength);
      const starts = data.byteLength <= 16*1024*1024 && makeRoom(source.id,incoming,position(source.element));
      if (!starts) {
        const error = Error("Insufficient space for media");
        error.name = "QuotaExceededError";
        throw error;
      }
      if (starts.length) {
        for (const b of source.sourceBuffers) {
          if (b.buffered.length)
            b.buffered = ranges([starts[b.kind === "audio" ? 0 : 1], b.buffered.end(0)]);
        }
        updateRanges(source);
      }
      const bytes = data instanceof ArrayBuffer ? new Uint8Array(data) :
        new Uint8Array(data.buffer,data.byteOffset,data.byteLength);
      const encoded = bytes.toBase64(), generation = this.#generation;
      this.#pending = bytes.byteLength;
      this.updating = true;
      Promise.resolve().then(() => {
        if (generation !== this.#generation) return;
        fire(this,"updatestart");
        if (generation !== this.#generation) return;
        const range = append(this.source.id,this.kind,encoded);
        this.#pending = 0;
        this.updating = false;
        if (range?.length) {
          this.buffered = ranges(range);
          updateRanges(this.source);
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
    get duration() {
      return this.readyState === "closed" ? NaN : this.element.duration;
    }
    set duration(value) {
      if (typeof value !== "number" || !(value >= 0)) throw TypeError();
      if (this.readyState !== "open" || this.sourceBuffers.some(b => b.updating ||
          (b.buffered.length && b.buffered.end(0) > value))) throw Error("InvalidStateError");
      setDuration(this,value);
    }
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
      setDuration(this,Math.max(...this.sourceBuffers.map(b => b.buffered.end(0))));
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
        old.element.duration = NaN;
        old.element.buffered = old.element.seekable = ranges(null);
        fire(old,"sourceclose");
      }
      if (!(source instanceof MediaSource)) return;
      active = source;
      source.id = open();
      source.element = el;
      el.duration = NaN;
      el.buffered = el.seekable = ranges(null);
      el.currentSrc = el.src;
      source.requested = el.autoplay || el.hasAttribute("autoplay");
      source.sent = false;
      source.refill = null;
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
  function seek(el, time, refill) {
    if (!active || active.element !== el) return;
    el._time = time;
    el.seeking = true;
    if (refill != null) {
      const reopen = active.readyState === "ended";
      active.readyState = "open";
      active.sent = false;
      active.refill = refill;
      el.readyState = 1;
      for (const buffer of active.sourceBuffers) {
        if (buffer.updating) buffer.abort();
        buffer.buffered = ranges(null);
      }
      el.buffered = ranges(null);
      if (!reset(active.id)) throw Error("InvalidStateError");
      if (reopen) fire(active,"sourceopen");
    }
    fire(el,"seeking");
    if (refill != null && !el.paused) fire(el,"waiting");
  }
  function play(el) {
    if (active?.element !== el || active.sent) return false;
    active.requested = true;
    el.paused = false;
    start(active);
    return true;
  }
  return {play,seek};
};
