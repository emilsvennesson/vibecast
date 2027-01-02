// Script-created text tracks belong to the media element. They can carry
// timed metadata without a SourceBuffer or a subtitle renderer.
globalThis.__installTextTracks = (expose,enqueue,dispatch) => {
  const internal = Symbol(), refresh = Symbol(), owner = new WeakMap();
  const elements = new WeakMap();
  const queue = (target,type,track) => enqueue(()=>{
    const event = new Event(type);
    if (track) event.track = track;
    dispatch(target,event);
  });
  const timestamp = value => {
    const n = +value;
    if (!Number.isFinite(n)) throw TypeError();
    return n;
  };
  class TextTrackCue extends EventTarget {
    #start;
    #end;
    constructor(key=null,start,end) {
      super();
      if (key !== internal) throw TypeError("Illegal constructor");
      this.#start = timestamp(start);
      this.#end = +end;
      this.pauseOnExit = false;
      this.id = "";
    }
    get track() { return owner.get(this) ?? null; }
    get startTime() { return this.#start; }
    set startTime(value) {
      this.#start = timestamp(value);
      this.track?.[refresh](true);
    }
    get endTime() { return this.#end; }
    set endTime(value) {
      this.#end = +value;
      this.track?.[refresh](true);
    }
  }
  class VTTCue extends TextTrackCue {
    constructor(start,end,text) {
      if (arguments.length < 3) throw TypeError();
      super(internal,start,end);
      this.text = String(text);
    }
  }
  const replace = Symbol();
  class TextTrackCueList {
    #length = 0;
    constructor(key=null) {
      if (key !== internal) throw TypeError("Illegal constructor");
    }
    get length() { return this.#length; }
    getCueById(id) { return [...this].find(c=>c.id === String(id)) ?? null; }
    [Symbol.iterator]() { return Array.prototype.values.call(this); }
    [replace](cues) {
      for (let i=cues.length; i<this.#length; ++i) delete this[i];
      for (const [i,cue] of cues.entries())
        Object.defineProperty(this,i,{value:cue,configurable:true,enumerable:true});
      this.#length = cues.length;
    }
  }
  class TextTrack extends EventTarget {
    #element;
    #mode = "hidden";
    #all = new TextTrackCueList(internal);
    #active = new TextTrackCueList(internal);
    constructor(key=null,element,kind,label,language) {
      super();
      if (key !== internal) throw TypeError("Illegal constructor");
      this.#element = element;
      Object.defineProperties(this,{
        kind:{value:kind},label:{value:label},language:{value:language},
        id:{value:""},inBandMetadataTrackDispatchType:{value:""},
      });
    }
    get sourceBuffer() {
      if (!(#element in this)) throw TypeError();
      return null;
    }
    get mode() { return this.#mode; }
    set mode(value) {
      if (this.#mode === value || !["disabled","hidden","showing"].includes(value)) return;
      this.#mode = value;
      queue(this.#element.textTracks,"change");
      this[refresh]();
    }
    get cues() { return this.#mode === "disabled" ? null : this.#all; }
    get activeCues() { return this.#mode === "disabled" ? null : this.#active; }
    addCue(cue) {
      if (!(cue instanceof TextTrackCue)) throw TypeError();
      if (cue.track === this) return;
      cue.track?.removeCue(cue);
      owner.set(cue,this);
      this.#all[replace]([...this.#all,cue]);
      this[refresh](true);
    }
    removeCue(cue) {
      if (!(cue instanceof TextTrackCue)) throw TypeError();
      if (cue.track !== this) throw new DOMException("Cue not on track","NotFoundError");
      owner.delete(cue);
      this.#all[replace]([...this.#all].filter(c=>c !== cue));
      this[refresh]();
    }
    [refresh](sort=false) {
      if (sort) this.#all[replace]([...this.#all].sort((a,b)=>a.startTime-b.startTime || b.endTime-a.endTime));
      const time = this.#element.currentTime;
      const next = this.#mode === "disabled" ? [] :
        [...this.#all].filter(c=>c.startTime <= time && time < c.endTime);
      const old = [...this.#active];
      if (old.length === next.length && old.every((cue,i)=>cue === next[i])) return;
      this.#active[replace](next);
      for (const cue of old) if (!next.includes(cue)) queue(cue,"exit");
      for (const cue of next) if (!old.includes(cue)) queue(cue,"enter");
      queue(this,"cuechange");
    }
  }
  HTMLMediaElement.prototype.addTextTrack = function(kind,label="",language="") {
    kind = String(kind);
    if (!["subtitles","captions","descriptions","chapters","metadata"].includes(kind)) throw TypeError();
    const track = new TextTrack(internal,this,kind,String(label),String(language));
    const list = this.textTracks;
    Object.defineProperty(list,list.length,{value:track,enumerable:true});
    elements.set(this,list);
    queue(list,"addtrack",track);
    return track;
  };
  expose(TextTrack,["cuechange"]);
  expose(TextTrackCue,["enter","exit"]);
  expose(TextTrackCueList);
  expose(VTTCue);
  return el=>{
    const list = elements.get(el);
    if (list) for (const track of list) track[refresh]();
  };
};
