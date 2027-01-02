// A SourceBuffer and its media element share track objects, but not lists.
globalThis.__installMediaTracks = (SourceBuffer, changed) => {
  const audioSlots = __audioSlots;
  delete globalThis.__audioSlots;
  const info = __mediaTrackInfo, select = __selectMediaTrack;
  delete globalThis.__mediaTrackInfo;
  delete globalThis.__selectMediaTrack;
  const owner = Symbol(), active = Symbol(), slot = Symbol();
  const notify = (target,type,track) => Promise.resolve().then(() =>
    target.dispatchEvent({type,target,track}));
  class Track {
    constructor(buffer,key,id,language,enabled) {
      this[owner] = buffer;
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
    const buffer = track.sourceBuffer;
    if (!buffer) return;
    select(buffer.source.id,track[slot],value);
    changed(buffer);
    const key = kind+"Tracks";
    notify(buffer[key],"change");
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
  for (const Type of [AudioTrack,VideoTrack]) {
    const slot = {get sourceBuffer() {
      if (!(this instanceof Type)) throw TypeError();
      return this[owner];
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
        track[owner] = null;
        for (const list of [buffer[key],elementList]) {
          delete list[i];
          notify(list,"removetrack",track);
        }
      }
      if (removed.some(track=>track[active])) notify(elementList,"change");
    }
  }
  function* selected(element) {
    for (const track of element.audioTracks) if (track.enabled) yield track[slot];
    for (const track of element.videoTracks) if (track.selected) yield track[slot];
  }
  return {add,remove,selected,maxAudio:audioSlots.length};
};
