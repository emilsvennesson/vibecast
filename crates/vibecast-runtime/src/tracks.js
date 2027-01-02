// Track IDs belong to one queue item. Batch edits made by a receiver callback
// so a newly added caption can be selected in the same player command.
globalThis.__tracks = (getMedia, enqueue, emit, events) => {
  const internal = Symbol();
  let active = [], next = 1, sessionId, itemId, pending, last;
  class Track {
    constructor(trackId,type) { Object.assign(this,{trackId,type}); }
  }
  class TextTrackStyle {}
  function reset() {
    active = [];
    sessionId = itemId = pending = last = undefined;
    next = 1;
  }
  function edit() {
    if (!getMedia() || sessionId == null) throw Error("No active media");
    if (!pending) {
      pending = {mediaSessionId:sessionId,itemId,tracks:[]};
      enqueue({type:"tracks",data:pending});
    }
    return pending;
  }
  class Manager {
    constructor(key,type) {
      if (key !== internal) throw Error("Use PlayerManager");
      this.type = type;
    }
    getTracks() {
      return (getMedia()?.tracks ?? []).filter(t => t.type === this.type);
    }
    getTrackById(id) {
      if (!Number.isSafeInteger(id)) throw Error("Invalid track ID");
      return this.getTracks().find(t => t.trackId === id) ?? null;
    }
    getTracksByLanguage(language) {
      if (typeof language !== "string" || !language.trim()) throw Error("Invalid language");
      // Mirror cast-media's language matching, preserving order within each group.
      const base = tag => tag.match(/^(.+)-(?:[a-z]{2}|[0-9]{3})$/)?.[1];
      const wanted = language.toLowerCase(), regionless = base(wanted);
      const tracks = [], fallback = [];
      for (const track of this.getTracks()) {
        const tag = track.language?.toLowerCase();
        if (!tag) continue;
        if (tag === wanted) tracks.push(track);
        else if (tag === regionless || base(tag) === wanted) fallback.push(track);
      }
      tracks.push(...fallback);
      if (!tracks.length) throw Error("Language unavailable");
      return tracks;
    }
    setActiveByLanguage(language) {
      this.select([this.getTracksByLanguage(language)[0].trackId]);
    }
    select(ids) {
      if (!Array.isArray(ids) || ids.length > 1 || ids.some(id => !this.getTrackById(id)))
        throw Error("Invalid selection");
      const change = edit();
      const own = new Set(this.getTracks().map(t => t.trackId));
      active = active.filter(id => !own.has(id)).concat(ids);
      change.activeTrackIds = active;
    }
  }
  class AudioTracksManager extends Manager {
    constructor(key) { super(key,"AUDIO"); }
    getActiveTrack() { return this.getTracks().find(t => active.includes(t.trackId)) ?? null; }
    getActiveId() { return this.getActiveTrack()?.trackId ?? null; }
    setActiveById(id) { this.select([id]); }
  }
  class TextTracksManager extends Manager {
    constructor(key) { super(key,"TEXT"); }
    getTrackById(id) {
      const track = super.getTrackById(id);
      if (!track) throw Error("Text track unavailable");
      return track;
    }
    getActiveTracks() { return this.getTracks().filter(t => active.includes(t.trackId)); }
    getActiveIds() { return this.getActiveTracks().map(t => t.trackId); }
    setActiveByIds(ids) { this.select(ids); }
    getTextTracksStyle() { return getMedia()?.textTrackStyle; }
    setTextTrackStyle(style) {
      if (!style || typeof style !== "object" || Array.isArray(style)) throw Error("Invalid style");
      edit().textTrackStyle = style;
      getMedia().textTrackStyle = style;
    }
    createTrack() {
      if (sessionId == null || !getMedia()) throw Error("No active media");
      while (getMedia().tracks?.some(t => t.trackId === next)) next++;
      return new Track(next++,"TEXT");
    }
    addTracks(tracks) {
      if (!Array.isArray(tracks) || !tracks.length) throw Error("Missing tracks");
      const ids = new Set(getMedia()?.tracks?.map(t => t.trackId));
      for (const t of tracks) {
        if (t?.type !== "TEXT" || !Number.isSafeInteger(t.trackId) || ids.has(t.trackId) ||
            typeof t.trackContentId !== "string" || !/^https?:\/\//i.test(t.trackContentId))
          throw Error("Invalid text track");
        ids.add(t.trackId);
      }
      edit().tracks.push(...tracks);
      (getMedia().tracks ??= []).push(...tracks);
    }
  }
  async function status(entry, loading) {
    const media = getMedia();
    if (!media || entry.playerState === "IDLE" || entry.breakStatus) return;
    sessionId = entry.mediaSessionId;
    itemId = entry.currentItemId;
    active = entry.activeTrackIds?.slice() ?? active;
    if (!entry.media) return;
    const tracks = entry.media.tracks ?? [];
    const key = JSON.stringify(tracks);
    const changed = last != null && key !== last;
    last = key;
    media.tracks = tracks.map(t => {
      const track = Object.assign(new Track(t.trackId,t.type),t);
      if (t.type === "TEXT") track.isInband = !t.trackContentId;
      return track;
    });
    if (entry.media.textTrackStyle) media.textTrackStyle = entry.media.textTrackStyle;
    if (!loading && changed) await emit(new events.TracksChangedEvent());
  }
  return {AudioTracksManager,TextTracksManager,Track,TextTrackStyle,
    audio:new AudioTracksManager(internal),text:new TextTracksManager(internal),
    begin:()=>{ pending = undefined; },reset,status};
};
