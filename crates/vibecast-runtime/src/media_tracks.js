// A SourceBuffer and its media element share track objects, but not lists.
globalThis.__installMediaTracks = (SourceBuffer, scheduleMedia, dispatch, expose, changed) => {
  const audioSlots = __audioSlots;
  delete globalThis.__audioSlots;
  const info = __mediaTrackInfo, select = __selectMediaTrack;
  delete globalThis.__mediaTrackInfo;
  delete globalThis.__selectMediaTrack;
  const owners = new WeakMap(), active = Symbol(), slot = Symbol();
  class TrackEvent extends Event {
    #track;
    constructor(type, init = {}) {
      if (!arguments.length || (init != null && typeof init !== "object" && typeof init !== "function"))
        throw TypeError();
      super(type,init);
      const track = init?.track ?? null;
      if (track !== null && !(track instanceof AudioTrack) &&
          !(track instanceof VideoTrack) && !(track instanceof TextTrack)) throw TypeError();
      this.#track = track;
    }
    get track() { return this.#track; }
  }
  const notify = (target,type,track) => Promise.resolve().then(() =>
    dispatch(target,track ? new TrackEvent(type,{track}) : new Event(type)));
  class Track {
    constructor(buffer,key,id,language,enabled) {
      owners.set(this,{buffer,enabled});
      this[slot] = key;
      this[active] = enabled;
      this.id = id;
      this.language = language;
      this.kind = enabled ? "main" : "alternative";
      this.label = "";
    }

  }
  function toggle(track,kind,value) {
    if (track[active] === value) return;
    track[active] = value;
    const owner = owners.get(track);
    if (!owner) return;
    const {buffer} = owner;
    const key = kind+"Tracks";
    // A worker receives track changes in order, even when the window
    // toggles a track twice before the next worker task.
    const apply = () => {
      if (!owners.has(track)) return;
      owner.enabled = value;
      select(buffer.source.id,track[slot],value);
      changed(buffer);
    };
    if (buffer.source.resource) scheduleMedia(apply);
    else {
      apply();
      notify(buffer[key],"change");
    }
    notify(buffer.source.element[key],"change");
  }
  class AudioTrack extends Track {
    get enabled() { return this[active]; }
    set enabled(value) { toggle(this,"audio",!!value); }
  }
  class VideoTrack extends Track {
    get selected() { return this[active]; }
    set selected(value) { toggle(this,"video",!!value); }
  }
  class TrackList extends EventTarget {
    get length() {
      let count = 0;
      while (Object.hasOwn(this,count)) count++;
      return count;
    }
    getTrackById(id) { return [...this].find(t=>t.id === String(id)) ?? null; }
    [Symbol.iterator]() { return Array.prototype.values.call(this); }
  }
  class AudioTrackList extends TrackList {}
  class TextTrackList extends TrackList {}
  class VideoTrackList extends TrackList {
    get selectedIndex() { return this[0]?.selected ? 0 : -1; }
  }
  Object.assign(globalThis,{AudioTrack,VideoTrack,AudioTrackList,VideoTrackList,TextTrackList});
  expose(TrackEvent);
  for (const Type of [AudioTrack,VideoTrack]) {
    const slot = {get sourceBuffer() {
      if (!(this instanceof Type)) throw TypeError();
      const buffer = owners.get(this)?.buffer;
      return buffer && !buffer.source.resource ? buffer : null;
    }};
    Object.defineProperty(Type.prototype,"sourceBuffer",Object.getOwnPropertyDescriptor(slot,"sourceBuffer"));
  }
  for (const [key,List] of [["audioTracks",AudioTrackList],["videoTracks",VideoTrackList],["textTracks",TextTrackList]]) {
    const lists = new WeakMap();
    for (const Type of [HTMLMediaElement,SourceBuffer]) {
      const slot = {get [key]() {
        if (!(this instanceof Type)) throw TypeError();
        if (!lists.has(this)) lists.set(this,new List());
        return lists.get(this);
      }};
      Object.defineProperty(Type.prototype,key,Object.getOwnPropertyDescriptor(slot,key));
    }
  }
  function add(buffer) {
    for (const name of [...audioSlots,"video"]) {
      const kind = name === "video" ? "video" : "audio";
      if (buffer.kind !== kind && buffer.kind !== "mux") continue;
      const Type = kind === "audio" ? AudioTrack : VideoTrack;
      const details = info(buffer.source.id,name);
      if (!details) continue;
      const key = kind+"Tracks";
      const track = new Type(buffer,name,...details,!buffer[key].length);
      for (const list of [buffer[key],buffer.source.element[key]]) {
        list[list.length] = track;
        notify(list,"addtrack",track);
      }
    }
  }
  function remove(buffer) {
    for (const key of ["audioTracks","videoTracks"]) {
      const removed = [...buffer[key]];
      const elementList = buffer.source.element[key];
      for (const [i,track] of removed.entries()) {
        owners.delete(track);
        for (const list of [buffer[key],elementList]) {
          delete list[i];
          notify(list,"removetrack",track);
        }
      }
      if (removed.some(track=>track[active])) notify(elementList,"change");
    }
  }
  function* selected(element) {
    for (const track of element.audioTracks) if (owners.get(track)?.enabled) yield track[slot];
    for (const track of element.videoTracks) if (owners.get(track)?.enabled) yield track[slot];
  }
  return {add,remove,selected,maxAudio:audioSlots.length};
};
