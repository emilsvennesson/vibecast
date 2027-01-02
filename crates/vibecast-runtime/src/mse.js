// Object URL revocation does not detach an already attached source.
globalThis.__installMediaSource = (handles, scheduleMedia, canDisplayType, position, load, durationChanged, stop) => {
  const lookup = __objectURL, open = __openMedia, append = __appendMedia, end = __endMedia;
  const timing = __mediaTiming, changeType = __changeMediaType;
  const makeRoom = __makeMediaRoom, reset = __resetMedia;
  const dimensions = __videoDimensions;
  delete globalThis.__videoDimensions;
  const durationBounds = __durationBounds;
  delete globalThis.__durationBounds;
  const removeTrack = __removeTrack, removeMedia = __removeMedia, mediaRanges = __mediaRanges;
  for (const key of ["__changeMediaType","__mediaTiming","__removeTrack","__removeMedia","__mediaRanges","__resetMedia","__makeMediaRoom","__objectURL","__openMedia","__appendMedia","__endMedia"]) delete globalThis[key];
  const dispatch = __fireEvent, ranges = __timeRanges;
  delete globalThis.__fireEvent;
  delete globalThis.__timeRanges;
  const fire = (target,type) => dispatch(target,new Event(type));
  const invalidState = () => new DOMException("Invalid media state","InvalidStateError");
  const queue = (target,type) => Promise.resolve().then(()=>fire(target,type));
  // Web IDL exposes enumerable members on prototypes and non-enumerable
  // interface objects on the window. Handler slots belong to each instance.
  function expose(Type,events=[]) {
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
  }
  const internal = Symbol(), items = Symbol();
  class SourceBufferList extends EventTarget {
    constructor(key = null) {
      super();
      if (key !== internal) throw TypeError("Illegal constructor");
      this[items] = [];
    }
    get length() { return this[items].length; }
    get [Symbol.toStringTag]() { return "SourceBufferList"; }
    [Symbol.iterator]() { return Array.prototype.values.call(this); }
  }
  function changeList(list,index,count,...buffers) {
    const previous = list.length;
    list[items].splice(index,count,...buffers);
    for (let i = previous; i < list.length; i++) {
      Object.defineProperty(list,i,{configurable:true,enumerable:true,get:()=>list[items][i]});
    }
    for (let i = list.length; i < previous; i++) delete list[i];
    queue(list,buffers.length ? "addsourcebuffer" : "removesourcebuffer");
  }
  const last = r => r.end(r.length-1);
  const attached = new WeakMap();
  const sizes = new WeakMap();
  const queuedSeeks = new WeakSet();
  const awaitingSeek = new WeakSet();
  const endSeeks = new WeakMap();
  Object.defineProperties(HTMLVideoElement.prototype, {
    videoWidth: {get() { return sizes.get(this)?.[0] ?? 0; }},
    videoHeight: {get() { return sizes.get(this)?.[1] ?? 0; }},
  });
  function resize(el) {
    const source = attached.get(el);
    if (!source || !(el instanceof HTMLVideoElement) || !el.readyState) return;
    const size = dimensions(source.id,el.currentTime) ?? [0,0];
    if (size[0] === el.videoWidth && size[1] === el.videoHeight) return;
    sizes.set(el,size);
    queue(el,"resize");
  }
  let pending = 0;
  // A segment timestamp expressed in whole microseconds may fall just
  // before the exact start on a track's integer clock.
  function seekTarget(el) {
    for (let i = 0; i < el.buffered.length; i++) {
      const start = el.buffered.start(i);
      if (start > el.currentTime && start - el.currentTime <= 1e-6) return start;
    }
    return el.currentTime;
  }
  function coversPosition(el,index) {
    const start = el.buffered.start(index);
    // MSE presentation start time allows short initial track skew without
    // changing the reported ranges. Never skip a gap between ranges.
    return el.currentTime < el.buffered.end(index) &&
      (start - el.currentTime <= 1e-6 || (index === 0 && start <= 1));
  }
  function bufferedAtPlayhead(el) {
    for (let i = 0; i < el.buffered.length; i++) {
      if (coversPosition(el,i)) return true;
    }
    return false;
  }
  // At an open end a new append can start with one track before the
  // other. Allow the same startup skew as the initial load, but only
  // when one track covers the entire interval to the first common frame.
  function nextCommonPosition(source) {
    const {buffered,currentTime} = source.element;
    for (let i = 0; i < buffered.length; i++) {
      const next = buffered.start(i);
      if (next <= currentTime) continue;
      if (next - currentTime > 1) break;
      for (const kind of ["audio","video"]) {
        const track = mediaRanges(source.id,kind);
        for (let j = 0; j < track.length; j += 2)
          if (track[j] <= currentTime && track[j+1] > next) return next;
      }
      break;
    }
    return currentTime;
  }
  function updateReadiness(source) {
    const el = source.element;
    if (!el.readyState || el.error) return;
    if (!bufferedAtPlayhead(el)) {
      if (el.seeking || !source.sent) el.readyState = HTMLMediaElement.HAVE_METADATA;
      return;
    }
    if (!source.loadedData) {
      source.loadedData = true;
      queue(el,"loadeddata");
    }
    if (el.readyState < HTMLMediaElement.HAVE_FUTURE_DATA) {
      el.readyState = HTMLMediaElement.HAVE_FUTURE_DATA;
      queue(el,"canplay");
    }
    // A paused element may never load a player. Once a load is requested,
    // the player confirms the seek with its first position report.
    if (el.seeking && !source.sent && !source.requested) {
      el.seeking = false;
      queue(el,"timeupdate");
      queue(el,"seeked");
    }
  }
  function start(source) {
    const el = source.element;
    if (el.error || !source.requested || source.sent || queuedSeeks.has(el) || !el.buffered.length ||
        ![...source.sourceBuffers].every(initialized)) return;
    if ((el.seeking || source.refill != null) && !bufferedAtPlayhead(el)) return;
    if (el.seeking) el._time = seekTarget(el);
    source.sent = true;
    load(el,source.id,source.duration,source.refill);
    source.refill = null;
  }
  const liveRange = Symbol(), state = Symbol();
  function updateSeekable(source) {
    const el = source.element;
    const {duration,buffered} = el;
    const live = source[liveRange];
    if (duration !== Infinity) {
      el.seekable = ranges(Number.isNaN(duration) ? [] : [0,duration]);
    } else if (!buffered.length) {
      el.seekable = ranges(live);
    } else {
      el.seekable = ranges(live
        ? [Math.min(live[0],buffered.start(0)),Math.max(live[1],last(buffered))]
        : [0,last(buffered)]);
    }
  }
  function setDuration(source, duration) {
    const el = source.element;
    const changed = !Object.is(el.duration,duration);
    el.duration = duration;
    updateSeekable(source);
    if (changed) {
      if (source.sent && Number.isFinite(duration)) durationChanged(el,duration);
      queue(el,"durationchange");
    }
  }
  function updateRanges(source, finalDuration) {
    resize(source.element);
    const tracks = [...source.sourceBuffers];
    for (const b of tracks) {
      const previous = b[snapshot];
      b[snapshot] = ranges(mediaRanges(source.id,b.kind));
      managed.changed(b,previous,b[snapshot]);
    }
    const active = source.activeSourceBuffers;
    // A muxed buffer contributes its full range while either track is active.
    source.element.buffered = active.length > 1 ? ranges(mediaRanges(source.id,""))
      : active[0]?.buffered ?? ranges();
    if (finalDuration != null) {
      setDuration(source,finalDuration);
    } else if (source.element.buffered.length || !Number.isNaN(source.duration)) {
      const duration = Number.isNaN(source.duration) ? Infinity : source.duration;
      setDuration(source,duration === Infinity ? duration : Math.max(duration,durationBounds(source.id)[1]));
    }
    // A seek at the open end waits for another append or endOfStream.
    // The final sample can end earlier than the declared movie duration.
    const el = source.element, send = endSeeks.get(el);
    if (send && finalDuration == null && !bufferedAtPlayhead(el))
      el._time = nextCommonPosition(source);
    if (send && (finalDuration != null || bufferedAtPlayhead(el))) {
      el._time = Math.min(el.currentTime,source.duration);
      endSeeks.set(el,null);
      send(el.currentTime);
    }
    managed.monitor(source);
  }
  const cancel = Symbol(), snapshot = Symbol();
  class SourceBuffer extends EventTarget {
    #removing = false;
    #pending = 0;
    #generation = 0;
    #updating = false;
    get updating() { return this.#updating; }
    [snapshot] = ranges();
    get [Symbol.toStringTag]() { return "SourceBuffer"; }
    get buffered() {
      if (![...this.source.sourceBuffers].includes(this)) throw invalidState();
      return this[snapshot];
    }
    #mode = "segments";
    #offset = 0;
    get mode() { return this.#mode; }
    set mode(value) {
      if (!(#mode in this)) throw TypeError();
      const mode = `${value}`;
      if (mode === "segments" && (this.#input === "adts" || this.#input === "mp3")) throw TypeError();
      if (mode !== "segments" && mode !== "sequence") return;
      this.#check();
      this.#reopen();
      if (timing(this.source.id,this.kind,mode === "sequence",null) == null) throw invalidState();
      this.#mode = mode;
    }
    get timestampOffset() { return this.#offset; }
    set timestampOffset(value) {
      const offset = +value;
      if (!Number.isFinite(offset)) throw TypeError();
      this.#check();
      this.#reopen();
      if (timing(this.source.id,this.kind,null,offset) == null) throw invalidState();
      this.#offset = offset;
    }
    #start = 0;
    #end = Infinity;
    get appendWindowStart() { return this.#start; }
    set appendWindowStart(value) {
      const start = +value;
      if (!Number.isFinite(start)) throw TypeError();
      this.#check();
      if (start < 0 || start >= this.#end) throw TypeError();
      this.#start = start;
    }
    get appendWindowEnd() { return this.#end; }
    set appendWindowEnd(value) {
      const end = +value;
      this.#check();
      if (!(end > this.#start)) throw TypeError();
      this.#end = end;
    }
    #input;
    constructor(key = null,source,kind,type) {
      super();
      if (key !== internal) throw TypeError("Illegal constructor");
      this.source = source;
      this.kind = kind;
      this.#setInput(type);
    }
    #setInput(type) {
      const mime = type.trim().toLowerCase();
      this.#input = mime === "audio/aac" ? "adts" : mime === "audio/mpeg" ? "mp3" : webmCodec(type);
      if (this.#input === "adts" || this.#input === "mp3") {
        timing(this.source.id,this.kind,true,null);
        this.#mode = "sequence";
      }
    }
    changeType(type) {
      if (!arguments.length) throw TypeError();
      type = `${type}`;
      if (!type) throw TypeError();
      this.#check();
      // Bare video/mp4 accepts either one video track or a multiplexed
      // initialization. Preserve the existing buffer and its timeline.
      const next = bufferKind(type);
      const videoOnly = this.kind === "mux" && this.videoTracks.length && !this.audioTracks.length;
      const compatible = (videoOnly && next === "video") ||
        (this.kind === "video" && next === "mux" && type.trim().toLowerCase() === "video/mp4");
      if (next !== this.kind && !compatible)
        throw new DOMException("Unsupported media configuration","NotSupportedError");
      this.#reopen();
      changeType(this.source.id,this.kind);
      this.#setInput(type);
    }
    abort() {
      if (this.source.readyState !== "open" || this.#removing || ![...this.source.sourceBuffers].includes(this)) throw invalidState();
      this[cancel]();
      this.#start = 0;
      this.#end = Infinity;
    }
    [cancel]() {
      this.#removing = false;
      append(this.source.id,this.kind,null,0,Infinity,null);
      this.#generation++;
      pending -= this.#pending;
      this.#pending = 0;
      if (this.updating) {
        this.#updating = false;
        queue(this,"abort");
        queue(this,"updateend");
      }
    }
    #check() {
      if (this.updating || ![...this.source.sourceBuffers].includes(this)) throw invalidState();
    }
    remove(start,end) {
      this.#check();
      const source = this.source;
      start = Number(start);
      end = Number(end);
      if (!Number.isFinite(start) || start < 0 || !(start <= source.duration) || !(end > start))
        throw TypeError();
      this.#removing = true;
      this.#update(()=>removeMedia(source.id,this.kind,start,end));
    }
    appendBuffer(data) {
      this.#check();
      if (this.source.element.error) throw invalidState();
      if (!(data instanceof ArrayBuffer || ArrayBuffer.isView(data))) throw TypeError();
      const source = this.source;
      const incoming = pending + data.byteLength;
      const evicted = data.byteLength <= 16*1024*1024 ? makeRoom(source.id,incoming,position(source.element)) : null;
      if (evicted == null) {
        throw new QuotaExceededError("Insufficient space for media");
      }
      if (evicted) updateRanges(source);
      // Detached BufferSources contribute zero bytes. Constructing a view
      // over a detached buffer would throw before the update can run.
      const bytes = !data.byteLength ? new Uint8Array() :
        data instanceof ArrayBuffer ? new Uint8Array(data) :
        new Uint8Array(data.buffer,data.byteOffset,data.byteLength);
      const encoded = bytes.toBase64();
      this.#pending = bytes.byteLength;
      pending += bytes.byteLength;
      this.#update(()=>{
        const duration = append(source.id,this.kind,encoded,this.#start,this.#end,this.#input);
        if (this.#mode === "sequence") this.#offset = timing(source.id,this.kind,null,null);
        if (duration != null && !Number.isNaN(duration) && !initialized(this)) {
          if (Number.isNaN(source.duration)) setDuration(source,duration);
          tracks.add(this);
          updateActive(this);
          if ([...source.sourceBuffers].every(initialized) && source.element.readyState === HTMLMediaElement.HAVE_NOTHING) {
            source.element.readyState = HTMLMediaElement.HAVE_METADATA;
            queue(source.element,"loadedmetadata");
          }
        }
        return duration != null;
      });
    }
    #reopen() {
      if (this.source.readyState === "ended") {
        this.source[state] = "open";
        this.source.element.networkState = HTMLMediaElement.NETWORK_LOADING;
        queue(this.source,"sourceopen");
      }
    }
    #update(action) {
      const source = this.source, generation = this.#generation;
      this.#reopen();
      this.#updating = true;
      // Let timers and network callbacks run between successive appends.
      // A synchronous abort cancels the work, not the queued event.
      queue(this,"updatestart");
      scheduleMedia(() => {
        if (generation !== this.#generation) return;
        const ok = action();
        const appendFailed = !ok && !this.#removing;
        this.#removing = false;
        pending -= this.#pending;
        this.#pending = 0;
        this.#updating = false;
        if (ok) {
          updateRanges(this.source);
          updateReadiness(this.source);
          start(this.source);
        }
        if (appendFailed) {
          append(source.id,this.kind,null,0,Infinity,null);
          queue(this,"error");
          queue(this,"updateend");
          fail(source,"decode");
          return;
        }
        queue(this,ok ? "update" : "error");
        queue(this,"updateend");
      });
    }
  }
  const initialized = b => b.audioTracks.length || b.videoTracks.length;
  function updateActive(buffer) {
    const active = buffer.source.activeSourceBuffers;
    const index = [...active].indexOf(buffer);
    if ([...buffer.audioTracks].some(t=>t.enabled) || buffer.videoTracks[0]?.selected) {
      if (index >= 0) return;
      const order = [...buffer.source.sourceBuffers];
      const before = [...active].filter(b=>order.indexOf(b)<order.indexOf(buffer)).length;
      changeList(active,before,0,buffer);
    } else if (index >= 0) {
      changeList(active,index,1);
    }
  }
  const tracks = __installMediaTracks(SourceBuffer,buffer => {
    updateActive(buffer);
    updateRanges(buffer.source);
    start(buffer.source);
  });
  delete globalThis.__installMediaTracks;
  function webmCodec(type, allowUnspecified = true) {
    const mime = type.trim().toLowerCase();
    const match = /^(video|audio)\/webm(?:\s*;\s*codecs\s*=\s*(?:"([^"]+)"|([\w.]+))((?:\s*;\s*[\w-]+\s*=\s*(?:"[^"]*"|[\w.]+))*))?$/.exec(mime);
    if (!match || /;\s*codecs\s*=/.test(match[4] ?? "")) return null;
    const tokens = match[2] ?? match[3];
    if (!tokens && !allowUnspecified) return null;
    const requested = tokens ? tokens.split(",").map(c=>c.trim()) : [];
    const video = tokens ? requested.some(c=>/^vp[89]$/.test(c)) : match[1] === "video";
    const audio = tokens ? requested.some(c=>c === "opus" || c === "vorbis") : !video;
    if ((video && match[1] !== "video") ||
        (tokens && requested.length !== Number(video) + Number(audio))) return null;
    // Allow implicit switches only within the chosen track set and player capabilities.
    const supported = [];
    if (video) supported.push(...["vp8","vp9"].filter(c=>canDisplayType("video/webm",c)));
    if (audio) supported.push(...["opus","vorbis"].filter(c=>canDisplayType("audio/webm",c)));
    if (!supported.length || !requested.every(c=>supported.includes(c))) return null;
    return supported.join(",");
  }
  function bufferKind(type, allowUnspecified = true) {
    if (typeof type !== "string") return;
    const mime = type.trim().toLowerCase();
    const webm = webmCodec(type, allowUnspecified);
    if (webm) return !webm.startsWith("vp") ? "audio" : /opus|vorbis/.test(webm) ? "mux" : "video";
    if (mime === "audio/mpeg") return canDisplayType(mime,"mp3") ? "audio" : undefined;
    if (mime === "audio/aac") return canDisplayType(mime,"aac") ? "audio" : undefined;
    if (mime === "audio/mp4") return canDisplayType(mime,"mp4a.40.2") ? "audio" : undefined;
    if (mime === "video/mp4") {
      if (!canDisplayType(mime,"avc1")) return;
      return canDisplayType(mime,"mp4a.40.2") ? "mux" : "video";
    }
    const match = /^(video|audio)\/mp4\s*;\s*codecs\s*=\s*(?:"([^"]+)"|([\w.]+))$/.exec(mime);
    if (!match || !canDisplayType(type.trim())) return;
    const codecs = (match[2] ?? match[3]).split(",").map(c=>c.trim());
    const audio = codecs.filter(c=>["mp4a.40.2","mp4a.40.5","mp4a.67","mp4a.69","mp4a.6b","opus","flac"].includes(c)).length;
    const video = codecs.some(c=>/^avc1(\.[\da-f]{6})?$/.test(c) ||
      /^vp0[89]\.0[0-3]\.\d{2}\.(08|10|12)(?:(?:\.\d{2}){4}\.0[01])?$/.test(c));
    if (codecs.length > 2 || codecs.length !== audio + Number(video)) return;
    if (match[1] === "audio" && audio === 2) return "mux";
    if (match[1] === "video" && video) return audio ? "mux" : "video";
    if (audio === 1 && !video) return "audio";
  }
  class MediaSource extends EventTarget {
    static isTypeSupported(type) {
      if (!arguments.length) throw TypeError();
      return !!bufferKind(type, false);
    }
    static get canConstructInDedicatedWorker() { return true; }
    [state] = "closed";
    get readyState() {
      if (!(this instanceof MediaSource)) throw TypeError();
      return this[state];
    }
    get [Symbol.toStringTag]() { return "MediaSource"; }
    #buffers = new SourceBufferList(internal);
    #active = new SourceBufferList(internal);
    get sourceBuffers() { return this.#buffers; }
    get activeSourceBuffers() { return this.#active; }
    setLiveSeekableRange(start,end) {
      if (!(#buffers in this)) throw TypeError();
      start = +start;
      end = +end;
      if (!Number.isFinite(start) || !Number.isFinite(end)) throw TypeError();
      if (this.readyState !== "open") throw invalidState();
      if (start < 0 || start > end) throw TypeError();
      this[liveRange] = [start,end];
      updateSeekable(this);
    }
    clearLiveSeekableRange() {
      if (!(#buffers in this)) throw TypeError();
      if (this.readyState !== "open") throw invalidState();
      this[liveRange] = undefined;
      updateSeekable(this);
    }
    get duration() {
      return this.readyState === "closed" ? NaN : this.element.duration;
    }
    set duration(value) {
      value = +value;
      if (!(value >= 0)) throw TypeError();
      if (this.readyState !== "open" || [...this.sourceBuffers].some(b => b.updating)) throw invalidState();
      if (value === this.duration) return;
      const [start,end] = durationBounds(this.id);
      if (value < start) throw invalidState();
      setDuration(this,Math.max(value,end));
      if (this.element.currentTime > this.duration) this.element.currentTime = this.duration;
    }
    addSourceBuffer(type) {
      if (!(#buffers in this)) throw TypeError();
      if (!arguments.length || type === "") throw TypeError();
      const kind = bufferKind(type);
      if (!kind) throw new DOMException("Unsupported media configuration","NotSupportedError");
      if (this.sent || [...this.sourceBuffers].some(b => kind === "mux" || b.kind === "mux" || b.kind === kind)) throw new QuotaExceededError("Cannot add another track");
      if (this.readyState !== "open") throw invalidState();
      const BufferType = this instanceof managed.ManagedMediaSource ? managed.ManagedSourceBuffer : SourceBuffer;
      const buffer = new BufferType(internal,this,kind,type);
      changeList(this.sourceBuffers,this.sourceBuffers.length,0,buffer);
      return buffer;
    }
    removeSourceBuffer(buffer) {
      if (!(#buffers in this)) throw TypeError();
      if (!(buffer instanceof SourceBuffer)) throw TypeError();
      const index = [...this.sourceBuffers].indexOf(buffer);
      if (index < 0) throw new DOMException("Buffer is not attached","NotFoundError");
      buffer[cancel]();
      tracks.remove(buffer);
      removeTrack(this.id,buffer.kind);
      const active = [...this.activeSourceBuffers].indexOf(buffer);
      if (active >= 0) changeList(this.activeSourceBuffers,active,1);
      changeList(this.sourceBuffers,index,1);
      updateRanges(this);
    }
    endOfStream(error = undefined) {
      if (!(#buffers in this)) throw TypeError();
      if (error !== undefined) {
        error = `${error}`;
        if (error !== "decode" && error !== "network") throw TypeError();
      }
      if (this.readyState !== "open" || [...this.sourceBuffers].some(b=>b.updating))
        throw invalidState();
      if (error) return fail(this,error);
      const duration = end(this.id,false);
      if (duration == null) throw invalidState();
      this[state] = "ended";
      queue(this,"sourceended");
      updateRanges(this,duration);
      const el = this.element, buffered = el.buffered;
      el.networkState = HTMLMediaElement.NETWORK_IDLE;
      // Only a continuous tail from the playhead can play through to the end.
      if (buffered.length && coversPosition(el,buffered.length-1) && last(buffered) >= duration &&
          el.readyState < HTMLMediaElement.HAVE_ENOUGH_DATA) {
        const previous = el.readyState;
        el.readyState = HTMLMediaElement.HAVE_ENOUGH_DATA;
        if (!this.loadedData) {
          this.loadedData = true;
          queue(el,"loadeddata");
        }
        if (previous < HTMLMediaElement.HAVE_FUTURE_DATA) queue(el,"canplay");
        queue(el,"canplaythrough");
      }
    }
  }
  const managed = __installManaged(MediaSource,SourceBuffer,ranges,dispatch,coversPosition,expose);
  delete globalThis.__installManaged;
  const proto = HTMLMediaElement.prototype;
  const set = proto.setAttribute, remove = proto.removeAttribute;
  const pendingPlay = new WeakMap();
  function finishPlay(el, error) {
    const pending = pendingPlay.get(el);
    if (!pending) return;
    pendingPlay.delete(el);
    if (error) pending.reject(new DOMException("Playback interrupted",error));
    else pending.resolve();
  }
  function pause(el) {
    const source = attached.get(el);
    if (!source) return;
    if (!source.sent && source.refill == null) source.requested = false;
    finishPlay(el,"AbortError");
  }
  function fail(source,error) {
    const el = source.element;
    if (el.error) return;
    source[state] = "ended";
    queue(source,"sourceended");
    const unsupported = el.readyState === HTMLMediaElement.HAVE_NOTHING;
    el.networkState = unsupported ? HTMLMediaElement.NETWORK_NO_SOURCE : HTMLMediaElement.NETWORK_IDLE;
    el.error = new MediaError(unsupported ? MediaError.MEDIA_ERR_SRC_NOT_SUPPORTED :
      error === "network" ? MediaError.MEDIA_ERR_NETWORK : MediaError.MEDIA_ERR_DECODE);
    el.paused = true;
    finishPlay(el,unsupported ? "NotSupportedError" : "AbortError");
    managed.monitor(source);
    if (source.sent) stop(el);
    queue(el,"error");
    if (unsupported) Promise.resolve().then(() => {
      if (attached.get(el) === source && el.error) detach(el);
    });
  }
  function detach(el) {
    const old = attached.get(el);
    if (old) {
      finishPlay(el,"AbortError");
      attached.delete(el);
      old.resource?.owner.active.delete(old.resource);
      awaitingSeek.delete(el);
      endSeeks.delete(el);
      el.seeking = false;
      sizes.delete(el);
      old[state] = "closed";
      managed.monitor(old);
      for (const buffer of old.sourceBuffers) {
        buffer[cancel]();
        tracks.remove(buffer);
      }
      changeList(old.activeSourceBuffers,0,old.activeSourceBuffers.length);
      changeList(old.sourceBuffers,0,old.sourceBuffers.length);
      end(old.id,true);
      old.element = null;
      el.readyState = 0;
      el.duration = NaN;
      el.buffered = el.seekable = ranges();
      Promise.resolve().then(()=>fire(old,"sourceclose"));
    }
  }
  const providers = new WeakMap();
  Object.defineProperty(proto,"srcObject",{
    configurable:true,enumerable:true,
    get() { return providers.get(this)?.handle ?? null; },
    set(handle) {
      const entry = handles.get(handle);
      if (handle != null && !entry) throw TypeError();
      if (entry) entry.assigned = true;
      if (attached.has(this)) stop(this);
      if (entry) providers.set(this,{handle,resource:entry.resource});
      else providers.delete(this);
      attach(this);
    },
  });
  function attach(el) {
    const provider = providers.get(el);
    const url = provider ? "" : el.src;
    const source = provider ? provider.resource?.source : lookup(url);
    detach(el);
    el.error = null;
    el.networkState = HTMLMediaElement.NETWORK_EMPTY;
    if (provider && (!source || provider.resource.owner.closed || provider.resource.used || source.element)) {
      el.networkState = HTMLMediaElement.NETWORK_NO_SOURCE;
      Promise.resolve().then(()=>{
        if (providers.get(el) !== provider) return;
        el.networkState = HTMLMediaElement.NETWORK_LOADING;
        fire(el,"loadstart");
        scheduleMedia(()=>{
          if (providers.get(el) !== provider) return;
          el.networkState = HTMLMediaElement.NETWORK_NO_SOURCE;
          el.error = new MediaError(MediaError.MEDIA_ERR_SRC_NOT_SUPPORTED);
          fire(el,"error");
        });
      });
      return;
    }
    if ((!source && url.startsWith("blob:")) || (source instanceof MediaSource && source.element)) {
      const error = new MediaError(MediaError.MEDIA_ERR_SRC_NOT_SUPPORTED);
      el.error = error;
      el.networkState = HTMLMediaElement.NETWORK_NO_SOURCE;
      Promise.resolve().then(() => {
        if (el.error === error) fire(el,"error");
      });
      return;
    }
    if (!(source instanceof MediaSource)) return;
    const id = open();
    if (!id) throw new QuotaExceededError("Too many attached sources");
    if (provider) {
      source.resource = provider.resource;
      source.resource.owner.active.add(source.resource);
    }
    attached.set(el, source);
    source.id = id;
    source.element = el;
    el.networkState = HTMLMediaElement.NETWORK_NO_SOURCE;
    el.readyState = 0;
    el.duration = NaN;
    el.buffered = el.seekable = ranges();
    el.currentSrc = url;
    source.loadedData = false;
    source.requested = el.autoplay || el.hasAttribute("autoplay");
    source.sent = false;
    source.refill = null;
    Promise.resolve().then(() => {
      if (attached.get(el) !== source || source.id !== id) return;
      el.networkState = HTMLMediaElement.NETWORK_LOADING;
      if (provider) {
        provider.resource.used = true;
        fire(el,"loadstart");
        if (attached.get(el) !== source || source.id !== id) return;
      }
      source[state] = "open";
      fire(source,"sourceopen");
      managed.monitor(source);
    });
  }
  proto.setAttribute = function(key,value) {
    set.call(this,key,value);
    if (key === "src" && !providers.has(this)) attach(this);
  };
  proto.removeAttribute = function(key) {
    remove.call(this,key);
    if (key === "src" && !providers.has(this)) attach(this);
  };
  expose(MediaSource,["sourceopen","sourceended","sourceclose"]);
  for (const key of ["isTypeSupported","canConstructInDedicatedWorker"])
    Object.defineProperty(MediaSource,key,{enumerable:true});
  expose(SourceBuffer,["updatestart","update","updateend","abort","error"]);
  expose(SourceBufferList,["addsourcebuffer","removesourcebuffer"]);
  // currentTime changes synchronously. Coalesce writes from the same
  // task before asking the player to seek.
  function requestSeek(el, send) {
    const source = attached.get(el);
    if (!source || !el.readyState || el.ended || (source.sent && !send)) return false;
    endSeeks.delete(el);
    if (el.currentTime > source.duration) el._time = source.duration;
    el.seeking = true;
    if (!queuedSeeks.has(el)) {
      queuedSeeks.add(el);
      Promise.resolve().then(() => {
        queuedSeeks.delete(el);
        if (attached.get(el) !== source) return;
        if (!source.sent) {
          fire(el,"seeking");
          managed.monitor(source);
          if (attached.get(el) !== source) return;
          updateReadiness(source);
          start(source);
          return;
        }
        // A short initial track skew must not trigger an out-of-buffer refill.
        const first = el.buffered.length ? el.buffered.start(0) : 0;
        awaitingSeek.add(el);
        // The last audio and video frames can have different ends. Let
        // the application seal the source before deciding to refill a gap.
        if (el.currentTime === source.duration && source.readyState === "open") {
          endSeeks.set(el,send);
          fire(el,"seeking");
          managed.monitor(source);
          return;
        }
        const target = seekTarget(el);
        send(first <= 1 ? Math.max(first,target) : target);
      });
    }
    return true;
  }
  function seek(el, time, refill) {
    const active = attached.get(el);
    if (!active) return;
    awaitingSeek.delete(el);
    el._time = time;
    if (refill == null) resize(el);
    el.seeking = true;
    if (refill != null) {
      const reopen = active.readyState === "ended";
      active[state] = "open";
      el.networkState = HTMLMediaElement.NETWORK_LOADING;
      active.sent = false;
      active.refill = refill;
      el.readyState = 1;
      for (const buffer of active.sourceBuffers) {
        if (buffer.updating) buffer[cancel]();
        managed.changed(buffer,buffer[snapshot],ranges());
        buffer[snapshot] = ranges();
      }
      el.buffered = ranges();
      updateSeekable(active);
      if (!reset(active.id)) throw invalidState();
      if (reopen) fire(active,"sourceopen");
    }
    managed.monitor(active);
    if (!endSeeks.delete(el)) fire(el,"seeking");
    if (refill != null && !el.paused) fire(el,"waiting");
  }
  function play(el, resume) {
    const active = attached.get(el);
    if (!active) return false;
    if (el.ended) {
      // The player released its load, but the MediaSource still owns the data.
      active.sent = false;
      if (el.currentTime >= el.duration) el.currentTime = 0;
      el.ended = false;
    }
    if (active.sent) return false;
    active.requested = true;
    const paused = el.paused;
    el.paused = false;
    if (paused) queue(el,"play");
    if (paused && active.refill != null) resume();
    if (!bufferedAtPlayhead(el)) {
      if (paused) queue(el,"waiting");
      if (!pendingPlay.has(el)) {
        const pending = {};
        pending.promise = new Promise((resolve,reject) => Object.assign(pending,{resolve,reject}));
        pendingPlay.set(el,pending);
      }
      return pendingPlay.get(el).promise;
    }
    start(active);
    return true;
  }
  function reload(el) {
    if (!attached.has(el)) return;
    stop(el);
    attach(el);
  }
  const monitor = el => managed.monitor(attached.get(el));
  function release(resource) {
    const el = resource.source.element;
    if (!el) return;
    stop(el);
    el.error = new MediaError(MediaError.MEDIA_ERR_SRC_NOT_SUPPORTED);
    finishPlay(el,"NotSupportedError");
    detach(el);
    queue(el,"error");
  }
  return {play,pause,finishPlay,requestSeek,awaitingSeek,seek,resize,reload,monitor,release};
};
