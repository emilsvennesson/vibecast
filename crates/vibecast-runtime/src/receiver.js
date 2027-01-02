// Media-only CAF subset. Playback and the clock belong to the registered player.
(() => {
  const timers = __timers;
  delete globalThis.__timers;
  const mediaTasks = [];
  const launches = new Map();
  const messaging = __installMessaging(fn => mediaTasks.push(fn),__fireEvent);
  delete globalThis.__installMessaging;
  const frames = __installFrames(fn=>mediaTasks.push(fn),messaging);
  delete globalThis.__installFrames;
  globalThis.__frameActive = frames.active;
  globalThis.__framePending = frames.pending;
  globalThis.__delay = () => {
    if (mediaTasks.length || launches.size) return 0;
    const due = [timers.deadline(),frames.deadline()].filter(t=>t!==null);
    return due.length ? Math.max(0,Math.min(...due)-Date.now()) : null;
  };
  globalThis.__runMediaTask = () => {
    const task = mediaTasks.shift();
    if (!task) return false;
    task();
    return true;
  };
  globalThis.__tick = () => {
    const pending = timers.run();
    frames.run();
    // Script loads are synchronous. Yield between workers so timers and
    // pending media messages can make progress during a burst of launches.
    const launch = launches.entries().next().value;
    if (launch && !provisionWorker()) {
      launches.delete(launch[0]);
      launch[1]();
    }
    return Promise.all(pending);
  };
  const noop = () => {};
  const singleton = instance => ({getInstance: () => instance});
  const names = new Proxy({}, {get: (_, key) => key});
  const values = keys => Object.freeze(Object.fromEntries(keys.split(" ").map(k => [k,k])));
  const keys = names => Object.freeze(Object.fromEntries(names.split(" ").map(k => [k.toUpperCase().replaceAll("-","_"),k])));
  class Listeners extends Map {
    add(types, fn) {
      if (typeof fn !== "function") throw TypeError("expected listener");
      for (const type of [].concat(types)) {
        if (!this.has(type)) this.set(type, new Set());
        this.get(type).add(fn);
      }
    }
    remove(types, fn) {
      for (const type of [].concat(types)) {
        const set = this.get(type);
        if (set?.delete(fn) && !set.size) this.delete(type);
      }
    }
    async fire(type, event, onError) {
      const set = this.get(type);
      if (!set) return;
      for (const fn of [...set]) {
        if (!set.has(fn)) continue;
        try { await fn(event); }
        catch (error) {
          if (!onError) throw error;
          await onError(error);
        }
      }
    }
  }
  class SystemEvent { constructor(type) { this.type = type; } }
  class ApplicationData {
    constructor() {
      this.iconUrl = this.id = this.launchingSenderId = this.name = this.sessionId = "";
      this.launchedFrom = "UNKNOWN";
      this.namespaces = [];
    }
  }
  class PlayerDataChangedEvent {
    constructor(type, field, value) { Object.assign(this,{type,field,value}); }
  }
  const bindings = new Set();
  const playerData = {};
  class PlayerDataBinder {
    constructor(target) {
      this.target = Object.assign(target,playerData);
      this.listeners = new Listeners();
      bindings.add(this);
    }
    addEventListener(type, listener) { this.listeners.add(type,listener); }
    removeEventListener(type, listener) { this.listeners.remove(type,listener); }
  }
  function bindField(type,field,value) {
    if (playerData[field] === value) return;
    playerData[field] = value;
    for (const {target,listeners} of [...bindings]) {
      target[field] = value;
      const event = new PlayerDataChangedEvent(type,field,value);
      void listeners.fire(type,event,noop);
      void listeners.fire("ANY_CHANGE",event,noop);
    }
  }
  class ReadyEvent extends SystemEvent {
    constructor(applicationData) {
      super("READY");
      this.data = applicationData;
    }
  }
  class ShutdownEvent extends SystemEvent {
    constructor() { super("SHUTDOWN"); }
  }
  class VisibilityChangedEvent extends SystemEvent {
    constructor(isVisible) {
      super("VISIBILITY_CHANGED");
      this.isVisible = isVisible;
    }
  }
  class StandbyChangedEvent extends SystemEvent {
    constructor(isStandby) {
      super("STANDBY_CHANGED");
      this.isStandby = isStandby;
    }
  }
  class SystemVolumeData {
    constructor() { this.level = 1; this.muted = false; }
  }
  class SystemVolumeChangedEvent extends SystemEvent {
    constructor(volume) {
      super("SYSTEM_VOLUME_CHANGED");
      this.data = volume;
    }
  }
  class Sender {
    constructor() {
      this.id = "";
      this.userAgent = "";
      this.largeMessageSupported = false;
    }
  }
  class SenderConnectedEvent extends SystemEvent {
    constructor(senderId, userAgent = "") {
      super("SENDER_CONNECTED");
      Object.assign(this, {senderId, userAgent});
    }
  }
  class SenderDisconnectedEvent extends SystemEvent {
    constructor(senderId, userAgent = "", reason = "UNKNOWN") {
      super("SENDER_DISCONNECTED");
      Object.assign(this, {senderId, userAgent, reason});
    }
  }
  class Message {
    constructor(type, senderId, data) { Object.assign(this, {type, senderId, data}); }
  }
  const messages = new Listeners(), listeners = new Listeners(), system = new Listeners();
  const interceptors = new Map();
  let ready = false, declared = {};
  let started = false, actions = [], state = {}, media = null;
  const enqueue = action => {
    if (actions.length >= 32) throw Error("action limit");
    actions.push(action);
  };
  const queue = globalThis.__queue;
  delete globalThis.__queue;
  queue.bind(enqueue);
  globalThis.__managesQueue = () => queue.enabled();
  const events = globalThis.__playerEvents;
  delete globalThis.__playerEvents;
  async function emit(event) {
    Object.assign(event, state);
    // A broken player listener must not interrupt playback or recursively report itself.
    const type = event.type;
    const failure = type === "ERROR" ? noop : error =>
      emit(new events.ErrorEvent(events.DetailedErrorCode.APP,error,undefined,undefined,type));
    await listeners.fire(type, event, failure);
    await listeners.fire("ALL", event, failure);
  }
  class VideoInformation {
    constructor(width,height,hdrType) {
      Object.assign(this,{width,height,hdrType});
    }
  }
  class LiveSeekableRange {
    constructor(start,end,isMovingWindow,isLiveDone) {
      Object.assign(this,{start,end,isMovingWindow,isLiveDone});
    }
  }
  let liveRange = null;
  const copyRange = () => liveRange && Object.assign(new LiveSeekableRange(),liveRange);
  const absoluteStart = () => media?.streamType === "LIVE" ? media.startAbsoluteTime ?? null : null;
  async function updateLiveRange(entry) {
    const previous = liveRange;
    liveRange = entry.liveSeekableRange ?? null;
    if (!liveRange) return;
    if (previous && previous.isMovingWindow !== liveRange.isMovingWindow)
      await emit(new events.LiveStatusEvent("LIVE_IS_MOVING_WINDOW_CHANGED",copyRange()));
    if (liveRange.isLiveDone && !previous?.isLiveDone)
      await emit(new events.LiveStatusEvent("LIVE_ENDED",copyRange()));
  }
  let loading = false;
  async function reportEvents(previous, previousMedia) {
    const {playerState:status, currentTime:time, idleReason} = state;
    const before = previous.playerState;
    const element = type => emit(new events.MediaElementEvent(type,time));
    if (before !== status) {
      if (before === "BUFFERING") await emit(new events.BufferingEvent(false));
      if (status === "BUFFERING") await emit(new events.BufferingEvent(true));
      if (loading && (status === "PLAYING" || status === "PAUSED")) {
        loading = false;
        await emit(new events.LoadEvent("PLAYER_LOAD_COMPLETE",media));
      }
      if (status === "PLAYING") {
        if (before === "PAUSED") await element("PLAY");
        await element("PLAYING");
      }
      if (status === "PAUSED") await emit(new events.MediaPauseEvent(time,false));
      if (status === "IDLE" && idleReason === "ERROR") {
        // The shared playback state carries no portable decoder error details.
        await emit(new events.ErrorEvent(events.DetailedErrorCode.MEDIA_UNKNOWN,
          undefined,undefined,events.ErrorSeverity.CRITICAL));
      }
      if (status === "IDLE" && previousMedia) {
        const reason = {FINISHED:"END_OF_STREAM", ERROR:"ERROR", INTERRUPTED:"INTERRUPTED"};
        if (idleReason === "FINISHED") await element("ENDED");
        await emit(new events.MediaFinishedEvent(time,reason[idleReason] ?? "STOPPED"));
        // An ended listener may have started a new load synchronously.
        if (media === previousMedia) {
          loading = false;
          tracks.reset(); liveRange = null;
          media = publicId = null;
          bindField("MEDIA_CHANGED","media",null);
        }
      }
    }
    if (state.duration != null && previous.duration !== state.duration)
      await element("DURATION_CHANGE");
    if (time !== previous.currentTime) await element("TIME_UPDATE");

  }
  let config = {}, defaults = {}, playbackInfoHandler, urlResolver, publicId;
  // Copy nested Shaka settings per load, retaining functions and native objects.
  function copySettings(value) {
    if (Array.isArray(value)) return value.map(copySettings);
    if (!value || typeof value !== "object" || Object.getPrototypeOf(value) !== Object.prototype)
      return value;
    return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, copySettings(v)]));
  }
  class NetworkRequestInfo {
    constructor() {
      Object.assign(this,{url:null, headers:{},content:null, timeoutInterval:null,
        withCredentials:false, shakaRequestContext:null, shakaRequestInfo:null});
    }
  }
  class NetworkResponseInfo { constructor() { this.headers = {}; } }
  let nextNetworkId = 1;
  const networks = new Map();
  let activeNetwork, prepared;
  function bindNetwork(options, speculative) {
    // A replacement may be resolving while the previous item is still playing.
    const id = nextNetworkId++;
    const hooks = {id, manifestRequest:typeof options.manifestRequestHandler === "function",
      manifestResponse:typeof options.manifestHandler === "function",
      segmentRequest:typeof options.segmentRequestHandler === "function",
      segmentResponse:typeof options.segmentHandler === "function",
      captionsRequest:typeof options.captionsRequestHandler === "function",
      licenseRequest:typeof options.licenseRequestHandler === "function",
      licenseResponse:typeof options.licenseHandler === "function"};
    for (const key of networks.keys()) {
      if (key !== activeNetwork) networks.delete(key);
    }
    networks.set(id, {...options});
    if (!speculative) activeNetwork = id;
    return Object.values(hooks).includes(true) ? hooks : undefined;
  }
  let binaryOutput;
  const lookupBlob = globalThis.__lookupBlob;
  delete globalThis.__lookupBlob;
  const pinned = Symbol();
  globalThis.__takeBinary = index => {
    const load = index == null ? result : actions[index].data;
    const bytes = load?.[pinned] ?? (index == null ? binaryOutput : undefined);
    if (load?.[pinned]) delete load[pinned];
    if (index == null) binaryOutput = undefined;
    if (bytes == null) return null;
    if (!(bytes instanceof Uint8Array) || bytes.byteLength > 16*1024*1024)
      throw TypeError("invalid binary response");
    return bytes;
  };
  async function network(event, bytes) {
    const options = networks.get(event.id);
    if (!options) throw Error("expired load");
    if (event.request) {
      const request = Object.assign(new NetworkRequestInfo(), event.request);
      if (bytes) request.content = bytes;
      await options[event.resource + "RequestHandler"](request);
      if (bytes) binaryOutput = request.content;
      return {url:request.url, headers:request.headers, timeoutInterval:request.timeoutInterval,
        withCredentials:request.withCredentials};
    }
    const response = Object.assign(new NetworkResponseInfo(), {headers:event.headers});
    if (bytes) {
      binaryOutput = await options[event.resource + "Handler"](bytes,response);
      return null;
    }
    const text = await options.manifestHandler(event.text, response);
    if (typeof text !== "string") throw TypeError("expected manifest text");
    return text;
  }
  class ErrorData {
    constructor(type) {
      this.type = type;
      this.requestId = 0;
      this.reason = this.detailedErrorCode = this.playerErrorCode = this.severity =
        this.customData = this.itemId = undefined;
    }
  }
  async function prepareLoad(data, intercept, preload) {
    config = {...defaults};
    if (config.shakaConfig) config.shakaConfig = copySettings(config.shakaConfig);
    if (intercept) data = await intercept(data);
    if (data instanceof ErrorData) return {receiverError:data};
    if (!data?.media) return {data};
    if (playbackInfoHandler) {
      const updated = await playbackInfoHandler(data, config);
      if (!updated) return {data:null};
      config = updated;
    }
    const url = urlResolver && await urlResolver(data);
    if (urlResolver && (typeof url !== "string" || !url)) throw Error("invalid media URL");
    const source = url ?? data.media.contentUrl ?? data.media.contentId;
    const blob = String(source).startsWith("blob:") ? lookupBlob(source) : null;
    if (blob && !blob.bytes.length) throw Error("empty media");
    if (preload) {
      await emit(new events.LoadEvent("PLAYER_PRELOADING",data.media));
      prepared = {id:preload.id, publicId:preload.contentId, media:data.media, config, network:nextNetworkId};
    } else {
      ads.reset(); tracks.reset(); liveRange = null;
      media = data.media;
      bindField("MEDIA_CHANGED","media",media);
      stats.begin();
      loading = true;
      await emit(new events.LoadEvent("PLAYER_LOADING",media));
    }
    // Keep the resolved URL out of getMediaInformation and Cast status.
    if (url) data = {...data, media:{...data.media, contentUrl:url}};
    if (blob) data = {...data, media:{...data.media, contentUrl:source,
      contentType:blob.type || data.media.contentType}};
    return {[pinned]:blob?.bytes, data, network:bindNetwork(config, preload), licenseUrl:config.licenseUrl, protectionSystem:config.protectionSystem};
  }
  const messageTypes = values([
    "CLOUD_STATUS CUSTOM_COMMAND DISPLAY_STATUS EDIT_AUDIO_TRACKS EDIT_TRACKS_INFO FOCUS_STATE",
    "GET_STATUS LOAD LOAD_BY_ENTITY MEDIA_STATUS PAUSE PLAY",
    "PLAY_AGAIN PRECACHE PRELOAD QUEUE_CHANGE QUEUE_GET_ITEMS QUEUE_GET_ITEM_IDS",
    "QUEUE_GET_ITEM_RANGE QUEUE_INSERT QUEUE_ITEMS QUEUE_ITEM_IDS QUEUE_LOAD QUEUE_NEXT",
    "QUEUE_PREV QUEUE_REMOVE QUEUE_REORDER QUEUE_SHUFFLE QUEUE_UPDATE RESUME_SESSION",
    "SEEK SESSION_STATE SET_CREDENTIALS SET_PLAYBACK_RATE SET_VOLUME SKIP_AD",
    "STOP STORE_SESSION USER_ACTION",
  ].join(" "));
  const Command = Object.freeze({
    PAUSE:1, SEEK:2, STREAM_VOLUME:4, STREAM_MUTE:8, ALL_BASIC_MEDIA:12303,
    QUEUE_NEXT:64, QUEUE_PREV:128, QUEUE_SHUFFLE:256, SKIP_AD:512,
    QUEUE_REPEAT_ALL:1024, QUEUE_REPEAT_ONE:2048, QUEUE_REPEAT:3072,
    EDIT_TRACKS:4096, PLAYBACK_RATE:8192, LIKE:16384, DISLIKE:32768,
    FOLLOW:65536, UNFOLLOW:131072, STREAM_TRANSFER:262144, LYRICS:524288,
  });
  const requestClass = type => class {
    constructor() { this.type = type; this.requestId = 0; }
  };
  const UserAction = values("LIKE DISLIKE FOLLOW UNFOLLOW FLAG SKIP_AD LYRICS");
  const UserActionContext = values("UNKNOWN_CONTEXT TRACK ALBUM ARTIST PLAYLIST EPISODE SERIES MOVIE CHANNEL TEAM PLAYER COACH");
  const actionCommands = Command.LIKE | Command.DISLIKE | Command.FOLLOW | Command.UNFOLLOW | Command.LYRICS;
  class UserActionState {
    constructor(userAction) { this.userAction = userAction; }
  }
  let supported = 0, available = null, configured = false, enforce = false;
  function currentCommands() {
    if (!started) return 0;
    if (available == null) return supported;
    // In the absence of app policy, the host also manages queue navigation.
    // User actions are implemented by the receiver, independently of decoder capabilities.
    const actions = interceptors.has("USER_ACTION") ? supported & actionCommands : 0;
    // The current break enables skip at its threshold, after the static mask is applied.
    return configured ? (available & (supported | Command.SKIP_AD)) | actions
      : available & ~Command.STREAM_TRANSFER;
  }
  function setCommands(mask, broadcast = true) {
    if (!Number.isInteger(mask) || mask < 0) throw TypeError("invalid command mask");
    const previous = currentCommands();
    supported = mask;
    configured = true;
    if (broadcast && previous !== currentCommands()) player.broadcastStatus();
  }
  function requiredCommands(data) {
    switch (data.type) {
      case "PAUSE": return Command.PAUSE;
      case "SEEK": return Command.SEEK;
      case "SET_PLAYBACK_RATE": return Command.PLAYBACK_RATE;
      case "EDIT_AUDIO_TRACKS": case "EDIT_TRACKS_INFO": return Command.EDIT_TRACKS;
      case "SKIP_AD": return Command.SKIP_AD;
      case "SET_VOLUME":
        return (data.volume?.level != null ? Command.STREAM_VOLUME : 0) |
          (data.volume?.muted != null ? Command.STREAM_MUTE : 0);
      case "QUEUE_SHUFFLE": return Command.QUEUE_SHUFFLE;
      case "QUEUE_UPDATE": {
        let mask = data.jump > 0 ? Command.QUEUE_NEXT : data.jump < 0 ? Command.QUEUE_PREV : 0;
        if (data.shuffle != null) mask |= Command.QUEUE_SHUFFLE;
        if (data.repeatMode === "REPEAT_SINGLE") mask |= Command.QUEUE_REPEAT_ONE;
        if (data.repeatMode === "REPEAT_ALL") mask |= Command.QUEUE_REPEAT_ALL;
        if (data.repeatMode === "REPEAT_ALL_AND_SHUFFLE")
          mask |= Command.QUEUE_REPEAT_ALL | Command.QUEUE_SHUFFLE;
        return mask;
      }
      case "USER_ACTION": return Command[data.userAction] ?? 0;
      default: return 0;
    }
  }
  function denied(data) {
    const allowed = supported | (available & Command.SKIP_AD);
    return enforce && (requiredCommands(data) & ~allowed) !== 0;
  }
  const unsupported = () => Object.assign(new ErrorData("INVALID_REQUEST"), {reason:"NOT_SUPPORTED"});
  class SessionState {}
  class StoreSessionResponseData {
    constructor(sessionState) {
      this.type = "SESSION_STATE";
      this.requestId = 0;
      this.sessionState = sessionState;
    }
  }

  async function transfer(data, senderId) {
    if (!(supported & Command.STREAM_TRANSFER)) return unsupported();
    const {type,requestId} = data;
    const store = type === "STORE_SESSION";
    // The host attaches a snapshot from the current queue only for the load owner.
    const snapshot = data.sessionState;
    if (store) delete data.sessionState;
    await emit(new events.RequestEvent("REQUEST_" + type,data,senderId));
    const intercept = interceptors.get(type);
    const request = intercept ? await intercept(data) : data;
    if (request instanceof ErrorData) return request;
    if (!request) return unsupported();
    if (store) {
      if (!snapshot) return new ErrorData("INVALID_PLAYER_STATE");
      const save = interceptors.get("SESSION_STATE");
      const state = Object.assign(new SessionState(),snapshot);
      const result = save ? await save(state) : state;
      if (result instanceof ErrorData) return result;
      if (!result?.loadRequestData) return unsupported();
      return Object.assign(new StoreSessionResponseData(result),{requestId});
    }
    const load = request.sessionState?.loadRequestData;
    if (!load || typeof load !== "object" || Array.isArray(load))
      return Object.assign(new ErrorData("INVALID_REQUEST"),{reason:"INVALID_PARAMS"});
    const resumed = {...load,type:"LOAD",requestId};
    if (credentials.has(senderId)) {
      resumed.credentials = credentials.get(senderId);
      resumed.credentialsType = "cloud";
    }
    return queue.initialize(resumed);
  }

  async function interceptMedia(data, senderId) {
    let {type, requestId, mediaSessionId} = data;
    if (senderId != null && type === "LOAD") return queue.initialize(data);
    if (senderId != null && (type === "STORE_SESSION" || type === "RESUME_SESSION"))
      return transfer(data,senderId);
    if (senderId == null && type === "QUEUE_CHANGE") queue.change(data);
    if (senderId != null && (type === "QUEUE_NEXT" || type === "QUEUE_PREV")) {
      data.jump = type === "QUEUE_NEXT" ? 1 : -1;
      type = data.type = "QUEUE_UPDATE";
    }
    const intercept = interceptors.get(type) ?? (type === "PRELOAD" && interceptors.get("LOAD"));
    if (senderId == null && type === "MEDIA_STATUS") {
      const status = [];
      if (!data.status.length) available = null;
      for (const entry of data.status) {
        const id = entry.mediaSessionId;
        if (entry.videoInfo) {
          const {width,height,hdrType} = entry.videoInfo;
          entry.videoInfo = new VideoInformation(width,height,hdrType);
        }
        await queue.status(entry);
        await updateLiveRange(entry);
        await tracks.status(entry,loading);
        await ads.status(entry,requestId);
        available = entry.supportedMediaCommands;
        entry.supportedMediaCommands = currentCommands();
        if (entry.media && publicId === entry.media.contentId && Array.isArray(media?.userActionStates))
          entry.media.userActionStates = media.userActionStates.map(({userAction,customData}) =>
            ({userAction,customData}));
        const updated = intercept ? await intercept(entry) : entry;
        if (updated === null) return null;
        if (!updated || typeof updated !== "object") throw TypeError("invalid media status");
        await emit(new events.MediaStatusEvent(updated));
        status.push({...updated,mediaSessionId:id});
      }
      return {...data, status};
    }
    if (senderId != null && type === "USER_ACTION") {
      const error = await interaction(data, senderId);
      if (error) return error;
      player.broadcastStatus(true, requestId);
      return null;
    }
    if (senderId != null) {
      if (denied(data)) return unsupported();
      const request = {SET_VOLUME:"VOLUME_CHANGE", SET_PLAYBACK_RATE:"PLAYBACK_RATE_CHANGE"};
      const name = "REQUEST_" + (request[type] ?? type);
      if (events.EventType[name]) await emit(new events.RequestEvent(name,data,senderId));
    }
    const updated = intercept ? await intercept(data) : data;
    if (updated === null) return null;
    if (!updated || typeof updated !== "object") throw TypeError("invalid media message");
    if (updated instanceof ErrorData) return updated;
    const message = {...updated,type,requestId,mediaSessionId};
    if (senderId == null) return message;
    if (denied(message)) return unsupported();
    ads.request(message);
    return queue.request(message);
  }
  const tracks = globalThis.__tracks(() => media, enqueue, emit, events);
  delete globalThis.__tracks;
  const ads = globalThis.__breaks(() => media, (...args) => player.setMediaInformation(...args), emit, events, enqueue);
  const stats = __playbackStats;
  delete globalThis.__playbackStats;
  // The receiver may supply its own player. Its media element still uses
  // the normal direct URL / MSE path to reach the registered decoder.
  let selectedElement, playerFactory, customPlayer;
  const PlayerInterface = {
    Event:events.Event,
    EventType:values("TIME_UPDATE DURATION_CHANGED STATE_CHANGED CLIP_ENDED ERROR"),
  };
  async function unloadCustom() {
    const old = customPlayer;
    customPlayer = null;
    await old?.unload?.();
  }
  async function bindPlayer(prepared) {
    const {media:info,autoplay} = prepared.data;
    const element = await selectedElement;
    if (selectedElement && !(element instanceof HTMLMediaElement))
      throw TypeError("expected media element");
    if (customPlayer) await unloadCustom();
    const url = info.contentUrl ?? info.contentId;
    const custom = await playerFactory?.({url,mimeType:info.contentType,media:info,
      startTime:prepared.data.currentTime ?? 0});
    if (custom) {
      customPlayer = custom;
      custom.setEventsListener?.(event => {
        if (customPlayer !== custom) return;
        const time = player.getCurrentTimeSec();
        if (event.type === "CLIP_ENDED") return emit(new events.MediaFinishedEvent(time,"END_OF_STREAM"));
        if (event.type === "ERROR") return emit(new events.ErrorEvent(
          event.detailedErrorCode ?? events.DetailedErrorCode.MEDIA_UNKNOWN,event.error));
        const type = {TIME_UPDATE:"TIME_UPDATE",DURATION_CHANGED:"DURATION_CHANGE",
          STATE_CHANGED:player.getPlayerState()}[event.type];
        if (type) return emit(new events.MediaElementEvent(type,time));
      });
      const target = element ?? document.createElement("video");
      const previous = target.src;
      try { await custom.load(target,autoplay !== false); }
      catch (error) { await unloadCustom(); throw error; }
      if (target.src && target.src !== previous && /^https?:/.test(target.src)) {
        info.contentUrl = target.src;
        activeElement = target;
        target.currentSrc = target.src;
      }
    } else if (element) {
      activeElement = element;
      element.currentSrc = url;
      element.readyState = 0;
      element.ended = false;
    }
  }
  const player = {
    getStats: stats.snapshot,
    broadcastStatus(includeMedia = false, requestId = 0, customData = null, includeQueueItems = false) {
      enqueue({type:"status",data:{requestId,includeMedia,customData,includeQueueItems}});
    },
    sendStatus(senderId, requestId, includeMedia = false, customData = null, includeQueueItems = false) {
      if (!senders.has(senderId)) return;
      enqueue({type:"status",data:{senderId,requestId,includeMedia,customData,includeQueueItems}});
    },
    sendError(senderId, requestId, type, reason, customData) {
      if (!senders.has(senderId)) return;
      enqueue({type:"error",senderId,requestId,data:{type,reason,customData}});
    },
    getSupportedMediaCommands: () => started ? supported : 0,
    getCurrentSupportedMediaCommands: currentCommands,
    setSupportedMediaCommands: setCommands,
    addSupportedMediaCommands: (mask, broadcast) => setCommands(supported | mask, broadcast),
    removeSupportedMediaCommands: (mask, broadcast) => setCommands(supported & ~mask, broadcast),
    setPlaybackConfig(options) { config = options ?? {}; },
    getPlaybackConfig: () => config,
    setMediaElement(element) { selectedElement = element; },
    setPlayerFactory(factory) { playerFactory = factory; },
    setMediaPlaybackInfoHandler(handler) { playbackInfoHandler = handler; },
    setMediaUrlResolver(resolver) { urlResolver = resolver; },
    addEventListener: listeners.add.bind(listeners),
    removeEventListener: listeners.remove.bind(listeners),
    setMessageInterceptor(type, fn) {
      if (!Object.hasOwn(messageTypes,type) || (fn !== null && typeof fn !== "function"))
        throw TypeError("invalid message interceptor");
      if (fn === null) interceptors.delete(type);
      else interceptors.set(type, fn);
    },
    getMediaInformation: () => media,
    setMediaInformation(info, broadcast = true) {
      if (!info || typeof info !== "object") throw TypeError("expected media information");
      const binding = presentations.get(activeElement);
      if (binding && binding.info === media) binding.info = elementMedia = info;
      media = info;
      bindField("MEDIA_CHANGED","media",media);
      void emit(new events.MediaInformationChangedEvent(info));
      if (publicId) enqueue({type:"information", broadcast,
        data:{...info, contentId:publicId, contentUrl:undefined}});
    },
    getQueueManager: () => queue.manager,
    getAudioTracksManager: () => tracks.audio,
    getTextTracksManager: () => tracks.text,
    getBreakManager: () => ads.manager,
    getBreaks: () => ads.manager.getBreaks(),
    getBreakClipCurrentTimeSec: () => ads.manager.getBreakClipCurrentTimeSec(),
    getBreakClipDurationSec: () => ads.manager.getBreakClipDurationSec(),
    getLiveSeekableRange: copyRange,
    getRawSeekableRange: () => liveRange ? {start:liveRange.start,end:liveRange.end} :
      state.duration != null ? {start:0,end:state.duration} : null,
    getStartAbsoluteTime: absoluteStart,
    getAbsoluteTimeForMediaTime: time => absoluteStart() == null ? null : time + absoluteStart(),
    getMediaTimeForAbsoluteTime: time => absoluteStart() == null ? null : time - absoluteStart(),
    getCurrentTimeSec: () => customPlayer?.getCurrentTimeSec?.() ?? state.currentTime ?? 0,
    getRawCurrentTimeSec: () => state.rawCurrentTime ?? 0,
    getDurationSec: () => customPlayer?.getDurationSec?.() ?? state.duration ?? 0,
    getPlayerState: () => customPlayer?.getPlayerState?.() ?? state.playerState ?? "IDLE",
    load: async data => {
      const prepared = await prepareLoad(data);
      if (!prepared.data?.media) throw Error("load cancelled");
      if (!prepared.data.media.contentId || prepared.data.media.contentId.startsWith("blob:"))
        prepared.data.media.contentId = "receiver-load-" + nextLoad++;
      publicId = prepared.data.media.contentId;
      if (data.media !== elementMedia) {
        await bindPlayer(prepared);
        if (customPlayer) return;
      }
      enqueue({type: "load", data: prepared});
    },
    play: () => customPlayer ? customPlayer.play() : enqueue({type: "play"}),
    pause: () => customPlayer ? customPlayer.pause() : enqueue({type: "pause"}),
    stop: () => customPlayer ? unloadCustom() : enqueue({type: "stop"}),
    seek(data) {
      if (customPlayer) return customPlayer.seek(data);
      const message = {type:"SEEK",currentTime:data};
      const current = media;
      const send = breaks => {
        if (media === current) enqueue({type:"seek",data:message.currentTime,breaks});
      };
      const selection = ads.select(message,player.getCurrentTimeSec());
      if (selection instanceof Promise) selection.then(send);
      else send(selection);
    },
  };
  const senders = new Map();
  const credentials = new Map();
  const interactions = ["USER_ACTION","CUSTOM_COMMAND","DISPLAY_STATUS"];
  globalThis.__handlesCommands = () => !!urlResolver ||
    ["LOAD", "LOAD_BY_ENTITY", "SET_CREDENTIALS", ...interactions].some(type => interceptors.has(type));

  function validUserAction({userAction, userActionContext, clear}) {
    return typeof userAction === "string" && Object.hasOwn(UserAction,userAction) &&
      (clear === undefined || typeof clear === "boolean") &&
      (userActionContext === undefined || (typeof userActionContext === "string" &&
        Object.hasOwn(UserActionContext,userActionContext)));
  }

  async function interaction(data, senderId) {
    const {type} = data;
    if (type === "USER_ACTION" && !validUserAction(data))
      return Object.assign(new ErrorData("INVALID_REQUEST"),{reason:"INVALID_REQUEST"});
    if (denied(data)) return unsupported();
    await emit(new events.RequestEvent("REQUEST_" + type, data, senderId));
    const intercept = interceptors.get(type);
    if (!intercept) return unsupported();
    let failure;
    try {
      // A fulfilled promise with no return value acknowledges the action.
      const reply = await intercept(data);
      if (!(reply instanceof ErrorData)) return null;
      failure = reply;
    } catch (error) {
      failure = error;
    }
    const reason = failure instanceof ErrorData && typeof failure.reason === "string"
      ? failure.reason : "APP_ERROR";
    return Object.assign(new ErrorData("ERROR"),{reason});
  }

  async function senderLoad(data, senderId, contentId) {
    await emit(new events.RequestEvent("REQUEST_LOAD", data, senderId));
    const prepared = await prepareLoad(data, interceptors.get("LOAD"));
    if (prepared.data?.media) {
      publicId = contentId;
      await bindPlayer(prepared);
    }
    return prepared;
  }

  async function command(data, senderId) {
    const {type, requestId} = data;
    if (interactions.includes(type)) {
      const error = await interaction(data,senderId);
      return error ? {receiverError:error} : {accepted:true};
    }
    await emit(new events.RequestEvent("REQUEST_" + type, data, senderId));
    const intercept = interceptors.get(type);
    const request = intercept ? await intercept(data) : data;
    if (request instanceof ErrorData) return {receiverError:request};
    if (!request) return {};
    if (type === "SET_CREDENTIALS") {
      if (typeof request.credentials !== "string") return {};
      if (request.credentials) credentials.set(senderId, request.credentials);
      else credentials.delete(senderId);
      return {accepted:true};
    }
    if (typeof request.entity !== "string" || !request.entity.trim()) return {};
    const load = {type:"LOAD", requestId, autoplay:true, media:{entity:request.entity},
      loadOptions:request.loadOptions};
    if (credentials.has(senderId)) {
      load.credentials = credentials.get(senderId);
      load.credentialsType = "cloud";
    }
    if (request.shuffle !== undefined) load.queueData = {shuffle:request.shuffle,
      repeatMode:request.shuffle ? "REPEAT_ALL_AND_SHUFFLE" : "REPEAT_OFF"};
    const initialized = await queue.initialize(load);
    if (initialized.queueData?.items?.length) return {playlist:initialized};
    const id = "receiver-load-" + nextLoad++;
    const prepared = await senderLoad(initialized,senderId,id);
    // Keep an interceptor's signed contentId private, even for ID-only streams.
    const info = prepared.data?.media;
    if (info) prepared.data = {...prepared.data, media:{...info,
      contentUrl:info.contentUrl ?? info.contentId, contentId:id}};
    return prepared;
  }
  const caps = JSON.parse(__capabilities);
  delete globalThis.__capabilities;
  let {visible = null, standby = null} = caps.display ?? {};
  const fire = __fireEvent;
  function updateDocumentVisibility() {
    document.hidden = document.webkitHidden = visible === false;
    document.visibilityState = document.webkitVisibilityState = document.hidden ? "hidden" : "visible";
  }
  updateDocumentVisibility();
  globalThis.innerWidth = caps.width;
  globalThis.innerHeight = caps.height;
  globalThis.screen = {width: caps.width, height: caps.height};
  for (const root of [document.documentElement,document.body]) {
    if (root) Object.assign(root, {clientWidth:caps.width, clientHeight:caps.height});
  }
  const device = {
    ...caps.device,
    display_supported: caps.device.display_supported ?? true,
    dpad_input_supported: caps.device.remote_control_input_supported ?? false,
    is_hdr_supported: caps.hdr.length > 0,
    is_dv_supported: caps.hdr.includes("dolbyvision"),
    is_group: false,
    is_dolby_atmos_supported: caps.audio.includes("atmos"),
  };
  const capabilities = keys("audio_assistant bluetooth_supported display_supported hi_res_audio_supported is_dv_supported is_hdr_supported cast_lite_only dpad_input_supported touch_input_supported is_group remote_control_overlay_supported sleep_timer_overlay_supported app_foreground is_device_registered is_cbcs_supported is_dolby_atmos_supported");
  const information = keys("model-name brand-name os-name os-version environment device-id metadata-from-firmware");
  const namespaces = () => [...new Set([...Object.keys(declared), ...messages.keys()])];
  const supportsCodec = __codecSupport;
  delete globalThis.__codecSupport;
  // HEVC compatibility flags in codec strings use bit N for profile N.
  // A legacy player that only reports "hevc" has unspecified profiles.
  const hevcProfiles = (caps.video.includes("hevc-main") ? 1 << 1 : 0) |
    (caps.video.includes("hevc-main10") ? 1 << 2 : 0);
  // Match a nominal rate and its 1000/1001 broadcast equivalent. A
  // result for one profile or size cannot establish a global fps limit.
  function videoPrediction(codec,width,height,fps,bitrate) {
    if (!fps || !width || !height) return;
    const id = codec.trim().toLowerCase();
    return caps.videoDecoding?.find(p=>p.codec === id && p.width === width && p.height === height &&
      (p.framerate === fps || Math.abs(p.framerate * 1000 / 1001 - fps) < 0.001) &&
      (bitrate === undefined || p.bitrate === bitrate));
  }
  function canDisplayType(type,codec,width,height,fps) {
    return canDecode(type,codec,width,height,fps,true);
  }
  function canDecode(type, codec, width, height, fps, checkPrediction) {
    if (width > caps.width || height > caps.height ||
        (caps.frameRates.length && fps > Math.max(...caps.frameRates))) return false;
    const mime = type.toLowerCase().split(";")[0].trim();
    // CAF accepts one quoted string around the whole list, including
    // mixed audio and video. Also accept unquoted sender arguments.
    const inline = /;\s*codecs\s*=\s*([^;]*)/i.exec(type)?.[1];
    const requested = (codec || inline)?.trim().replace(/^(["'])(.*)\1$/, "$2");
    if (!device.display_supported && mime.startsWith("video/")) return false;
    if (mime === "audio/mpeg" || mime === "audio/aac") {
      const expected = mime === "audio/mpeg" ? "mp3" : "aac";
      return inline === undefined && caps.audio.includes(expected) &&
        (requested === undefined || requested === expected);
    }
    if (!/^(video|audio)\/(mp4|webm|mpeg)$/.test(mime)) return false;
    if (requested === undefined) return true;
    return requested.split(",").every(token => {
      const c = token.trim();
      if (mime.endsWith("/webm") && !/^(?:vp8|vp9|vp08|vp09|av01|opus|vorbis)(?:[.]|$)/i.test(c)) return false;
      if (/^iamf[.]/i.test(c) && !mime.endsWith("/mp4")) return false;
      if (checkPrediction && mime === "video/mp4" &&
          videoPrediction(c,width,height,fps)?.supported === false) return false;
      return supportsCodec(c,mime.startsWith("video/"));
    });
  }
  let activeElement, elementMedia, statusContentId, nextLoad = 1;
  const proto = HTMLMediaElement.prototype;
  const updateTextTracks = __installTextTracks(__exposeMedia,fn=>mediaTasks.push(fn),__fireEvent);
  delete globalThis.__installTextTracks;
  // Include internal seek corrections as well as sender and player updates.
  const positions = new WeakMap();
  Object.defineProperty(proto,"_time",{
    get() { return positions.get(this); },
    set(value) {
      positions.set(this,value);
      updateTextTracks(this);
    },
  });
  // A directly attached MediaSource has no sender LOAD. Use only explicit
  // receiver defaults, never license credentials from a previous item.
  const presentations = new WeakMap();
  function loadPresentation(el, presentation, refill) {
    const {info, license} = presentations.get(el);
    const data = {media:info,currentTime:el.currentTime,autoplay:refill == null || !el.paused};
    const eme = globalThis.__emeAttachment?.(el);
    enqueue({type:"load",presentation,refill,eme,data:{data,...(eme ? {} : license)}});
  }
  const mediaSource = __installMediaSource(messaging.handles,fn => mediaTasks.push(fn),canDisplayType,caps.width,caps.height,hevcProfiles,caps.audio,
    el => activeElement === el ? state.currentTime ?? 0 : 0, (el,id,duration,refill) => {
    if (refill != null) {
      if (el === activeElement) loadPresentation(el,id,refill);
      return;
    }
    activeElement = el;
    statusContentId = null;
    publicId = "media-element-" + nextLoad++;
    media = elementMedia = {contentId:publicId,contentUrl:el.currentSrc,
      duration:Number.isFinite(duration) ? duration : undefined,
      contentType:"application/dash+xml",streamType:"BUFFERED",
      metadata:{title:el.title || el.getAttribute("title")}};
    stats.begin();
    loading = true;
    const {licenseUrl,protectionSystem,licenseRequestHandler,licenseHandler} = defaults;
    const license = licenseUrl ? {licenseUrl,protectionSystem,
      network:bindNetwork({licenseRequestHandler,licenseHandler},false)} : undefined;
    presentations.set(el,{info:media,license});
    loadPresentation(el,id);
  }, (el,duration) => {
    if (el === activeElement && media && media.duration !== duration) {
      player.setMediaInformation({...media,duration});
    }
  }, el => {
    presentations.delete(el);
    stats.detach(el);
    if (activeElement === el) {
      activeElement = null;
      player.stop();
    }
  }, el => !defaults.licenseUrl && globalThis.__needsMediaKeys?.(el));
  globalThis.__mediaKeysChanged = mediaSource.keysChanged;
  delete globalThis.__installMediaSource;
  proto.canPlayType = type => canDisplayType(type) ? "probably" : "";
  Object.defineProperty(proto, "currentTime", {
    get() { return this._time ?? 0; },
    set(value) {
      if (!Number.isFinite(value) || value < 0) return;
      this._time = value;
      mediaSource.resize(this);
      const send = activeElement === this ? player.seek : null;
      if (!mediaSource.requestSeek(this,send)) send?.(value);
    },
  });
  proto.load = function() {
    mediaSource.reload(this);
    this.readyState = 0;
    if (activeElement === this && !this.getAttribute("src")) {
      activeElement = null;
      player.stop();
    }
  };
  proto.play = async function() {
    if (this.error) throw new DOMException("Media unavailable","NotSupportedError");
    const playback = mediaSource.play(this,() => enqueue({type:"play"}));
    if (playback) return playback === true ? undefined : playback;
    const source = this.querySelector("source");
    const url = this.getAttribute("src") ? this.src : source?.src;
    if (!url || !/^(https?|blob):/.test(url)) throw Error("media URL required");
    if (activeElement === this && this.currentSrc === url) {
      if (this.paused) enqueue({type:"play"});
    } else {
      activeElement = this;
      this.currentSrc = url;
      this.ended = false;
      const parsed = new URL(url);
      const hint = this.getAttribute("type") || source?.getAttribute("type") || parsed.searchParams.get("mime");
      const contentType = /^(audio|video)\/[a-z0-9.+-]+$/i.test(hint) ? hint : "";
      // Signed URLs must never become public Cast content IDs.
      statusContentId = null;
      elementMedia = {contentId:"media-element-"+nextLoad++, contentUrl:url,
        contentType, streamType:"BUFFERED", metadata:{title:this.title || this.getAttribute("title")}};
      await player.load({media:elementMedia, currentTime:this.currentTime, autoplay:true});
    }
    this.paused = false;
  };
  proto.pause = function() {
    mediaSource.pause(this);
    if (activeElement === this && !this.paused) enqueue({type:"pause"});
    this.paused = true;
  };
  function reportMedia(previous) {
    const el = activeElement;
    if (!el) return;
    const direct = !presentations.has(el);
    const url = el.currentSrc;
    const dispatch = type => {
      if (direct) mediaTasks.push(()=>{
        if (el.currentSrc === url) fire(el,new Event(type));
      });
      else fire(el,new Event(type));
    };
    // A coordinator position update can precede the seek notification.
    if (mediaSource.awaitingSeek.has(el) && state.playerState !== "IDLE") return;
    el._time = state.currentTime;
    if (!direct) mediaSource.resize(el);
    if (state.duration != null) el.duration = state.duration;
    const status = state.playerState;
    mediaSource.monitor(el,previous === "PLAYING" && status === "BUFFERING");
    if (status === "IDLE") {
      mediaSource.finishPlay(el,"AbortError");
      mediaSource.awaitingSeek.delete(el);
      presentations.delete(el);
      const completedSeek = el.seeking && state.idleReason === "FINISHED";
      el.seeking = false;
      activeElement = null;
      el.paused = true;
      el.ended = state.idleReason === "FINISHED";
      if (state.idleReason === "ERROR" && mediaSource.playerFailed(el)) return;
      if (completedSeek) {
        dispatch("timeupdate");
        dispatch("seeked");
      }
      dispatch(el.ended ? "ended" : state.idleReason === "ERROR" ? "error" : "emptied");
      return;
    }
    if (status === "BUFFERING") return;
    el.paused = status === "PAUSED";
    const needsMetadata = el.readyState === 0;
    const canPlay = el.readyState < 3;
    if (canPlay) el.readyState = 4;
    if (direct) mediaSource.resize(el,state.videoInfo);
    if (canPlay) {
      if (needsMetadata) dispatch("loadedmetadata");
      dispatch("canplay");
    }
    const sought = el.seeking;
    if (sought) {
      el.seeking = false;
      el.readyState = 4;
      dispatch("timeupdate");
      dispatch("seeked");
    }
    if (previous !== status || needsMetadata) dispatch(el.paused ? "pause" : "playing");
    mediaSource.finishPlay(el,el.paused ? "AbortError" : null);
    if (!sought) dispatch("timeupdate");
  }
  // READY can publish state before the host attaches the session channel.
  let maxInactivity, statusText, stopping = false, shutdown = false;
  let disableIdleTimeout = false, idleDeadline = null;
  // Receiver checklist. Repeated player reports must not extend an idle session.
  function resetIdleTimeout(status) {
    const minutes = status === "IDLE" ? 5 : status === "PAUSED" ? 20 : 0;
    idleDeadline = !disableIdleTimeout && minutes ? Date.now() + minutes * 60_000 : null;
  }
  let lastSenderDisconnectedHandler, feedbackHandler;
  const context = {
    setLastSenderDisconnectedHandler(handler) { lastSenderDisconnectedHandler = handler; },
    setFeedbackHandler(handler) { feedbackHandler = handler; },
    setInactivityTimeout(seconds) {
      if (Number.isFinite(seconds)) maxInactivity = Math.max(5,seconds);
    },
    setApplicationState(text) { statusText = String(text ?? ""); },
    stop() {
      stopping = true;
      ready = false;
    },
    canDisplayType, setLoggerLevel: noop,
    isSystemReady: () => ready,
    getSystemState: () => stopping ? "STOPPING" : ready ? "READY" : started ? "STARTING" : "NOT_STARTED",
    getVisibilityState: () => visible == null ? "UNKNOWN" : visible ? "VISIBLE" : "NOT_VISIBLE",
    getStandbyState: () => standby == null ? "UNKNOWN" : standby ? "STANDBY" : "NOT_STANDBY",
    getApplicationData: () => ready ? Object.assign(new ApplicationData(), caps.application,
      {namespaces:[...namespaces(), mediaNamespace]}) : null,
    getDeviceCapabilities: () => ready ? {...device} : null,
    getDeviceInformation: () => ready ? {
      "model-name":caps.model, "brand-name":caps.brand, "device-id":caps.deviceId.replaceAll("-",""),
      "os-name":"", "os-version":"", environment:"home", "metadata-from-firmware":false,
    } : null,
    addEventListener: system.add.bind(system),
    removeEventListener: system.remove.bind(system),
    getSenders: () => [...senders.values()].map(sender => Object.assign(new Sender(),sender)),
    getSender: id => senders.has(id) ? Object.assign(new Sender(),senders.get(id)) : undefined,
    getPlayerManager: () => player,
    addCustomMessageListener: messages.add.bind(messages),
    removeCustomMessageListener: messages.remove.bind(messages),
    sendCustomMessage(namespace, id, data) {
      // Legacy receivers can publish metadata separately from HTMLMediaElement.play().
      // The host owns playback state, session IDs and replies on this namespace.
      if (namespace === mediaNamespace && data?.type === "MEDIA_STATUS") {
        const info = data.status?.[0]?.media;
        if (!activeElement || media !== elementMedia || !info?.metadata) return;
        if (info.contentId && statusContentId && info.contentId !== statusContentId) return;
        statusContentId ||= info.contentId;
        const {title, subtitle, artist, images} = info.metadata;
        enqueue({type:"metadata", contentId:elementMedia.contentId,
          data:{title, subtitle:subtitle || artist, images}});
        return;
      }
      enqueue({type: "send", namespace, data, senderId: id, broadcast: id == null});
    },
    start(options = {}) {
      // skipPlayersLoad is already satisfied: no CAF MPL/Shaka libraries
      // are injected into the document. The external decoder remains available.
      disableIdleTimeout = options?.disableIdleTimeout === true;
      context.setInactivityTimeout(options?.maxInactivity ?? 10);
      queue.start(options?.queue);
      configured = options?.supportedCommands != null;
      supported = options?.supportedCommands ?? Command.ALL_BASIC_MEDIA;
      enforce = options?.enforceSupportedCommands === true;
      declared = options?.customNamespaces ?? {};
      defaults = options?.playbackConfig ?? config;
      config = defaults;
      started = true;
    },
  };
  class Empty {}
  const logger = {debug: noop, info: noop, warn: noop, error: noop};
  globalThis.console = {...logger, log: noop};
  globalThis.window = globalThis;
  globalThis.top = globalThis.parent = globalThis.frames = globalThis;
  globalThis.self = globalThis;
  const hints = {mobile: false, brands: [], platform: /Android/i.test(caps.userAgent) ? "Android" : ""};
  class Navigator {
    constructor() { throw TypeError("Illegal constructor"); }
    get [Symbol.toStringTag]() { return "Navigator"; }
  }
  __exposeMedia(Navigator);
  globalThis.navigator = Object.assign(Object.create(Navigator.prototype),{
    userAgent: caps.userAgent, language: caps.language, languages: [caps.language], onLine: true,
    userAgentData: {
      ...hints,
      async getHighEntropyValues(keys) {
        return keys.includes("model") ? {...hints, model: caps.model} : {...hints};
      },
    },
  });
  const decoding = {
    trackMime:__trackMime,canDisplay:canDecode,videoPrediction,mse:MediaSource.isTypeSupported.bind(MediaSource),
    output:JSON.stringify({hdr:caps.hdr,hdrVideoCodecs:caps.hdrVideoCodecs,
      spatial:caps.audio.includes("atmos"),frameRatesKnown:caps.frameRates.length > 0}),
  };
  __installDecodingInfo(decoding,Navigator,false);
  delete globalThis.__trackMime;
  delete globalThis.__installDecodingInfo;
  const provisionWorker = __installWorkers(fn => mediaTasks.push(fn), launches, messaging, mediaSource, lookupBlob, decoding);
  delete globalThis.__installWorkers;
  // Browser lifecycle events used to defer initialization until scripts load.
  const lifecycle = [];
  const addEventListener = (name, fn, options) => {
    if (name === "DOMContentLoaded" || name === "load") lifecycle.push([name, fn]);
    else EventTarget.prototype.addEventListener.call(window,name,fn,options);
  };
  globalThis.addEventListener = addEventListener;
  globalThis.removeEventListener = (name, fn) => {
    const index = lifecycle.findIndex(([key, listener]) => key === name && listener === fn);
    if (index >= 0) lifecycle.splice(index, 1);
    else EventTarget.prototype.removeEventListener.call(window,name,fn);
  };
  document.addEventListener = (name,fn,options) => {
    if (name === "DOMContentLoaded" || name === "load") addEventListener(name,fn);
    else EventTarget.prototype.addEventListener.call(document,name,fn,options);
  };
  location.toString = () => location.href;
  // Cast Web Receiver v2 uses message buses and sender IDs instead of CAF events.
  const buses = new Map();
  const mediaNamespace = "urn:x-cast:com.google.cast.media";
  const manager = {
    isSystemReady: () => started && !stopping,
    stop: context.stop,
    setApplicationState: context.setApplicationState,
    setInactivityTimeout: context.setInactivityTimeout,
    getSystemVolume: () => Object.assign(new SystemVolumeData(),caps.volume),
    start(options) {
      context.start(options);
      Promise.resolve().then(() => manager.onReady?.({type:"ready"}));
    },
    canDisplayType, getDeviceCapabilities: () => ({...device}),
    getGroupCapabilities: () => [], getSenders: () => [...senders.keys()],
    getCastMessageBus(namespace, messageType) {
      if (!buses.has(namespace)) {
        const bus = {
          messageType,
          send: (id, data) => context.sendCustomMessage(namespace, id, data),
          broadcast: data => context.sendCustomMessage(namespace, null, data),
        };
        buses.set(namespace, bus);
        // The core already owns the standard media namespace and player state.
        if (namespace !== mediaNamespace) messages.add(namespace, event => bus.onMessage?.(event));
      }
      return buses.get(namespace);
    },
  };
  globalThis.cast = {
    receiver: {
      CastReceiverManager: {...singleton(manager), DeviceCapabilities: capabilities},
      CommandAndControlManager: singleton({}),
      CastMessageBus: {MessageType:names},
      MediaManager: class { broadcastStatus() {} },
      media: {
        MEDIA_NAMESPACE: mediaNamespace, Volume: Empty, PlayerState: names,
        IdleReason: names, ErrorType: names, ErrorReason: names, StreamType: names,
        Command, MetadataType: {GENERIC:0, MUSIC_TRACK:3},
      },
      logger: {setLevelValue: noop}, LoggerLevel: names, system: {DisconnectReason:names, DeviceCapabilities:capabilities},
    },
    debug: {CastDebugLogger: singleton(logger)},
    framework: {
      CastReceiverContext: singleton(context), PlayerInterface,
      common: {CloseReason:{APP_REQUEST:6, APP_CUSTOM_STOP:13, APP_PLAYBACK_FINISHED:14, APP_ERROR:15}},
      ContentProtection: {WIDEVINE: "com.widevine.alpha", PLAYREADY: "com.microsoft.playready",
                          CLEARKEY: "org.w3.clearkey"},
      AudioTracksManager:tracks.AudioTracksManager, TextTracksManager:tracks.TextTracksManager,
      NetworkRequestInfo, NetworkResponseInfo,
      CastReceiverOptions: Empty, PlaybackConfig: Empty, QueueBase: queue.QueueBase, QueueManager: queue.QueueManager,
      LoggerLevel: names, events, breaks:{CreativeInformation:ads.CreativeInformation,BreakManager:ads.BreakManager,BreakSeekData:ads.BreakSeekData,
        BreakClipLoadInterceptorContext:ads.BreakClipLoadInterceptorContext},
      system: {
        ShutdownEvent, VisibilityChangedEvent, StandbyChangedEvent, SystemVolumeData, SystemVolumeChangedEvent,
        Event:SystemEvent, ApplicationData, ReadyEvent, Sender, SenderConnectedEvent, SenderDisconnectedEvent, Message,
        EventType:values("READY SHUTDOWN SENDER_CONNECTED SENDER_DISCONNECTED ERROR SYSTEM_VOLUME_CHANGED VISIBILITY_CHANGED STANDBY_CHANGED MAX_VIDEO_RESOLUTION_CHANGED FEEDBACK_STARTED"),
        SystemState:values("NOT_STARTED STARTING_IN_BACKGROUND STARTING READY STOPPING_IN_BACKGROUND STOPPING"),
        MessageType:values("JSON STRING"), LaunchedFrom:values("UNKNOWN DIAL CAST CLOUD"),
        StandbyState:values("STANDBY NOT_STANDBY UNKNOWN"),
        VisibilityState:values("VISIBLE NOT_VISIBLE UNKNOWN"),
        DisconnectReason:values("REQUESTED_BY_SENDER ERROR UNKNOWN APPLICATION_STOP ABRUPT_SHUTDOWN NO_SENDERS TRANSPORT_CLOSED TRANSPORT_ABORTED TRANSPORT_TOO_LONG_INACTIVE CLOSED_BY_SELF"),
        DeviceCapabilities:capabilities, DeviceInformation:information,
      },
      ui: {PlayerData: Empty, PlayerDataBinder, PlayerDataChangedEvent,
           State: names, PlayerDataEventType: names, Controls: singleton({clearDefaultSlotAssignments: noop, assignButton: noop}),
           ControlsSlot: names, ControlsButton: names},
      messages: {
        VideoInformation, HdrType:Object.freeze({SDR:"sdr",HDR:"hdr",DV:"dv"}),
        LiveSeekableRange, Track:tracks.Track, TextTrackStyle:tracks.TextTrackStyle,
        TrackType:values("AUDIO TEXT VIDEO"), TextTrackType:values("SUBTITLES CAPTIONS DESCRIPTIONS CHAPTERS METADATA"),
        ...ads.messages, QueueData:queue.QueueData, QueueItem:queue.QueueItem, RepeatMode:values("REPEAT_OFF REPEAT_ALL REPEAT_SINGLE REPEAT_ALL_AND_SHUFFLE"),
        QueueType: names, ContainerMetadata: Empty,
        GetStatusOptions: Object.freeze({NO_METADATA:1, NO_QUEUE_ITEMS:2}),
        MessageType: messageTypes, StreamType: names, MediaInformation: Empty,
        MovieMediaMetadata: Empty, TvShowMediaMetadata: Empty, GenericMediaMetadata: Empty, LoadRequestData: Empty, Command,
        SessionState, StoreSessionResponseData, StoreSessionRequestData:requestClass("STORE_SESSION"),
        ResumeSessionRequestData:requestClass("RESUME_SESSION"),
        UserAction, UserActionContext, UserActionState,
        UserActionRequestData: requestClass("USER_ACTION"),
        CustomCommandRequestData: requestClass("CUSTOM_COMMAND"),
        DisplayStatusRequestData: requestClass("DISPLAY_STATUS"),
        LoadOptions: Empty, ContentFilteringMode:values("FILTER_EXPLICIT"),
        LoadByEntityRequestData: requestClass("LOAD_BY_ENTITY"),
        SetCredentialsRequestData: requestClass("SET_CREDENTIALS"),
        ErrorType: values("INVALID_PLAYER_STATE LOAD_FAILED LOAD_CANCELLED INVALID_REQUEST ERROR"),
        ErrorReason: values([
          "INVALID_COMMAND INVALID_PARAMS INVALID_MEDIA_SESSION_ID INVALID_REQUEST_ID SKIP_LIMIT_REACHED",
          "NOT_SUPPORTED LANGUAGE_NOT_SUPPORTED END_OF_QUEUE DUPLICATE_REQUEST_ID VIDEO_DEVICE_REQUIRED",
          "PREMIUM_ACCOUNT_REQUIRED APP_ERROR AUTHENTICATION_EXPIRED CONCURRENT_STREAM_LIMIT",
          "PARENTAL_CONTROL_RESTRICTED CONTENT_FILTERED NOT_AVAILABLE_IN_REGION CONTENT_ALREADY_PLAYING",
          "INVALID_REQUEST GENERIC_LOAD_ERROR",
        ].join(" ")), ErrorData,
      },
    },
  };
  globalThis.__loaded = async () => {
    for (const [type, ready] of [["DOMContentLoaded", "interactive"], ["load", "complete"]]) {
      document.readyState = ready;
      for (const [name, fn] of lifecycle.slice()) {
        if (type === name) await fn.call(window, {type, target: document});
      }
    }
    if (typeof window.onload === "function") await window.onload();
  };
  globalThis.__ready = async () => {
    if (!started || ready || stopping) return;
    ready = true;
    resetIdleTimeout("IDLE");
    bindField("APPLICATION_DATA_CHANGED","applicationData",context.getApplicationData());
    await system.fire("READY", new ReadyEvent(context.getApplicationData()));
  };
  globalThis.__started = () => started;
  globalThis.__stringNamespaces = () => namespaces().filter(ns =>
    (declared[ns] ?? buses.get(ns)?.messageType) === "STRING");
  globalThis.__namespaces = () => {
    if (!started) throw Error("receiver did not start");
    return namespaces();
  };
  let result;
  globalThis.__take = (consume = false) => {
    if (shutdown) return JSON.stringify({actions:actions.filter(action=>action.type === "send")});
    let delay = __delay();
    if (idleDeadline !== null) {
      const remaining = idleDeadline - Date.now();
      if (remaining <= 0) context.stop();
      else delay = Math.min(delay ?? remaining, remaining);
    }
    if (stopping) return JSON.stringify({stopApplication:true});
    const response = JSON.stringify({result, actions, statusText, maxInactivity, delay});
    if (consume) actions = [];
    maxInactivity = undefined;
    statusText = undefined;
    return response;
  };
  globalThis.__asyncEvent = (input,bytes,event=JSON.parse(input)) => {
    if (event.type === "eme") {
      if (event.frame) frames.eme(event.frame);
      else __emeEvent(activeElement);
    }
    else if (event.type === "socket") __socketEvent(event,bytes);
    else __xhrEvent(input,bytes);
  };
  globalThis.__dispatch = async (input, bytes) => {
    binaryOutput = undefined;
    const event = JSON.parse(input);
    actions = [];
    tracks.begin();
    result = undefined;
    if (event.type === "SHUTDOWN") {
      if (shutdown) return;
      stopping = shutdown = true;
      ready = false;
      try {
        await unloadCustom();
        await manager.onShutdown?.(new ShutdownEvent());
      }
      finally { await system.fire("SHUTDOWN",new ShutdownEvent()); }
    } else if (stopping) {
      return;
    } else if (event.type === "timer") {
      await __tick();
    } else if (event.type === "xhr" || event.type === "eme" || event.type === "socket") {
      __asyncEvent(input,bytes,event);
    } else if (event.type === "PRELOAD") {
      const current = config;
      try {
        await emit(new events.RequestEvent("REQUEST_PRELOAD", event.data, event.senderId));
        result = await prepareLoad(event.data, interceptors.get("PRELOAD") ?? interceptors.get("LOAD"), event);
      } finally {
        config = current;
      }
    } else if (event.type === "finishPreload") {
      const matched = prepared?.id === event.id;
      if (matched) {
        const next = prepared;
        prepared = undefined;
        if (event.activate) {
          ads.reset(); tracks.reset(); liveRange = null;
          media = next.media;
          bindField("MEDIA_CHANGED","media",media);
          publicId = next.publicId;
          config = next.config;
          activeNetwork = next.network;
          stats.begin();
          loading = true;
          await emit(new events.LoadEvent("PLAYER_LOADING",media));
        } else {
          networks.delete(next.network);
          await emit(new events.LoadEvent("PLAYER_PRELOADING_CANCELLED",next.media));
        }
      }
      result = {matched};
    } else if (event.type === "LOAD") {
      result = await senderLoad(event.data,event.senderId,event.contentId);
    } else if (event.type === "command") {
      result = await command(event.data,event.senderId);
    } else if (event.type === "vastCreatives") {
      ads.setCreatives(event.data);
    } else if (event.type === "breakClipError") {
      await emit(new events.ErrorEvent(events.DetailedErrorCode[event.code],
        undefined,undefined,events.ErrorSeverity.RECOVERABLE));
    } else if (event.type === "vastTracking") {
      result = await ads.tracking(event.urls);
    } else if (event.type === "resolveBreak") {
      result = await ads.resolve(event.br,event.clips);
    } else if (event.type === "queueItems") {
      queue.snapshot(event);
    } else if (event.type === "nextItems") {
      result = {items:await queue.nextItems(event.itemId) ?? []};
    } else if (event.type === "network") {
      result = await network(event, bytes);
    } else if (event.type === "media") {
      const message = await interceptMedia(event.data, event.senderId);
      if (message instanceof ErrorData) result = {receiverError:message};
      else {
        const breaks = event.senderId != null && message
          ? await ads.select(message,player.getCurrentTimeSec()) : undefined;
        result = {message,breaks};
      }
    } else if (event.type === "message") {
      const message = new Message(event.type, event.senderId, event.data);
      message.namespace = event.namespace;
      await messages.fire(event.namespace, message);
    } else if (event.type === "display") {
      const wasVisible = visible, wasStandby = standby;
      ({visible, standby} = event);
      updateDocumentVisibility();
      if (wasStandby !== standby) {
        const change = new StandbyChangedEvent(standby === true);
        await manager.onStandbyChanged?.(change);
        await system.fire(change.type, change);
      }
      if ((wasVisible === false) !== document.hidden) {
        fire(document, new Event("visibilitychange"));
        fire(document, new Event("webkitvisibilitychange"));
      }
      if (wasVisible !== visible) {
        const change = new VisibilityChangedEvent(visible === true);
        await manager.onVisibilityChanged?.(change);
        await system.fire(change.type, change);
      }
    } else if (event.type === "SYSTEM_VOLUME_CHANGED") {
      if (caps.volume.level === event.level && caps.volume.muted === event.muted) return;
      caps.volume = {level:event.level,muted:event.muted};
      await manager.onSystemVolumeChanged?.(new SystemVolumeChangedEvent(manager.getSystemVolume()));
      await system.fire(event.type,new SystemVolumeChangedEvent(manager.getSystemVolume()));
    } else if (event.type === "SENDER_CONNECTED" || event.type === "SENDER_DISCONNECTED") {
      const senderId = event.senderId;
      const connected = event.type === "SENDER_CONNECTED";
      const change = connected ? new SenderConnectedEvent(senderId,event.userAgent)
        : new SenderDisconnectedEvent(senderId,senders.get(senderId)?.userAgent,event.reason);
      if (connected) senders.set(senderId, {id: senderId, userAgent:change.userAgent});
      else {
        credentials.delete(senderId);
        senders.delete(senderId);
      }
      const callback = event.type === "SENDER_CONNECTED" ? "onSenderConnected" : "onSenderDisconnected";
      await manager[callback]?.(change);
      await system.fire(event.type, change);
      if (!connected && !senders.size) await lastSenderDisconnectedHandler?.();
    } else if (event.type === "seek" || event.type === "state") {
      // A decoder may acknowledge a load after another element requested playback.
      // Route identified reports to the attachment that issued that load.
      if (event.presentation != null) {
        const el = mediaSource.element(event.presentation);
        const binding = presentations.get(el);
        // A detached element must not consume playback events for its replacement.
        if (!binding && (activeElement || event.data?.playerState !== "IDLE")) return;
        if (binding && el !== activeElement) {
          activeElement = el;
          media = elementMedia = binding.info;
          publicId = media.contentId;
          statusContentId = null;
          state = binding.state ?? {};
        }
        if (binding && event.type === "state") binding.state = event.data;
      }
      if (event.type === "seek") return mediaSource.seek(activeElement,event.position,event.refill);
      const previous = state;
      state = event.data;
      bindField("MEDIA_CHANGED","media",media);
      stats.observe(state,activeElement,event.metrics);
      if ((previous.playerState ?? "IDLE") !== state.playerState) resetIdleTimeout(state.playerState);
      const previousMedia = media;
      reportMedia(previous.playerState);
      await reportEvents(previous, previousMedia);
    }
  };
  return provisionWorker;
})();
