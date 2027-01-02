(() => {
  const app = {
    ws: null,
    emeProfiles: [],
    drmSystems: [],
    eme: null,
    reconnectTimer: null,
    activeSessionId: null,
    activeLoad: null,
    retrySegment: null,
    player: null,
    playerId: null,
    lastStateKey: "",
    autoplayMuted: false,
    connected: false,
    settingsReady: false,
    settingsApps: [],
    pendingSettings: new Map(),
    settingsRequestSequence: 0,
  };

  const connectionEl = document.getElementById("connection");
  const sessionEl = document.getElementById("session");
  const stateEl = document.getElementById("state");
  const titleEl = document.getElementById("title");
  const subtitleEl = document.getElementById("subtitle");
  const logEl = document.getElementById("log");
  const videoEl = document.getElementById("video");
  const trackControlsEl = document.getElementById("track-controls");
  const qualityControlEl = document.getElementById("quality-control");
  const qualitySelectEl = document.getElementById("quality-select");
  const audioControlEl = document.getElementById("audio-control");
  const audioSelectEl = document.getElementById("audio-select");
  const textControlEl = document.getElementById("text-control");
  const textSelectEl = document.getElementById("text-select");
  const btnCopy = document.getElementById("btn-copy");
  const btnClear = document.getElementById("btn-clear");
  const settingsEl = document.getElementById("settings-apps");
  const settingsStateEl = document.getElementById("settings-state");

  // ---------------------------------------------------------------------------
  // Shaka error code lookup
  // ---------------------------------------------------------------------------

  const SHAKA_ERROR_NAMES = {
    1001: "BAD_HTTP_STATUS",
    1002: "HTTP_ERROR",
    1003: "TIMEOUT",
    6001: "REQUESTED_KEY_SYSTEM_CONFIG_UNAVAILABLE",
    6002: "FAILED_TO_CREATE_CDM",
    6003: "FAILED_TO_ATTACH_TO_VIDEO",
    6004: "INVALID_SERVER_CERTIFICATE",
    6005: "FAILED_TO_CREATE_SESSION",
    6006: "FAILED_TO_GENERATE_LICENSE_REQUEST",
    6007: "LICENSE_REQUEST_FAILED",
    6008: "LICENSE_RESPONSE_REJECTED",
    6010: "ENCRYPTED_CONTENT_WITHOUT_DRM_INFO",
    6012: "NO_LICENSE_SERVER_GIVEN",
    6013: "OFFLINE_SESSION_REMOVED",
    6014: "EXPIRED",
    6015: "SERVER_CERTIFICATE_REQUEST_FAILED",
    6016: "INIT_DATA_TRANSFORM_ERROR",
    6017: "SERVER_CERTIFICATE_REQUIRED",
  };

  const SHAKA_CATEGORY_NAMES = {
    1: "NETWORK", 2: "TEXT", 3: "MEDIA", 4: "MANIFEST",
    5: "STREAMING", 6: "DRM", 7: "PLAYER", 8: "CAST",
    9: "STORAGE", 10: "ADS",
  };

  function formatShakaError(detail) {
    if (!detail || typeof detail !== "object") return String(detail);
    const code = detail.code;
    const category = detail.category;
    const codeName = SHAKA_ERROR_NAMES[code] || "UNKNOWN";
    const catName = SHAKA_CATEGORY_NAMES[category] || "CAT_" + category;
    // Error data can contain signed media and license URLs.
    return catName + "." + codeName + " (" + code + ")";
  }

  // ---------------------------------------------------------------------------
  // Logging
  // ---------------------------------------------------------------------------

  const MAX_LOG_LINES = 500;

  function ts() {
    return new Date().toLocaleTimeString("en-GB", { hour12: false });
  }

  /**
   * Append a log entry.
   *  kind: "info" | "ws-send" | "ws-recv" | "net" | "err"
   *  message: short summary text
   *  detail: optional object to render as formatted JSON block
   */
  function pushLog(kind, message, detail) {
    const entry = document.createElement("div");
    entry.className = "log-entry " + kind;

    const timestamp = document.createElement("span");
    timestamp.className = "ts";
    timestamp.textContent = ts() + "  ";
    entry.appendChild(timestamp);

    entry.appendChild(document.createTextNode(message));

    if (detail !== undefined && detail !== null) {
      const json = document.createElement("span");
      json.className = "log-json";
      try {
        json.textContent = JSON.stringify(detail, null, 2);
      } catch {
        json.textContent = String(detail);
      }
      entry.appendChild(json);
    }

    logEl.prepend(entry);
    while (logEl.childElementCount > MAX_LOG_LINES) {
      logEl.removeChild(logEl.lastChild);
    }
  }

  // Filter toggles.
  document.querySelectorAll(".log-filter").forEach((btn) => {
    btn.addEventListener("click", () => {
      const kind = btn.dataset.kind;
      btn.classList.toggle("active");
      logEl.classList.toggle("hide-" + kind);
    });
  });

  // Copy / clear buttons.
  const copyIconSvg = btnCopy.innerHTML;
  const checkIconSvg = '<svg viewBox="0 0 24 24"><path d="M20 6L9 17l-5-5"/></svg>';

  btnCopy.addEventListener("click", () => {
    const lines = [];
    for (const el of logEl.children) {
      // Only copy visible entries.
      const isVisible =
        el.offsetParent !== null && window.getComputedStyle(el).display !== "none";
      if (isVisible) {
        lines.push(el.textContent);
      }
    }
    navigator.clipboard.writeText(lines.reverse().join("\n")).then(() => {
      btnCopy.innerHTML = checkIconSvg;
      btnCopy.classList.add("copied");
      setTimeout(() => {
        btnCopy.innerHTML = copyIconSvg;
        btnCopy.classList.remove("copied");
      }, 1500);
    });
  });

  btnClear.addEventListener("click", () => {
    logEl.innerHTML = "";
    pushLog("info", "Log cleared");
  });

  function setConnected(connected) {
    app.connected = connected;
    if (!connected) {
      app.settingsReady = false;
      app.pendingSettings.clear();
    }
    connectionEl.dataset.connected = String(connected);
    connectionEl.textContent = connected ? "connected" : "disconnected";
    renderSettings();
  }

  function wsUrl() {
    const wsProtocol = window.location.protocol === "https:" ? "wss" : "ws";
    return wsProtocol + "://" + window.location.host + "/player";
  }

  // ---------------------------------------------------------------------------
  // Registration: announce this player's identity + capabilities on connect.
  // ---------------------------------------------------------------------------

  function playerId() {
    if (app.playerId) return app.playerId;

    let id = null;
    try {
      id = window.localStorage.getItem("vibecast_player_id");
    } catch {
      id = null;
    }
    if (!id) {
      id =
        window.crypto && window.crypto.randomUUID
          ? window.crypto.randomUUID()
          : "browser-" + Math.random().toString(16).slice(2);
      try {
        window.localStorage.setItem("vibecast_player_id", id);
      } catch {
        /* storage unavailable: fall back to an ephemeral id */
      }
    }
    app.playerId = id;
    return id;
  }

  function detectVideoCodecs() {
    const checks = [
      ["h264", 'video/mp4; codecs="avc1.64001f"'],
      ["hevc-main", 'video/mp4; codecs="hvc1.1.6.L93.B0"'],
      ["hevc-main10", 'video/mp4; codecs="hvc1.2.4.L93.B0"'],
      ["vp8", 'video/mp4; codecs="vp08.00.10.08"'],
      ["vp9", 'video/webm; codecs="vp9"'],
      ["av1", 'video/mp4; codecs="av01.0.05M.08"'],
    ];
    const ms = window.MediaSource;
    const out = [];
    for (const [name, mime] of checks) {
      if (!ms?.isTypeSupported?.(mime)) continue;
      if (name.startsWith("hevc-") && !out.includes("hevc")) out.push("hevc");
      out.push(name);
    }
    return out.length ? out : ["h264"];
  }

  // Some browsers accept every level for a known codec. Only report a
  // ceiling if support changes from yes to no and stays there.
  function detectVideoLevels(codecs) {
    const ms = window.MediaSource;
    if (!ms?.isTypeSupported) return {};
    function ceiling(levels, codec) {
      let last, rejected = false;
      for (const level of levels) {
        if (ms.isTypeSupported(`video/mp4; codecs="${codec(level)}"`)) {
          if (rejected) return;
          last = level;
        } else {
          rejected = true;
        }
      }
      return rejected ? last : undefined;
    }
    const limits = {};
    if (codecs.includes("h264")) {
      limits.maxAvcLevelIdc = ceiling([31,32,40,41,42,50,51,52,60,61,62],
        level => "avc1.6400" + level.toString(16));
    }
    const hevc = [];
    for (const [profile, prefix] of [["hevc-main","1.6"],["hevc-main10","2.4"]]) {
      if (codecs.includes(profile)) {
        hevc.push(ceiling([93,120,123,150,153,156,180,183,186], level => `hvc1.${prefix}.L${level}.B0`));
      }
    }
    // A single registration field cannot represent different profile limits.
    if (hevc.length && hevc.every(level => level === hevc[0])) limits.maxHevcLevelIdc = hevc[0];
    if (codecs.includes("vp9")) {
      limits.maxVp9Level = ceiling([10,11,20,21,30,31,40,41,50,51,52,60,61,62],
        level => `vp09.00.${level}.08`);
    }
    if (codecs.includes("av1")) {
      limits.maxAv1LevelIdx = ceiling([0,1,4,5,8,9,12,13,14,15,16,17,18,19],
        level => `av01.0.${String(level).padStart(2,"0")}M.08`);
    }
    return limits;
  }

  function detectAudioCodecs() {
    const supports = type => window.MediaSource?.isTypeSupported?.(type);
    const mp4 = codec => supports(`audio/mp4; codecs="${codec}"`);
    const codecs = ["aac", "opus"];
    if (supports('audio/webm; codecs="vorbis"')) codecs.push("vorbis");
    if (mp4("mp4a.69") && mp4("mp4a.6B")) codecs.push("mp3");
    if (mp4("mp4a.40.5")) codecs.push("heaac");
    if (mp4("mp4a.67")) codecs.push("aac-mpeg2");
    if (mp4("ac-3")) codecs.push("ac3");
    if (mp4("ec-3")) codecs.push("eac3");
    if (mp4("fLaC")) codecs.push("flac");
    for (const profile of ["000","001","002"]) {
      for (const inner of ["Opus","fLaC","mp4a.40.2","ipcm"]) {
        const codec = `iamf.${profile}.${profile}.${inner}`;
        if (mp4(codec) || mp4(codec.toLowerCase())) codecs.push(codec.toLowerCase());
      }
    }
    return codecs;
  }

  function screenResolution() {
    const screen = window.screen;
    if (!screen?.width || !screen.height) return {width:1920,height:1080};
    // Screen dimensions use CSS pixels. Prefer the screen-specific ratio
    // when available because the window ratio also includes page zoom.
    const ratio = screen.devicePixelRatio || window.devicePixelRatio || 1;
    return {width:Math.round(screen.width * ratio),height:Math.round(screen.height * ratio)};
  }

  // Capture the browser API before Shaka installs codec-only fallbacks.
  const decodingInfo = navigator.mediaCapabilities?.decodingInfo?.bind(navigator.mediaCapabilities);

  async function detectDecoding(screen,query) {
    const queries = [];
    // AVC, HEVC, VP9 and AV1 levels for HD and UHD at 30 and 60 fps.
    for (const [width,height,framerate,bitrate,avc,hevc,vp9,av1] of [
      [1920,1080,30, 6000000,"28",120,40,"08"],
      [1920,1080,60, 8000000,"2a",123,41,"09"],
      [3840,2160,30,20000000,"33",150,50,"12"],
      [3840,2160,60,35000000,"34",153,51,"13"],
    ]) {
      if (width > screen.width || height > screen.height) continue;
      for (const codec of [`avc1.6400${avc}`,`hvc1.1.6.L${hevc}.B0`,`hvc1.2.4.L${hevc}.B0`,
        `vp09.00.${vp9}.08`,`av01.0.${av1}M.08`]) {
        const contentType = `video/mp4; codecs="${codec}"`;
        if (!window.MediaSource?.isTypeSupported?.(contentType)) continue;
        queries.push({codec,video:{contentType,width,height,framerate,bitrate}});
      }
    }
    const results = await Promise.all(queries.map(async ({codec,video})=>{
      const {supported,smooth,powerEfficient} = await query(video) ?? {};
      if (![supported,smooth,powerEfficient].every(value=>typeof value === "boolean")) return;
      const {width,height,framerate,bitrate} = video;
      return {codec,width,height,framerate,bitrate,supported,smooth,powerEfficient};
    }));
    return results.filter(Boolean);
  }

  async function detectHdr(query) {
    if (!window.matchMedia) return {};
    const matches = query => window.matchMedia(query).matches;
    if (!matches("(video-dynamic-range: high)") &&
        (matches("(video-dynamic-range: standard)") || !matches("(dynamic-range: high)"))) return {};

    const codecs = ["hvc1.2.4.L120.B0","hev1.2.4.L120.B0","vp09.02.40.10","av01.0.08M.10"]
      .filter(codec=>window.MediaSource?.isTypeSupported?.(`video/mp4; codecs="${codec}"`));
    const formats = [["hdr10","pq"],["hlg","hlg"]];
    async function probe(codec,transfer) {
      // Older MediaCapabilities implementations silently ignore HDR members.
      let checked = false;
      const video = {contentType:`video/mp4; codecs="${codec}"`,width:1920,height:1080,
        bitrate:6000000,framerate:30,colorGamut:"rec2020",
        get transferFunction() { checked = true; return transfer; }};
      if (transfer === "pq") video.hdrMetadataType = "smpteSt2086";
      const result = await query(video);
      return checked && result?.supported;
    }
    const checks = formats.map(async ([name,transfer]) => {
      const results = await Promise.all(codecs.map(codec=>probe(codec,transfer)));
      return [name,codecs.filter((_,i)=>results[i]).map(codec=>codec.split(".")[0])];
    });
    return Object.fromEntries((await Promise.all(checks)).filter(([,entries])=>entries.length));
  }

  async function probeVideo() {
    const maxResolution = screenResolution();
    if (!decodingInfo) return {maxResolution,hdrVideoCodecs:{},videoDecoding:[]};
    // Share one deadline but retain individual probes that finished on time.
    let timer;
    const deadline = new Promise(resolve=>{ timer = setTimeout(resolve,750); });
    async function query(video) {
      try {
        return await Promise.race([decodingInfo({type:"media-source",video}),deadline]);
      } catch {
        return undefined;
      }
    }
    try {
      const [hdrVideoCodecs,videoDecoding] = await Promise.all([
        detectHdr(query).catch(()=>({})),detectDecoding(maxResolution,query).catch(()=>[]),
      ]);
      return {maxResolution,hdrVideoCodecs,videoDecoding};
    } finally { clearTimeout(timer); }
  }

  function buildRegisterFrame({hdrVideoCodecs,maxResolution,videoDecoding}) {
    const videoCodecs = detectVideoCodecs();
    return {
      type: "register",
      player: {
        playerId: playerId(),
        name: "Browser",
        capabilities: {
          platform: "browser",
          emeProfiles: app.emeProfiles,
          preload: true,
          gaplessAudio: Boolean(window.AudioContext),
          playbackRateRange: [50, 200],
          trackControl: true,
          drm: app.drmSystems.map(system => ({system})),
          videoCodecs,
          ...detectVideoLevels(videoCodecs),
          audioCodecs: detectAudioCodecs(),
          maxResolution,
          videoDecoding,
          hdrFormats: Object.keys(hdrVideoCodecs),
          hdrVideoCodecs,
          frameRates: [24, 25, 30, 50, 60],
          subtitleFormats: ["vtt", "ttml"],
        },
      },
    };
  }

  // ---------------------------------------------------------------------------
  // DRM key system helpers
  // ---------------------------------------------------------------------------

  function toKeySystem(system) {
    const normalized = (system || "").trim().toLowerCase();
    if (!normalized) return null;
    if (normalized === "widevine" || normalized === "com.widevine.alpha") {
      return "com.widevine.alpha";
    }
    if (
      normalized === "clearkey" ||
      normalized === "org.w3.clearkey" ||
      normalized === "com.w3.clearkey"
    ) {
      return "org.w3.clearkey";
    }
    if (normalized === "playready" || normalized === "com.microsoft.playready") {
      return "com.microsoft.playready";
    }
    return system;
  }

  // ---------------------------------------------------------------------------
  // WebSocket send helpers
  // ---------------------------------------------------------------------------

  function canSend() {
    return app.ws !== null && app.ws.readyState === WebSocket.OPEN;
  }

  function wsSend(payload) {
    const json = JSON.stringify(payload);
    app.ws.send(json);
    const logPayload =
      payload.type === "settingsUpdate"
        ? {
            type: payload.type,
            requestId: payload.requestId,
            appKey: payload.appKey,
            expectedRevision: payload.expectedRevision,
            changedKeys: Object.keys(payload.changes),
          }
        : payload;
    pushLog("ws-send", ">> " + payload.type, logPayload);
  }

  function sendError(code, message) {
    if (!canSend() || app.activeSessionId === null) return;
    wsSend({
      type: "error",
      loadId: app.activeLoad?.media.loadId,
      sessionId: app.activeSessionId,
      code,
      message,
    });
  }

  function currentVideoInfo() {
    const {videoWidth:width, videoHeight:height} = videoEl;
    if (!app.activeLoad?.ready || audioQueue?.current || !width || !height) return;
    const track = app.player?.getVariantTracks().find(t => t.active);
    const dolby = /^(dvhe|dvh1|dvav|dva1|dav1)(\.|$)/i.test(track?.videoCodec);
    const hdrType = dolby ? "dv" : ["PQ","HLG"].includes(track?.hdr) ? "hdr" : "sdr";
    return {width,height,hdrType};
  }

  function sendStateReport(sessionId, playerState, idleReason = null, force = false, loadId = app.activeLoad?.media.loadId) {
    if (!canSend()) return;

    // Until Shaka has replaced the source, the element describes the previous load.
    const loading = playerState === "BUFFERING" && !app.activeLoad?.ready;
    const currentTime = loading ? (app.activeLoad?.media.startTime ?? 0) :
      audioQueue?.current ? audioPosition() :
      (Number.isFinite(videoEl.currentTime) ? videoEl.currentTime : 0);
    const duration = loading ? (app.activeLoad?.media.duration ?? null) : audioQueue?.current?.buffer.duration ??
      (Number.isFinite(videoEl.duration) ? videoEl.duration : null);
    const roundedTime = Math.round(currentTime * 10) / 10;
    const roundedDuration = duration === null ? "none" : String(Math.round(duration * 10) / 10);
    const ranges = videoEl.buffered;
    let bufferedUntil = audioQueue?.current?.buffer.duration;
    for (let i = 0; !loading && i < ranges.length; i++) {
      if (ranges.start(i) <= currentTime && currentTime <= ranges.end(i)) {
        bufferedUntil = ranges.end(i);
        break;
      }
    }
    const load = app.activeLoad;
    let live = load?.live;
    if (load?.ready && !live?.isLiveDone) {
      if (app.player?.isLive()) {
        const {start, end} = app.player.seekRange();
        if (Number.isFinite(start) && Number.isFinite(end) && start >= 0 && start <= end)
          load.live = live = {start, end, isMovingWindow: start > 0, isLiveDone: false};
      } else if (live) {
        // An event playlist can become static before playback reaches its end.
        live.isLiveDone = true;
        const end = app.player.seekRange().end;
        if (Number.isFinite(end) && end >= live.start) live.end = end;
        else if (duration !== null && duration >= live.start) live.end = duration;
      }
    }
    const videoInfo = playerState === "IDLE" ? undefined : currentVideoInfo();
    const finishedVideo = idleReason === "FINISHED" && app.activeLoad && !audioQueue?.current && videoEl.videoWidth;
    const quality = videoInfo || finishedVideo ? videoEl.getVideoPlaybackQuality?.() : null;
    const key = [sessionId, quality?.totalVideoFrames, quality?.droppedVideoFrames,
      quality?.corruptedVideoFrames, videoInfo?.width, videoInfo?.height, videoInfo?.hdrType,
      playerState, idleReason || "none", roundedTime, roundedDuration,
      bufferedUntil, live?.start, live?.end, live?.isLiveDone].join("|");

    if (!force && key === app.lastStateKey) return;

    app.lastStateKey = key;
    const payload = {
      type: "state",
      loadId,
      sessionId,
      playerState,
      currentTime,
      videoInfo,
      bufferedUntil,
    };
    if (quality) {
      const {totalVideoFrames,droppedVideoFrames,corruptedVideoFrames} = quality;
      payload.videoQuality = {totalVideoFrames,droppedVideoFrames,corruptedVideoFrames};
    }
    if (load?.ready && !audioQueue?.current && playerState !== "IDLE" && app.player?.getStats) {
      const stats = app.player.getStats();
      const metrics = {};
      for (const name of ["estimatedBandwidth","streamBandwidth","loadLatency","manifestTimeSeconds",
        "liveLatency","licenseTime","drmTimeSeconds","maxSegmentDuration"]) {
        const value = stats[name];
        if (Number.isFinite(value) && value >= 0) metrics[name] = value;
      }
      for (const name of ["gapsJumped","stallsDetected"]) {
        const value = stats[name];
        if (Number.isSafeInteger(value) && value >= 0) metrics[name] = value;
      }
      // Shaka appends choices for the lifetime of a load. Avoid sending the
      // same history on every time update.
      const history = stats.switchHistory;
      if (Array.isArray(history) && load.switchCount !== history.length) {
        load.switchCount = history.length;
        metrics.switchHistory = [];
        for (const {timestamp,type,fromAdaptation,bandwidth} of history.slice(-128)) {
          if (!Number.isFinite(timestamp) || typeof fromAdaptation !== "boolean") continue;
          if (type !== "text" && !(type === "variant" && Number.isFinite(bandwidth) && bandwidth >= 0)) continue;
          metrics.switchHistory.push({timestamp,type,fromAdaptation,bandwidth:type === "text" ? null : bandwidth});
        }
      }
      if (Object.keys(metrics).length) payload.metrics = metrics;
    }
    if (live) payload.liveSeekableRange = live;
    else if (duration !== null) payload.duration = duration;
    if (idleReason !== null) payload.idleReason = idleReason;

    wsSend(payload);
    stateEl.textContent =
      idleReason === null ? playerState : playerState + " (" + idleReason + ")";
  }

  function sendCurrentState(force = false) {
    if (app.activeSessionId === null || !app.activeLoad?.ready) return;

    // After ENDLIST, Chrome can retain an infinite MSE duration and stall
    // a few frames from the end. Require a fully buffered tail and sustained
    // starvation before treating that as EOF.
    const load = app.activeLoad;
    const buffered = videoEl.buffered;
    const time = videoEl.currentTime;
    if (load.live?.isLiveDone && !videoEl.paused && !videoEl.seeking &&
        videoEl.readyState < HTMLMediaElement.HAVE_FUTURE_DATA &&
        videoEl.duration === Infinity && Math.abs(load.live.end - time) < 0.2 &&
        buffered.length && buffered.start(buffered.length - 1) <= time &&
        Math.abs(buffered.end(buffered.length - 1) - load.live.end) < 0.01) {
      if (load.tail?.time !== time) load.tail = {time, since: performance.now()};
      if (performance.now() - load.tail.since >= 2000) {
        load.ready = false;
        videoEl.pause();
        sendStateReport(app.activeSessionId, "IDLE", "FINISHED", true);
        return;
      }
    } else load.tail = null;

    if (videoEl.ended) {
      sendStateReport(app.activeSessionId, "IDLE", "FINISHED", force);
      return;
    }
    if (videoEl.seeking) {
      sendStateReport(app.activeSessionId, "BUFFERING", null, force);
      return;
    }
    if (!videoEl.paused && videoEl.readyState < HTMLMediaElement.HAVE_FUTURE_DATA) {
      sendStateReport(app.activeSessionId, "BUFFERING", null, force);
      return;
    }

    const state = videoEl.paused ? "PAUSED" : "PLAYING";
    sendStateReport(app.activeSessionId, state, null, force);
  }

  // ---------------------------------------------------------------------------
  // UI helpers
  // ---------------------------------------------------------------------------

  function qualityKey(track) {
    return [track.height || 0, track.frameRate || 0, track.videoCodec || ""].join("|");
  }

  function audioKey(track) {
    return JSON.stringify([
      track.language || "und",
      track.label || "",
      Array.isArray(track.roles) ? track.roles : [],
    ]);
  }

  function setOptions(select, options, selectedValue) {
    select.replaceChildren();
    for (const option of options) {
      const element = document.createElement("option");
      element.value = option.value;
      element.textContent = option.label;
      select.appendChild(element);
    }
    if (options.some((option) => option.value === selectedValue)) {
      select.value = selectedValue;
    }
  }

  function settingsRequestId() {
    if (window.crypto && window.crypto.randomUUID) return window.crypto.randomUUID();
    app.settingsRequestSequence += 1;
    return "browser-settings-" + Date.now() + "-" + app.settingsRequestSequence;
  }

  function settingControl(setting, disabled) {
    let control;
    if (setting.kind === "choice") {
      control = document.createElement("select");
      for (const option of Array.isArray(setting.options) ? setting.options : []) {
        const optionEl = document.createElement("option");
        optionEl.value = option.value;
        optionEl.textContent = option.label;
        control.appendChild(optionEl);
      }
      control.value = String(setting.value);
    } else if (setting.kind === "boolean") {
      control = document.createElement("input");
      control.type = "checkbox";
      control.checked = setting.value === true;
      control.className = "settings-toggle-input";
    } else {
      control = document.createElement("input");
      control.type = setting.kind === "string" ? "text" : "number";
      if (setting.kind === "integer") control.step = "1";
      if (setting.kind === "number") control.step = "any";
      control.value = setting.value === null || setting.value === undefined ? "" : setting.value;
    }
    control.disabled = disabled;
    return control;
  }

  function settingValue(setting, control) {
    switch (setting.kind) {
      case "choice":
      case "string":
        return control.value;
      case "boolean":
        return control.checked;
      case "integer":
        return Number.parseInt(control.value, 10);
      case "number":
        return Number(control.value);
      default:
        return undefined;
    }
  }

  function submitSetting(appSettings, setting, value) {
    if (
      setting.writable === false ||
      !app.connected ||
      !app.settingsReady ||
      !canSend() ||
      app.pendingSettings.has(appSettings.appKey)
    ) return;
    if (value === undefined || (typeof value === "number" && !Number.isFinite(value))) return;

    const requestId = settingsRequestId();
    app.pendingSettings.set(appSettings.appKey, requestId);
    wsSend({
      type: "settingsUpdate",
      requestId,
      appKey: appSettings.appKey,
      expectedRevision: appSettings.revision,
      changes: { [setting.key]: value },
    });
    renderSettings();
  }

  function renderSetting(appSettings, setting, pending) {
    const row = document.createElement("form");
    row.className = "setting-row";

    const copy = document.createElement("div");
    copy.className = "setting-copy";
    const label = document.createElement("label");
    label.textContent = setting.label;
    copy.appendChild(label);
    if (setting.description) {
      const description = document.createElement("p");
      description.textContent = setting.description;
      copy.appendChild(description);
    }

    const actions = document.createElement("div");
    actions.className = "setting-actions";
    const supported = ["choice", "boolean", "string", "integer", "number"].includes(
      setting.kind,
    );
    if (!supported) {
      const unsupported = document.createElement("span");
      unsupported.className = "setting-unsupported";
      unsupported.textContent = "Unsupported type: " + setting.kind;
      actions.appendChild(unsupported);
    } else {
      const readOnly = setting.writable === false;
      const control = settingControl(
        setting,
        readOnly || !app.connected || !app.settingsReady || pending,
      );
      const controlId = "setting-" + appSettings.appKey + "-" + setting.key;
      control.id = controlId;
      label.htmlFor = controlId;

      if (setting.kind === "boolean") {
        const toggle = document.createElement("label");
        toggle.className = "settings-toggle";
        toggle.htmlFor = controlId;
        toggle.appendChild(control);
        const track = document.createElement("span");
        track.className = "settings-toggle-track";
        toggle.appendChild(track);
        actions.appendChild(toggle);
      } else {
        actions.appendChild(control);
      }

      const apply = document.createElement("button");
      apply.type = "submit";
      apply.className = "setting-apply";
      apply.textContent = "Apply";
      apply.disabled = readOnly || !app.connected || !app.settingsReady || pending;
      actions.appendChild(apply);

      const reset = document.createElement("button");
      reset.type = "button";
      reset.className = "setting-reset";
      reset.textContent = "Reset";
      reset.title = "Reset to " + String(setting.default);
      reset.disabled = readOnly || !app.connected || !app.settingsReady || pending;
      reset.addEventListener("click", () => submitSetting(appSettings, setting, null));
      actions.appendChild(reset);

      row.addEventListener("submit", (event) => {
        event.preventDefault();
        if (!row.reportValidity()) return;
        submitSetting(appSettings, setting, settingValue(setting, control));
      });
    }

    row.append(copy, actions);
    return row;
  }

  function renderSettings() {
    if (!settingsEl || !settingsStateEl) return;
    settingsStateEl.textContent = app.settingsReady
      ? "live"
      : app.connected
        ? "synchronizing"
        : "read only";
    settingsStateEl.dataset.connected = String(app.connected && app.settingsReady);
    settingsEl.replaceChildren();

    const configurableApps = app.settingsApps.filter(
      (appSettings) => Array.isArray(appSettings.settings) && appSettings.settings.length > 0,
    );
    if (configurableApps.length === 0) {
      const empty = document.createElement("p");
      empty.className = "settings-empty";
      if (!app.connected) empty.textContent = "Settings appear when the player connects.";
      else if (!app.settingsReady) empty.textContent = "Waiting for the settings catalog...";
      else empty.textContent = "No app settings are available for this player.";
      settingsEl.appendChild(empty);
      return;
    }

    for (const appSettings of configurableApps) {
      const pending = app.pendingSettings.has(appSettings.appKey);
      const section = document.createElement("section");
      section.className = "settings-app";

      const header = document.createElement("header");
      const heading = document.createElement("h3");
      heading.textContent = appSettings.displayName;
      const revision = document.createElement("span");
      revision.className = "settings-revision";
      revision.textContent = pending ? "updating" : "rev " + appSettings.revision;
      header.append(heading, revision);
      section.appendChild(header);

      for (const setting of Array.isArray(appSettings.settings) ? appSettings.settings : []) {
        section.appendChild(renderSetting(appSettings, setting, pending));
      }
      settingsEl.appendChild(section);
    }
  }

  function replaceSettingsSnapshot(message) {
    if (!Array.isArray(message.apps)) throw new Error("settings snapshot apps must be an array");
    app.settingsApps = message.apps;
    app.settingsReady = true;
    renderSettings();
  }

  function applySettingsResult(message) {
    const replacement = message.app;
    if (!replacement || typeof replacement.appKey !== "string") {
      throw new Error("settings result must include an app");
    }
    if (app.pendingSettings.get(replacement.appKey) !== message.requestId) {
      throw new Error("settings result does not match a pending request");
    }

    const index = app.settingsApps.findIndex((candidate) => candidate.appKey === replacement.appKey);
    if (index === -1) app.settingsApps.push(replacement);
    else app.settingsApps[index] = replacement;
    app.pendingSettings.delete(replacement.appKey);
    renderSettings();
  }

  function audioLabel(track) {
    if (track.label) return track.label;
    const language = track.language && track.language !== "und" ? track.language : "Unknown";
    const roles = Array.isArray(track.roles) ? track.roles.filter((role) => role !== "main") : [];
    return roles.length ? language + " (" + roles.join(", ") + ")" : language;
  }

  function forcedText(track) {
    return track.forced === true || track.roles?.includes("forced-subtitle") === true;
  }

  // Map stable Cast IDs to Shaka's per-load variant and text track IDs.
  async function prepareTracks(player, load) {
    const supplied = load.media.tracks || [];
    const tracks = new Map();
    const used = new Set(supplied.map(track => track.trackId));
    // Keep hidden IDs out of the positive range used by CAF createTrack().
    let nextId = 1, nextForced = -1;
    function bind(type, source, requested) {
      while (used.has(nextId)) nextId++;
      while (used.has(nextForced)) nextForced--;
      const track = requested || {
        type, trackId: type === "TEXT" && forcedText(source) ? nextForced-- : nextId++, name: source.label || undefined,
        language: source.language || "und", roles: source.roles || [],
      };
      if (type === "TEXT" && forcedText(source) && !track.roles?.includes("forced-subtitle")) {
        track.roles = [...(track.roles || []), "forced-subtitle"];
      }
      tracks.set(track.trackId, { track, source });
    }

    const audio = new Map();
    for (const variant of player.getVariantTracks()) {
      if (variant.audioId != null || variant.audioCodec) audio.set(audioKey(variant), variant);
    }
    for (const source of audio.values()) {
      const match = supplied.find(t => t.type === "AUDIO" && t.language === source.language &&
        !tracks.has(t.trackId));
      bind("AUDIO", source, match);
    }
    for (const source of player.getTextTracks()) {
      const match = supplied.find(t => t.type === "TEXT" && !t.trackContentId &&
        forcedText(t) === forcedText(source) &&
        t.language === source.language && !tracks.has(t.trackId));
      bind("TEXT", source, match);
    }
    load.tracks = tracks;
    await addSidecars(player, load, supplied);
  }

  async function addSidecars(player, load, supplied) {
    const tracks = load.tracks;
    for (const track of supplied) {
      if (track.type !== "TEXT" || !track.trackContentId) continue;
      if (load !== app.activeLoad) return;
      try {
        const source = await player.addTextTrackAsync(
          track.trackContentId, track.language || "und",
          track.subtype === "CAPTIONS" ? "captions" : "subtitles",
          track.trackContentType || "text/vtt", "", track.name || "",
        );
        if (load !== app.activeLoad) return;
        tracks.set(track.trackId, {track,source});
        // For progressive sources Shaka adds an HTML track. Chromium can
        // leave it disabled even after selecting it through the player.
        const native = Array.from(videoEl.querySelectorAll("track"))
          .find(node => node.src === track.trackContentId);
        if (native) tracks.get(track.trackId).native = native.track;
      } catch {
        pushLog("err", "Could not load a subtitle track");
      }
    }
  }

  function reportTracks() {
    const load = app.activeLoad;
    if (!load?.ready || !load.tracks || !canSend()) return;
    const variant = app.player.getVariantTracks().find(t => t.active);
    const text = app.player.isTextTrackVisible() && app.player.getTextTracks().find(t => t.active);
    const tracks = [];
    const activeTrackIds = [];
    for (const {track, source, native} of load.tracks.values()) {
      tracks.push(track);
      if (native ? native.mode === "showing" : track.type === "TEXT" ? text && source.id === text.id :
          variant && audioKey(source) === audioKey(variant)) activeTrackIds.push(track.trackId);
    }
    const key = JSON.stringify(activeTrackIds);
    if (load.lastTracks === key) return;
    load.lastTracks = key;
    app.ws.send(JSON.stringify({type: "tracks", sessionId: load.sessionId,
      loadId: load.media.loadId, tracks, activeTrackIds}));
  }

  const captionStyle = document.createElement("style");
  document.head.appendChild(captionStyle);
  function applyTracks(load) {
    const player = app.player;
    const style = load.media.textTrackStyle || {};
    const rules = [];
    for (const [field, css] of [["foregroundColor", "color"], ["backgroundColor", "background-color"]]) {
      if (/^#[0-9a-f]{6}([0-9a-f]{2})?$/i.test(style[field])) rules.push(css + ":" + style[field]);
    }
    if (Number.isFinite(style.fontScale)) {
      rules.push("font-size:" + Math.max(50, Math.min(300, style.fontScale * 100)) + "%");
    }
    captionStyle.textContent = "video::cue {" + rules.join(";") + "}";
    if (!Array.isArray(load.media.activeTrackIds)) return;
    const selected = load.media.activeTrackIds.map(id => load.tracks.get(id)).filter(Boolean);
    const audio = selected.find(entry => entry.track.type === "AUDIO");
    if (audio) {
      const variants = player.getVariantTracks();
      const current = variants.find(track => track.active);
      const target = variants.find(track => audioKey(track) === audioKey(audio.source) &&
        (!current || qualityKey(track) === qualityKey(current))) || audio.source;
      player.selectAudioLanguage(target.language || "und", target.roles?.[0] || "");
      player.selectVariantTrack(target, true, 2);
    }
    const text = selected.find(entry => entry.track.type === "TEXT");
    player.setTextTrackVisibility(Boolean(text));
    if (text) player.selectTextTrack(text.source);
    for (const entry of load.tracks.values()) {
      if (entry.native) entry.native.mode = entry === text ? "showing" : "disabled";
    }
    refreshTrackControls();
  }

  function refreshTrackControls() {
    const player = app.player;
    if (player === null) return;

    const variants = player.getVariantTracks();
    const activeVariant = variants.find((track) => track.active) || null;
    const qualities = new Map();
    for (const track of variants) {
      if (!track.height) continue;
      const key = qualityKey(track);
      if (!qualities.has(key)) qualities.set(key, track);
    }
    const qualityOptions = Array.from(qualities.entries())
      .sort((left, right) => {
        const a = left[1];
        const b = right[1];
        return b.height - a.height || (b.frameRate || 0) - (a.frameRate || 0);
      })
      .map(([key, track]) => {
        const fps = track.frameRate ? " " + Math.round(track.frameRate) + "fps" : "";
        const codec = track.videoCodec ? " " + track.videoCodec.split(".")[0].toUpperCase() : "";
        return { value: key, label: track.height + "p" + fps + codec };
      });
    qualityOptions.unshift({ value: "auto", label: "Auto" });
    const abrEnabled = player.getConfiguration().abr.enabled;
    setOptions(
      qualitySelectEl,
      qualityOptions,
      abrEnabled || activeVariant === null ? "auto" : qualityKey(activeVariant),
    );
    qualityControlEl.hidden = qualities.size <= 1;

    const audioTracks = new Map();
    for (const track of variants) {
      const key = audioKey(track);
      if (!audioTracks.has(key)) audioTracks.set(key, track);
    }
    const audioOptions = Array.from(audioTracks.entries())
      .map(([key, track]) => ({ value: key, label: audioLabel(track) }))
      .sort((left, right) => left.label.localeCompare(right.label));
    setOptions(audioSelectEl, audioOptions, activeVariant ? audioKey(activeVariant) : "");
    audioControlEl.hidden = audioTracks.size <= 1;

    const textTracks = player.getTextTracks().filter(track => !forcedText(track));
    const activeText = textTracks.find((track) => track.active) || null;
    const textOptions = [{ value: "off", label: "Off" }];
    for (const track of textTracks) {
      const generated = Array.isArray(track.roles) && track.roles.includes("caption");
      textOptions.push({
        value: String(track.id),
        label: track.label || (track.language || "Unknown") + (generated ? " (captions)" : ""),
      });
    }
    setOptions(
      textSelectEl,
      textOptions,
      player.isTextTrackVisible() && activeText ? String(activeText.id) : "off",
    );
    textControlEl.hidden = textTracks.length === 0;

    trackControlsEl.hidden =
      qualityControlEl.hidden && audioControlEl.hidden && textControlEl.hidden;
    reportTracks();
  }

  function resetTrackControls() {
    qualitySelectEl.replaceChildren();
    audioSelectEl.replaceChildren();
    textSelectEl.replaceChildren();
    qualityControlEl.hidden = true;
    audioControlEl.hidden = true;
    textControlEl.hidden = true;
    trackControlsEl.hidden = true;
  }

  qualitySelectEl.addEventListener("change", () => {
    const player = app.player;
    if (player === null) return;
    if (qualitySelectEl.value === "auto") {
      player.configure({ abr: { enabled: true } });
      refreshTrackControls();
      return;
    }

    const tracks = player.getVariantTracks();
    const active = tracks.find((track) => track.active) || null;
    const currentAudio = active ? audioKey(active) : null;
    const target =
      tracks.find(
        (track) => qualityKey(track) === qualitySelectEl.value && audioKey(track) === currentAudio,
      ) || tracks.find((track) => qualityKey(track) === qualitySelectEl.value);
    if (!target) return;
    player.configure({ abr: { enabled: false } });
    player.selectVariantTrack(target, true, 2);
    refreshTrackControls();
  });

  audioSelectEl.addEventListener("change", () => {
    const player = app.player;
    if (player === null) return;
    const tracks = player.getVariantTracks();
    const active = tracks.find((track) => track.active) || null;
    const currentQuality = active ? qualityKey(active) : null;
    const target =
      tracks.find(
        (track) => audioKey(track) === audioSelectEl.value && qualityKey(track) === currentQuality,
      ) || tracks.find((track) => audioKey(track) === audioSelectEl.value);
    if (!target) return;
    const role = Array.isArray(target.roles) ? target.roles[0] || "" : "";
    player.selectAudioLanguage(target.language || "und", role);
    player.selectVariantTrack(target, true, 2);
    refreshTrackControls();
  });

  textSelectEl.addEventListener("change", () => {
    const player = app.player;
    if (player === null) return;
    if (textSelectEl.value === "off") {
      player.setTextTrackVisibility(false);
      refreshTrackControls();
      return;
    }
    const track = player
      .getTextTracks()
      .find((candidate) => String(candidate.id) === textSelectEl.value);
    if (!track) return;
    player.selectTextTrack(track);
    player.setTextTrackVisibility(true);
    refreshTrackControls();
  });

  function resetSessionUi() {
    videoEl.controls = false;
    app.autoplayMuted = false;
    sessionEl.textContent = "-";
    titleEl.textContent = "Waiting for LOAD";
    subtitleEl.textContent =
      "Open this page on your playback device. It registers over /player.";
    stateEl.textContent = "IDLE";
    resetTrackControls();
  }

  function isAutoplayBlocked(error) {
    if (error && typeof error === "object" && "name" in error) {
      if (String(error.name) === "NotAllowedError") return true;
    }
    const message = error instanceof Error ? error.message : String(error);
    const normalized = message.toLowerCase();
    return normalized.includes("not allowed") || normalized.includes("permission");
  }

  async function safePlay(options = {}) {
    const load = app.activeLoad;
    const allowMutedFallback = Boolean(options.allowMutedFallback);
    try {
      await videoEl.play();
      return true;
    } catch (error) {
      if (app.activeLoad !== load) return false;
      if (allowMutedFallback && isAutoplayBlocked(error) && !videoEl.muted) {
        const originalMuted = videoEl.muted;
        videoEl.muted = true;
        try {
          await videoEl.play();
          app.autoplayMuted = true;
          pushLog("info", "Autoplay blocked with sound; resumed muted");
          return true;
        } catch {
          videoEl.muted = originalMuted;
        }
      }
      const message = error instanceof Error ? error.message : String(error);
      pushLog("err", "Playback start blocked: " + message);
      sendError("PLAYBACK_PLAY_FAILED", message);
      return false;
    }
  }

  // ---------------------------------------------------------------------------
  // DRM configuration
  // ---------------------------------------------------------------------------

  function configureDrm(player, stream) {
    const drm = stream.drm;
    app.eme.configure(player,stream);
    if (stream.eme) return true;
    player.configure({
      drm: { servers: {}, advanced: {}, clearKeys: {} },
      manifest: { dash: { keySystemsByURI: {} } },
    });

    if (!drm || !drm.licenseUrl) {
      pushLog("info", "  drm: none (clear content)");
      return true;
    }

    const keySystem = toKeySystem(drm.system);
    if (!keySystem) {
      pushLog("err", "  drm: unsupported key system: " + String(drm.system));
      return false;
    }

    pushLog("info", "  drm: " + keySystem);

    const servers = {};
    servers[keySystem] = drm.licenseUrl;
    const keySystemsByURI = {};
    if (keySystem === "org.w3.clearkey") {
      keySystemsByURI["urn:uuid:e2719d58-a985-b3c9-781a-b030af78d30e"] = "org.w3.clearkey";
    }

    player.configure({
      drm: { servers, advanced: {}, clearKeys: {} },
      manifest: { dash: { keySystemsByURI } },
    });
    return true;
  }

  // ---------------------------------------------------------------------------
  // Network request/response filters
  // ---------------------------------------------------------------------------

  function installNetworkFilters(player) {
    const net = player.getNetworkingEngine();
    if (!net) return;

    const RequestType = shaka.net.NetworkingEngine.RequestType;
    const TYPE_NAMES = {};
    TYPE_NAMES[RequestType.MANIFEST] = "MANIFEST";
    TYPE_NAMES[RequestType.SEGMENT] = "SEGMENT";
    TYPE_NAMES[RequestType.LICENSE] = "LICENSE";
    TYPE_NAMES[RequestType.APP] = "APP";
    TYPE_NAMES[RequestType.TIMING] = "TIMING";
    TYPE_NAMES[RequestType.SERVER_CERTIFICATE] = "SERVER_CERT";
    TYPE_NAMES[RequestType.KEY] = "KEY";
    TYPE_NAMES[RequestType.ADS] = "ADS";
    TYPE_NAMES[RequestType.CONTENT_STEERING] = "STEERING";

    net.registerRequestFilter(function (type, request) {
      if (type === RequestType.SEGMENT) return;
      const typeName = TYPE_NAMES[type] || String(type);
      const bodyLen = request.body ? request.body.byteLength : 0;
      pushLog("net", ">> " + typeName + " (" + bodyLen + "B)", {
        method: request.method || "GET",
        bodyLength: bodyLen,
      });
    });

    net.registerResponseFilter(function (type, response) {
      if (type === RequestType.SEGMENT) return;
      const typeName = TYPE_NAMES[type] || String(type);
      const dataLen = response.data ? response.data.byteLength : 0;
      const redirected = response.originalUri !== response.uri;
      pushLog("net", "<< " + typeName + " " + (response.status || "?") + " (" + dataLen + "B)" + (redirected ? " (redirect)" : ""));
    });
  }

  // ---------------------------------------------------------------------------
  // Player lifecycle
  // ---------------------------------------------------------------------------

  // Decode at most the active item and one successor. Both run on a single
  // audio clock so Cast round trips are outside the sample boundary.
  let audioQueue;
  async function decodeClip(context, stream, signal) {
    const response = await fetch(stream.url, {signal}).catch(error => {
      if (!stream.relayUrl || signal.aborted) throw error;
      return fetch(stream.relayUrl, {signal});
    });
    const length = Number(response.headers.get("Content-Length"));
    if (!response.ok || !(length > 0 && length <= 32 * 1024 * 1024)) {
      await response.body?.cancel();
      throw Error("Use streaming playback");
    }
    const bytes = await response.arrayBuffer();
    if (bytes.byteLength !== length || signal.aborted) throw Error("Incomplete audio");
    const buffer = await context.decodeAudioData(bytes);
    if (buffer.duration > 600 || buffer.numberOfChannels > 2) throw Error("Use streaming playback");
    return buffer;
  }

  function cancelClip() {
    const next = audioQueue?.next;
    if (!next) return;
    audioQueue.next = null;
    next.abort.abort();
    next.source?.stop();
  }

  function closeAudio() {
    if (!audioQueue) return;
    cancelClip();
    const queue = audioQueue;
    audioQueue = null;
    queue.abort.abort();
    queue.current?.source?.stop();
    void queue.context.close();
    if (videoEl.srcObject === queue.output.stream) videoEl.srcObject = null;
  }

  function audioPosition() {
    const {context, current} = audioQueue;
    return Math.max(0, Math.min(current.buffer.duration,
      current.offset + (context.currentTime - current.start) * current.rate));
  }

  function scheduleClip(queue, clip, start, offset, rate) {
    const source = queue.context.createBufferSource();
    source.buffer = clip.buffer;
    source.playbackRate.value = rate;
    source.connect(queue.output);
    Object.assign(clip, {source, start, offset, rate});
    source.onended = () => {
      if (audioQueue !== queue || clip.source !== source) return;
      if (queue.current !== clip) {
        clip.expired = true;
        return;
      }
      clip.finished = true;
      app.activeLoad.ready = false;
      sendStateReport(app.activeSessionId, "IDLE", "FINISHED", true);
      // Allow the media element to drain its last output block.
      setTimeout(() => {
        if (audioQueue === queue && queue.current === clip) closeAudio();
      }, queue.next?.source ? 5000 : 200);
    };
    source.start(start, offset);
  }

  function scheduleSuccessor(queue) {
    const {current, next, context} = queue;
    if (!next?.buffer || current.finished) return;
    next.source?.stop();
    const end = current.start + (current.buffer.duration - current.offset) / current.rate;
    next.source = null;
    if (end > context.currentTime) scheduleClip(queue, next, end, 0, current.rate);
  }

  function repositionAudio(offset, rate) {
    const {context, current} = audioQueue;
    current.source.stop();
    scheduleClip(audioQueue, current, context.currentTime, offset, rate);
    scheduleSuccessor(audioQueue);
  }

  async function loadAudio(command, player) {
    const {media} = command;
    const queue = audioQueue;
    if (queue?.current?.finished && queue.next?.source && !queue.next.expired &&
        queue.next.id === media.preloadId && media.startTime === 0) {
      queue.current = queue.next;
      queue.next = null;
      command.ready = true;
      sendCurrentState(true);
      return true;
    }
    closeAudio();
    if (!media.gapless || !media.autoplay || !window.AudioContext || media.duration > 600 ||
        media.tracks?.length) return false;
    let context, output;
    try {
      context = new AudioContext();
      output = context.createMediaStreamDestination();
    } catch {
      void context?.close();
      return false;
    }
    const active = {context, output, abort:new AbortController()};
    audioQueue = active;
    try {
      const buffer = await decodeClip(context, media.streams[0], active.abort.signal);
      if (audioQueue !== active) return true;
      await player.unload();
      if (audioQueue !== active) return true;
      videoEl.srcObject = active.output.stream;
      await videoEl.play();
      if (audioQueue !== active) return true;
      if (context.state !== "running") throw Error("Audio clock suspended");
      active.current = {buffer};
      scheduleClip(active, active.current, context.currentTime + 0.05, media.startTime, 1);
      command.ready = true;
      sendCurrentState(true);
      return true;
    } catch {
      if (audioQueue !== active) return true;
      closeAudio();
      return false;
    }
  }

  // A speculative manager belongs to this Shaka instance and one proxy URL.
  let pendingPreload;
  function cancelPreload() {
    const pending = pendingPreload;
    pendingPreload = null;
    if (pending) void pending.manager.then(manager => manager?.destroy()).catch(() => {});
  }

  function prepareNext(command) {
    if (command.sessionId !== app.activeSessionId) return;
    if (!command.media) {
      if (audioQueue?.next?.id === command.preloadId) cancelClip();
      if (pendingPreload?.id === command.preloadId) cancelPreload();
      return;
    }
    cancelPreload();
    const stream = command.media.streams[0];
    if (command.media.gapless) {
      const queue = audioQueue;
      if (!queue?.current || command.media.tracks?.length || command.media.duration > 600) return;
      cancelClip();
      const next = {id:command.preloadId, abort:new AbortController()};
      queue.next = next;
      void decodeClip(queue.context, stream, next.abort.signal).then(buffer => {
        if (queue.next !== next) return;
        next.buffer = buffer;
        scheduleSuccessor(queue);
      }).catch(() => { if (queue.next === next) queue.next = null; });
      return;
    }
    if (!app.player?.preload || !stream || stream.drm || stream.eme || app.eme?.attached || app.player.drmInfo()) return;
    const start = command.media.startTime;
    const manager = app.player.preload(stream.url, start, stream.contentType).catch(() => null);
    pendingPreload = {id: command.preloadId, url: stream.url, start, manager};
  }

  async function stopPlayback(sessionId, idleReason) {
    if (app.eme) app.eme.playing = null;
    closeAudio();
    cancelPreload();
    const loadId = app.activeLoad?.media.loadId;
    app.activeLoad = null;
    app.retrySegment = null;
    if (app.player !== null) {
      try {
        await app.player.unload();
      } catch {
        // ignore unload errors during teardown
      }
    }

    if (app.activeLoad) return;
    videoEl.pause();
    videoEl.controls = false;
    app.autoplayMuted = false;
    videoEl.removeAttribute("src");
    videoEl.load();
    app.lastStateKey = "";
    resetTrackControls();

    if (sessionId !== null) {
      sendStateReport(sessionId, "IDLE", idleReason, true, loadId);
    }
  }

  async function ensurePlayer() {
    if (app.player !== null) return app.player;

    shaka.polyfill.installAll();
    if (!shaka.Player.isBrowserSupported()) {
      throw new Error("This browser does not support required media APIs.");
    }

    const player = new shaka.Player();
    await player.attach(videoEl);

    player.addEventListener("error", (event) => {
      const detail = event && event.detail ? event.detail : null;
      if (app.retrySegment?.(detail)) {
        event.preventDefault();
        return;
      }
      const formatted = formatShakaError(detail);
      pushLog("err", "Shaka error: " + formatted);
      const code = detail && typeof detail.code === "number" ? detail.code : "unknown";
      const message = formatted;
      sendError("SHAKA_" + String(code), message);
    });
    for (const eventName of [
      "trackschanged",
      "variantchanged",
      "textchanged",
      "texttrackvisibility",
    ]) {
      player.addEventListener(eventName, refreshTrackControls);
    }

    for (const name of ["adaptation","variantchanged","textchanged"]) {
      player.addEventListener(name, () => sendCurrentState(true));
    }

    installNetworkFilters(player);
    app.player = player;
    return player;
  }

  // ---------------------------------------------------------------------------
  // Load handler
  // ---------------------------------------------------------------------------

  function displayText(value) {
    const text = typeof value === "string" ? value.trim() : "";
    return /^(?:[a-z][a-z0-9+.-]*:\/\/|\/\/|data:|blob:)/i.test(text) ? "" : text;
  }

  function displayMetadata(media) {
    const type = displayText(media.streams[0].contentType);
    const kind = type.split("/")[0];
    const label = kind === "audio" || kind === "video" ? kind : "media";
    titleEl.textContent = displayText(media.title) || "Untitled " + label;
    subtitleEl.textContent = displayText(media.subtitle) || type;
  }

  async function handleLoad(command) {
    const media = command.media;
    const streams = media && Array.isArray(media.streams) ? media.streams : [];
    if (streams.length === 0) {
      pushLog("err", "Load rejected: no streams in command");
      sendError("PLAYBACK_INVALID_LOAD", "Missing streams in load command.");
      return;
    }

    const firstStream = streams[0];
    const firstUrl =
      firstStream && typeof firstStream.url === "string" ? firstStream.url : "";
    if (!firstUrl) {
      pushLog("err", "Load rejected: first stream has no URL");
      sendError("PLAYBACK_INVALID_LOAD", "First stream has no URL.");
      return;
    }

    const previousSessionId = app.activeSessionId;
    if (previousSessionId !== null && previousSessionId !== command.sessionId) {
      await stopPlayback(previousSessionId, "INTERRUPTED");
    }

    if (pendingPreload && (firstStream.eme || pendingPreload.url !== firstUrl ||
        pendingPreload.start !== media.startTime)) cancelPreload();
    app.activeSessionId = command.sessionId;
    // A relay retry copies the prior command, but starts a new player load.
    command.switchCount = undefined;
    command.ready = false;
    app.activeLoad = command;
    app.retrySegment = null;
    app.lastStateKey = "";
    app.autoplayMuted = false;
    videoEl.controls = true;
    videoEl.muted = false;
    sessionEl.textContent = command.sessionId;
    displayMetadata(media);

    try {
      const player = await ensurePlayer();
      await app.eme.changes;
      if (app.activeLoad !== command) return;
      if (await loadAudio(command, player) || app.activeLoad !== command) return;
      sendStateReport(command.sessionId, "BUFFERING", null, true);
      // A null start lets Shaka choose the live edge instead of the DVR window start.
      const startTime = media.streamType === "LIVE" && media.startAtLiveEdge !== false && !media.startTime ? null :
        Number.isFinite(media.startTime) ? media.startTime : 0;

      pushLog("info", "Loading " + streams.length + " stream(s), startTime=" + startTime);

      let loaded = false;
      let lastErrorMessage = "No stream candidates could be loaded.";

      for (let i = 0; i < streams.length; i += 1) {
        const stream = streams[i];
        const streamUrl = stream && typeof stream.url === "string" ? stream.url : "";
        if (!streamUrl) continue;

        const streamType =
          stream && typeof stream.contentType === "string" ? stream.contentType : "";
        const drm = stream && typeof stream === "object" ? stream.drm || null : null;

        pushLog("info", "Stream " + (i + 1) + "/" + streams.length + ": " + (streamType || "(no mime)"), {
          contentType: streamType,
          drmSystem: drm && typeof drm.system === "string" ? drm.system : null,
        });

        // The receiver already fetches ahead for rolling media. A second
        // speculative iterator can fall behind and refetch evicted segments.
        // Restore the player default when switching back to ordinary streams.
        player.configure({streaming: {segmentPrefetchLimit: stream.receiverBuffered ? 0 : undefined}});
        if (!configureDrm(player, stream)) {
          lastErrorMessage = "Unsupported DRM key system for stream " + (i + 1);
          pushLog("err", lastErrorMessage);
          continue;
        }

        // A segment can fail after load() has resolved. Claim the retry
        // synchronously so a second failing segment cannot restart it.
        app.retrySegment = (error) => {
          if (!stream.relayUrl || error?.code !== 1002 ||
              error.data?.[2] !== shaka.net.NetworkingEngine.RequestType.SEGMENT ||
              app.activeLoad !== command) return false;
          app.retrySegment = null;
          const retry = {
            ...command,
            media: {
              ...media,
              startTime: videoEl.currentTime || startTime,
              autoplay: loaded && videoEl.currentTime > 0 ? !videoEl.paused : media.autoplay,
              streams: [{...stream, url: stream.relayUrl, relayUrl: null}, ...streams.slice(i + 1)],
            },
          };
          void handleLoad(retry);
          return true;
        };
        try {
          const pending = pendingPreload;
          const manager = pending?.url === streamUrl ? await pending.manager : null;
          if (app.activeLoad !== command) return;
          if (pending === pendingPreload) pendingPreload = null;
          if (manager) {
            try {
              await player.load(manager, startTime);
            } catch {
              if (app.activeLoad !== command) return;
              await player.load(streamUrl, startTime, streamType || undefined);
            }
          } else {
            await player.load(streamUrl, startTime, streamType || undefined);
          }
          if (app.activeLoad !== command) return;
          if (stream.eme && !app.eme.matches(stream.eme)) throw new Error("MediaKeys detached");
          pushLog("info", "Stream " + (i + 1) + " loaded OK");
          refreshTrackControls();
          loaded = true;
          break;
        } catch (error) {
          if (app.activeLoad !== command || app.retrySegment?.(error)) return;
          app.retrySegment = null;
          const detail = error && typeof error === "object" && "code" in error ? error : null;
          if (detail) {
            lastErrorMessage = formatShakaError(detail);
            pushLog("err", "Stream " + (i + 1) + " failed: " + lastErrorMessage);
          } else {
            lastErrorMessage = "Stream load failed";
            pushLog("err", "Stream " + (i + 1) + " failed: " + lastErrorMessage);
          }
        }
      }

      if (!loaded) throw new Error(lastErrorMessage);
      await prepareTracks(player, command);
      if (app.activeLoad !== command) return;
      player.trickPlay(media.playbackRate || 1, false);
      applyTracks(command);
      command.ready = true;
      refreshTrackControls();

      if (media.autoplay === false) {
        videoEl.pause();
        sendStateReport(command.sessionId, "PAUSED", null, true);
        return;
      }

      const started = await safePlay({ allowMutedFallback: true });
      if (app.activeLoad !== command) return;
      sendStateReport(command.sessionId, started ? "PLAYING" : "PAUSED", null, true);
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      if (app.activeLoad !== command) return;
      pushLog("err", "Load failed: " + message);
      sendError("PLAYBACK_LOAD_FAILED", message);
    }
  }

  // ---------------------------------------------------------------------------
  // Command dispatch
  // ---------------------------------------------------------------------------

  async function handleCommand(command) {
    if (!command || typeof command.type !== "string") return;

    switch (command.type) {
      case "settingsSnapshot":
        pushLog(
          "ws-recv",
          "<< settingsSnapshot (" + (Array.isArray(command.apps) ? command.apps.length : 0) + " apps)",
        );
        try {
          replaceSettingsSnapshot(command);
        } catch (error) {
          pushLog("err", error instanceof Error ? error.message : String(error));
        }
        break;
      case "settingsUpdateResult":
        pushLog(
          "ws-recv",
          "<< settingsUpdateResult " + String(command.status || "unknown"),
        );
        try {
          applySettingsResult(command);
        } catch (error) {
          pushLog("err", error instanceof Error ? error.message : String(error));
        }
        break;
      case "preload":
        prepareNext(command);
        break;
      case "load":
        pushLog("ws-recv", "<< load", {
          type: command.type,
          sessionId: command.sessionId,
          streamCount:
            command.media && Array.isArray(command.media.streams) ? command.media.streams.length : 0,
        });
        await handleLoad(command);
        break;
      case "rate":
        if (command.sessionId !== app.activeSessionId || !app.activeLoad) return;
        app.activeLoad.media.playbackRate = command.playbackRate;
        if (audioQueue?.current) repositionAudio(audioPosition(), command.playbackRate);
        else if (app.activeLoad.ready) app.player.trickPlay(command.playbackRate, false);
        break;
      case "tracks": {
        const load = app.activeLoad;
        if (command.sessionId !== app.activeSessionId || !load) return;
        load.media.activeTrackIds = command.activeTrackIds;
        load.media.textTrackStyle = command.textTrackStyle;
        if (command.addedTracks?.length) {
          (load.media.tracks ??= []).push(...command.addedTracks);
          if (load.ready) {
            await addSidecars(app.player, load, command.addedTracks);
            if (load !== app.activeLoad) return;
          }
        }
        if (load.ready) applyTracks(load);
        break;
      }
      case "metadata": {
        if (command.sessionId !== app.activeSessionId || !app.activeLoad) return;
        const { title, subtitle, images } = command;
        Object.assign(app.activeLoad.media, { title, subtitle, images });
        displayMetadata(app.activeLoad.media);
        break;
      }
      case "play":
        pushLog("ws-recv", "<< play", command);
        if (command.sessionId !== app.activeSessionId) return;
        if (await safePlay({ allowMutedFallback: true })) {
          sendStateReport(command.sessionId, "PLAYING", null, true);
        }
        break;
      case "pause":
        pushLog("ws-recv", "<< pause", command);
        if (command.sessionId !== app.activeSessionId) return;
        videoEl.pause();
        sendStateReport(command.sessionId, "PAUSED", null, true);
        break;
      case "seek":
        pushLog("ws-recv", "<< seek position=" + command.position, command);
        if (command.sessionId !== app.activeSessionId) return;
        if (Number.isFinite(command.position)) {
          if (audioQueue?.current) repositionAudio(command.position, audioQueue.current.rate);
          else videoEl.currentTime = command.position;
        }
        sendCurrentState(true);
        break;
      case "stop":
        pushLog("ws-recv", "<< stop", command);
        if (command.sessionId !== app.activeSessionId) return;
        {
          const sessionId = app.activeSessionId;
          await stopPlayback(sessionId, "CANCELLED");
          if (app.activeLoad) return;
          app.activeSessionId = null;
          resetSessionUi();
        }
        break;
      case "volume":
        pushLog("ws-recv", "<< volume level=" + command.level + " muted=" + command.muted, command);
        if (command.sessionId !== app.activeSessionId) return;
        if (Number.isFinite(command.level)) {
          videoEl.volume = Math.max(0, Math.min(1, command.level));
        }
        videoEl.muted = Boolean(command.muted);
        if (!videoEl.muted) app.autoplayMuted = false;
        sendCurrentState(true);
        break;
      default:
        pushLog("ws-recv", "<< " + command.type + " (unhandled)", command);
        break;
    }
  }

  // ---------------------------------------------------------------------------
  // WebSocket connection
  // ---------------------------------------------------------------------------

  async function connectWebSocket() {
    const video = await probeVideo();
    const url = wsUrl();
    const socket = new WebSocket(url);
    app.ws = socket;
    const eme = new BrowserEme(videoEl,app.emeProfiles,frame => {
      if (socket.readyState === WebSocket.OPEN) socket.send(JSON.stringify(frame));
    });
    app.eme = eme;
    setConnected(false);

    function reportDisplay() {
      if (socket.readyState === WebSocket.OPEN) {
        socket.send(JSON.stringify({type: "display", activeInput: !document.hidden}));
      }
    }
    socket.addEventListener("open", () => {
      pushLog("info", "WebSocket connected: " + url);
      try {
        socket.send(JSON.stringify(buildRegisterFrame(video)));
        reportDisplay();
        document.addEventListener("visibilitychange", reportDisplay);
      } catch (err) {
        pushLog("err", "Failed to send register frame: " + err);
      }
      setConnected(true);
    });

    socket.addEventListener("message", (event) => {
      if (typeof event.data !== "string") return;
      try {
        const command = JSON.parse(event.data);
        if (command.type === "eme" || command.type === "emeRelease") {
          void eme.handle(command).catch(() => pushLog("err","EME command failed"));
          return;
        }
        void handleCommand(command).catch((error) => {
          pushLog("err", "Command failed: " + (error instanceof Error ? error.message : String(error)));
        });
      } catch {
        pushLog("err", "Malformed WS payload");
      }
    });

    socket.addEventListener("error", () => {
      socket.close();
    });

    socket.addEventListener("close", async () => {
      document.removeEventListener("visibilitychange", reportDisplay);
      await eme.dispose();
      cancelClip();
      cancelPreload();
      if (app.ws === socket) app.ws = null;
      setConnected(false);
      pushLog("info", "WebSocket disconnected, reconnecting in 1.5s...");

      if (app.reconnectTimer !== null) return;
      app.reconnectTimer = window.setTimeout(() => {
        app.reconnectTimer = null;
        connectWebSocket();
      }, 1500);
    });
  }

  // ---------------------------------------------------------------------------
  // Video element events
  // ---------------------------------------------------------------------------

  function bindVideoEvents() {
    videoEl.addEventListener("playing", () => {
      if (audioQueue?.current) void audioQueue.context.resume();
      sendCurrentState(true);
    });
    videoEl.addEventListener("pause", () => {
      if (audioQueue?.current) void audioQueue.context.suspend();
      sendCurrentState(true);
    });
    videoEl.addEventListener("resize", () => sendCurrentState());
    videoEl.addEventListener("waiting", () => sendCurrentState(true));
    videoEl.addEventListener("seeking", () => sendCurrentState(true));
    videoEl.addEventListener("seeked", () => sendCurrentState(true));
    videoEl.addEventListener("ended", () => {
      if (app.activeSessionId === null || !app.activeLoad?.ready) return;
      app.activeLoad.ready = false;
      sendStateReport(app.activeSessionId, "IDLE", "FINISHED", true);
    });
  }

  // ---------------------------------------------------------------------------
  // Initialization
  // ---------------------------------------------------------------------------

  async function init() {
    resetSessionUi();
    bindVideoEvents();

    const isSecure = window.isSecureContext;
    pushLog("info", "Origin: " + window.location.origin + " | secure=" + isSecure + " | " + navigator.userAgent);
    if (!isSecure) {
      pushLog("err", "NOT a secure context -- EME/DRM requires HTTPS or localhost/127.0.0.1");
    }

    try {
      await ensurePlayer();
      pushLog("info", "Shaka " + shaka.Player.version + " initialized");
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      titleEl.textContent = "Player initialization failed";
      subtitleEl.textContent = message;
      pushLog("err", message);
      return;
    }

    // Bound discovery only. Playback and license operations may take longer.
    let timer;
    const deadline = new Promise(resolve=>{ timer = setTimeout(resolve,5000); });
    try {
      const support = await Promise.race([shaka.Player.probeSupport(),deadline]);
      if (!support) throw new Error("DRM discovery timed out");
      const drm = support.drm || {};
      const systems = Object.keys(drm);
      app.drmSystems = systems.filter(ks => drm[ks]);
      app.emeProfiles = await BrowserEme.profiles(app.drmSystems,deadline);
      if (systems.length === 0) {
        pushLog("err", "DRM support: NONE");
      } else {
        const summary = systems
          .filter(function (ks) { return drm[ks]; })
          .join(", ");
        const unsupported = systems
          .filter(function (ks) { return !drm[ks]; })
          .join(", ");
        pushLog("info", "DRM supported: " + (summary || "none"));
        if (unsupported) pushLog("info", "DRM unavailable: " + unsupported);
      }
    } catch {
      pushLog("err", "DRM discovery failed or timed out");
    } finally { clearTimeout(timer); }

    connectWebSocket();
    window.setInterval(() => sendCurrentState(false), 1000);
  }

  void init();
})();
