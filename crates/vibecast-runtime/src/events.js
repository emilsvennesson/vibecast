// CAF player events are separate from system events and HTML media events.
globalThis.__playerEvents = (() => {
  const values = names => Object.freeze(Object.fromEntries(names.map(name => [name,name])));
  class Event {
    constructor(type) { this.type = type; }
  }
  class LiveStatusEvent extends Event {
    constructor(type, liveSeekableRange) {
      super(type);
      this.liveSeekableRange = liveSeekableRange;
    }
  }
  class TracksChangedEvent extends Event {
    constructor() { super("TRACKS_CHANGED"); }
  }
  class MediaElementEvent extends Event {
    constructor(type, currentMediaTime) { super(type); this.currentMediaTime = currentMediaTime; }
  }
  class BreaksEvent extends MediaElementEvent {
    constructor(type, time, index, total, whenSkippable, endedReason, breakClipId, breakId) {
      super(type,time);
      Object.assign(this,{index,total,whenSkippable,endedReason,breakClipId,breakId});
    }
  }
  class MediaPauseEvent extends MediaElementEvent {
    constructor(time, ended) { super("PAUSE",time); this.ended = ended; }
  }
  class MediaFinishedEvent extends MediaElementEvent {
    constructor(time, reason) { super("MEDIA_FINISHED",time); this.endedReason = reason; }
  }
  class BufferingEvent extends Event {
    constructor(isBuffering) { super("BUFFERING"); this.isBuffering = isBuffering; }
  }
  class MediaStatusEvent extends Event {
    constructor(mediaStatus) { super("MEDIA_STATUS"); this.mediaStatus = mediaStatus; }
  }
  class RequestEvent extends Event {
    constructor(type, requestData, senderId) {
      super(type);
      Object.assign(this,{requestData,senderId});
    }
  }
  class LoadEvent extends Event {
    constructor(type, media) { super(type); this.media = media; }
  }
  class MediaInformationChangedEvent extends LoadEvent {
    constructor(media) { super("MEDIA_INFORMATION_CHANGED",media); }
  }
  const EventType = values([
      "ABORT", "ALL", "BITRATE_CHANGED", "BREAK_CLIP_ENDED",
      "BREAK_CLIP_LOADING", "BREAK_CLIP_STARTED", "BREAK_ENDED", "BREAK_STARTED",
      "BUFFERING", "CACHE_HIT", "CACHE_INSERTED", "CACHE_LOADED",
      "CAN_PLAY", "CAN_PLAY_THROUGH", "CLIP_ENDED", "CLIP_STARTED",
      "CUSTOM_STATE", "DURATION_CHANGE", "EMPTIED", "EMSG",
      "ENDED", "ERROR", "ID3", "LIVE_ENDED",
      "LIVE_IS_MOVING_WINDOW_CHANGED", "LOADED_DATA", "LOADED_METADATA", "LOAD_START",
      "MEDIA_FINISHED", "MEDIA_INFORMATION_CHANGED", "MEDIA_STATUS", "PAUSE",
      "PLAY", "PLAYER_LOADING", "PLAYER_LOAD_COMPLETE", "PLAYER_PRELOADING",
      "PLAYER_PRELOADING_CANCELLED", "PLAYING", "PROGRESS", "RATE_CHANGE",
      "REQUEST_CUSTOM_COMMAND", "REQUEST_DISPLAY_STATUS", "REQUEST_EDIT_AUDIO_TRACKS", "REQUEST_EDIT_TRACKS_INFO",
      "REQUEST_FOCUS_STATE", "REQUEST_GET_STATUS", "REQUEST_LOAD", "REQUEST_LOAD_BY_ENTITY",
      "REQUEST_PAUSE", "REQUEST_PLAY", "REQUEST_PLAYBACK_RATE_CHANGE", "REQUEST_PLAY_AGAIN",
      "REQUEST_PRECACHE", "REQUEST_PRELOAD", "REQUEST_QUEUE_GET_ITEMS", "REQUEST_QUEUE_GET_ITEM_IDS",
      "REQUEST_QUEUE_GET_ITEM_RANGE", "REQUEST_QUEUE_INSERT", "REQUEST_QUEUE_LOAD", "REQUEST_QUEUE_REMOVE",
      "REQUEST_QUEUE_REORDER", "REQUEST_QUEUE_UPDATE", "REQUEST_SEEK", "REQUEST_SET_CREDENTIALS",
      "REQUEST_SKIP_AD", "REQUEST_STOP", "REQUEST_STORE_SESSION", "REQUEST_RESUME_SESSION",
      "REQUEST_USER_ACTION", "REQUEST_VOLUME_CHANGE",
      "SEEKED", "SEEKING", "SEGMENT_DOWNLOADED", "SESSION_DATA",
      "STALLED", "SUSPEND", "TIMED_METADATA_CHANGED", "TIMED_METADATA_ENTER",
      "TIMED_METADATA_EXIT", "TIME_DRIFTED", "TIME_UPDATE", "TRACKS_CHANGED",
      "WAITING",
    ]);
  const EndedReason = values([
      "BREAK_INTERRUPTED", "BREAK_RESOLVED", "BREAK_SWITCH", "END_OF_STREAM",
      "ERROR", "INTERRUPTED", "LOAD_CANCELLED", "LOAD_INTERRUPTED",
      "PRELOAD_INTERRUPTED", "SENDER_STOPPED", "SKIPPED", "STOPPED",
    ]);
  const category = {
    CORE: Object.freeze([
      "BREAK_CLIP_ENDED", "BREAK_CLIP_LOADING", "BREAK_CLIP_STARTED", "BREAK_ENDED",
      "BREAK_STARTED", "BUFFERING", "CUSTOM_STATE", "ERROR",
      "LIVE_ENDED", "LIVE_IS_MOVING_WINDOW_CHANGED", "MEDIA_FINISHED", "MEDIA_INFORMATION_CHANGED",
      "MEDIA_STATUS", "PAUSE", "PLAYER_LOADING", "PLAYER_LOAD_COMPLETE",
      "PLAYER_PRELOADING", "PLAYER_PRELOADING_CANCELLED", "PLAYING", "RATE_CHANGE",
      "REQUEST_CUSTOM_COMMAND", "REQUEST_DISPLAY_STATUS", "REQUEST_EDIT_AUDIO_TRACKS", "REQUEST_EDIT_TRACKS_INFO",
      "REQUEST_FOCUS_STATE", "REQUEST_LOAD", "REQUEST_LOAD_BY_ENTITY", "REQUEST_PAUSE",
      "REQUEST_PLAY", "REQUEST_PLAYBACK_RATE_CHANGE", "REQUEST_PLAY_AGAIN", "REQUEST_QUEUE_GET_ITEMS",
      "REQUEST_QUEUE_GET_ITEM_IDS", "REQUEST_QUEUE_GET_ITEM_RANGE", "REQUEST_QUEUE_INSERT", "REQUEST_QUEUE_LOAD",
      "REQUEST_QUEUE_REMOVE", "REQUEST_QUEUE_REORDER", "REQUEST_QUEUE_UPDATE", "REQUEST_RESUME_SESSION",
      "REQUEST_SEEK", "REQUEST_SET_CREDENTIALS", "REQUEST_SKIP_AD", "REQUEST_STOP",
      "REQUEST_STORE_SESSION", "REQUEST_USER_ACTION", "REQUEST_VOLUME_CHANGE", "SEEKED",
      "SEEKING", "TRACKS_CHANGED", "SESSION_DATA",
    ]),
    DEBUG: Object.freeze([
      "ABORT", "BITRATE_CHANGED", "CACHE_HIT", "CACHE_INSERTED",
      "CACHE_LOADED", "CAN_PLAY", "CAN_PLAY_THROUGH", "CLIP_ENDED",
      "CLIP_STARTED", "DURATION_CHANGE", "EMPTIED", "EMSG",
      "ENDED", "ID3", "INBAND_TRACK_ADDED", "LOADED_DATA",
      "LOADED_METADATA", "LOAD_START", "PLAY", "STALLED",
      "TIMED_METADATA_CHANGED", "TIMED_METADATA_ENTER", "TIMED_METADATA_EXIT", "WAITING",
    ]),
    FINE: Object.freeze([
      "PROGRESS", "SEGMENT_DOWNLOADED", "SUSPEND", "TIME_UPDATE",
    ]),
    REQUEST: Object.freeze([
      "REQUEST_CUSTOM_COMMAND", "REQUEST_DISPLAY_STATUS", "REQUEST_EDIT_AUDIO_TRACKS", "REQUEST_EDIT_TRACKS_INFO",
      "REQUEST_FOCUS_STATE", "REQUEST_LOAD_BY_ENTITY", "REQUEST_LOAD", "REQUEST_PAUSE",
      "REQUEST_PLAYBACK_RATE_CHANGE", "REQUEST_PLAY_AGAIN", "REQUEST_PLAY", "REQUEST_QUEUE_GET_ITEMS",
      "REQUEST_QUEUE_GET_ITEM_IDS", "REQUEST_QUEUE_GET_ITEM_RANGE", "REQUEST_QUEUE_INSERT", "REQUEST_QUEUE_LOAD",
      "REQUEST_QUEUE_REMOVE", "REQUEST_QUEUE_REORDER", "REQUEST_QUEUE_UPDATE", "REQUEST_RESUME_SESSION",
      "REQUEST_SEEK", "REQUEST_SET_CREDENTIALS", "REQUEST_SKIP_AD", "REQUEST_STOP",
      "REQUEST_STORE_SESSION", "REQUEST_USER_ACTION", "REQUEST_VOLUME_CHANGE",
    ]),
  };
  return {ErrorSeverity:Object.freeze({UNKNOWN:0, RECOVERABLE:1, CRITICAL:2}),
    EventType, EndedReason, category, Event, LiveStatusEvent, TracksChangedEvent, BreaksEvent, RequestEvent, MediaStatusEvent, MediaElementEvent, MediaPauseEvent,
    MediaFinishedEvent, BufferingEvent, LoadEvent, MediaInformationChangedEvent};
})();
