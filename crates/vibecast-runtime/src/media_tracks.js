// The current fMP4 engine exposes at most one track of each kind per element.
// A SourceBuffer and its media element share track objects, but not lists.
globalThis.__installMediaTracks = (SourceBuffer, changed) => {
  const info = __mediaTrackInfo, select = __selectMediaTrack;
  delete globalThis.__mediaTrackInfo;
  delete globalThis.__selectMediaTrack;
  const owner = Symbol(), active = Symbol();
  const notify = (target,type,track) => Promise.resolve().then(() =>
    target.dispatchEvent({type,target,track}));
  class Track {
    constructor(buffer,id,language) {
      this[owner] = buffer;
      this[active] = true;
      this.id = id;
      this.language = language;
      this.kind = "main";
      this.label = "";
    }

  }
  function toggle(track,kind,value) {
    if (track[active] === value) return;
    track[active] = value;
    const buffer = track.sourceBuffer;
    if (!buffer) return;
    select(buffer.source.id,kind,value);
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
    get length() { return this[0] ? 1 : 0; }
    getTrackById(id) { return this[0]?.id === String(id) ? this[0] : null; }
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
    for (const kind of ["audio","video"]) {
      if (buffer.kind !== kind && buffer.kind !== "mux") continue;
      const Type = kind === "audio" ? AudioTrack : VideoTrack;
      const details = info(buffer.source.id,kind);
      if (!details) continue;
      const track = new Type(buffer,...details);
      const key = kind+"Tracks";
      for (const list of [buffer[key],buffer.source.element[key]]) {
        list[0] = track;
        notify(list,"addtrack",track);
      }
    }
  }
  function remove(buffer) {
    for (const key of ["audioTracks","videoTracks"]) {
      const track = buffer[key][0];
      if (!track) continue;
      track[owner] = null;
      const elementList = buffer.source.element[key];
      for (const list of [buffer[key],elementList]) {
        delete list[0];
        notify(list,"removetrack",track);
      }
      if (track[active]) notify(elementList,"change");
    }
  }
  return {add,remove};
};
