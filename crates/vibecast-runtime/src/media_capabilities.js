// Shared by windows and workers. A query never opens a decoder or CDM.
globalThis.__installDecodingInfo = ({trackMime,canDisplay,videoPrediction,mse,output},NavigatorType,worker) => {
  const caps = JSON.parse(output);
  const hdr = new Set(caps.hdr);
  function choice(value, options) {
    value = String(value);
    if (!options.includes(value)) throw TypeError("Invalid media configuration");
    return value;
  }
  function track(input, kind, type) {
    const contentType = String(input.contentType);
    const [mime,codec] = trackMime(contentType,kind) ?? [];
    if (!mime) throw TypeError("Expected a single track content type");
    const config = {contentType};
    if (kind === "video") {
      for (const key of ["width","height","bitrate","framerate"]) {
        if (input[key] === undefined) throw TypeError("Missing video parameter");
        config[key] = Number(input[key]);
      }
      if (!Number.isFinite(config.framerate) || config.framerate <= 0) throw TypeError("Invalid frame rate");
      if (input.hasAlphaChannel !== undefined) config.hasAlphaChannel = !!input.hasAlphaChannel;
      for (const [key,options] of [
        ["colorGamut",["srgb","p3","rec2020"]],
        ["transferFunction",["srgb","hlg","pq"]],
        ["hdrMetadataType",["smpteSt2086","smpteSt2094-10","smpteSt2094-40"]],
      ]) {
        if (input[key] !== undefined) {
          if (type === "webrtc") throw TypeError("Invalid WebRTC parameter");
          config[key] = choice(input[key],options);
        }
      }
    } else {
      if (input.channels !== undefined) config.channels = String(input.channels);
      if (input.samplerate !== undefined) config.samplerate = Number(input.samplerate);
      if (input.bitrate !== undefined) config.bitrate = Number(input.bitrate);
      if (input.spatialRendering !== undefined) {
        if (type === "webrtc") throw TypeError("Invalid WebRTC parameter");
        config.spatialRendering = !!input.spatialRendering;
      }
    }
    const supported = type !== "webrtc" && (kind !== "video" || displaySupports(config,codec)) &&
      canDisplay(mime,undefined,config.width,config.height,config.framerate) &&
      (type !== "media-source" || mse(mime));
    return {config,supported,codec,mime};
  }

  function displaySupports(video,codec) {
    // Older players only report output formats. When a codec list exists
    // for a format, only the probed ten-bit profiles qualify.
    function supports(format) {
      if (!hdr.has(format)) return false;
      const entries = caps.hdrVideoCodecs?.[format];
      if (!entries) return true;
      const [entry,profile,,depth] = codec.split(".");
      if (!entries.includes(entry)) return false;
      switch (entry) {
        case "hvc1": case "hev1": return profile === "2";
        case "vp09": return profile === "02" && depth === "10";
        case "av01": return profile === "0" && depth === "10";
        default: return true;
      }
    }
    if (!(video.width > 0 && video.height > 0) || video.hasAlphaChannel) return false;
    if (video.colorGamut && video.colorGamut !== "srgb" && !hdr.size) return false;
    if (video.transferFunction === "hlg") return !video.hdrMetadataType && supports("hlg");
    if (video.transferFunction === "srgb" && video.hdrMetadataType) return false;
    switch (video.hdrMetadataType) {
      case "smpteSt2086": return supports("hdr10") || supports("hdr10+");
      case "smpteSt2094-40": return supports("hdr10+");
      case "smpteSt2094-10": return false;
      default: return video.transferFunction !== "pq" || supports("hdr10") || supports("hdr10+");
    }
  }

  function keyConfiguration(input) {
    if (input?.keySystem === undefined) throw TypeError("Missing key system");
    const keys = {keySystem:String(input.keySystem),initDataType:String(input.initDataType ?? "")};
    for (const name of ["persistentState","distinctiveIdentifier"])
      keys[name] = choice(input[name] === undefined ? "optional" : input[name],["required","optional","not-allowed"]);
    if (input.sessionTypes !== undefined) {
      if (typeof input.sessionTypes?.[Symbol.iterator] !== "function" || typeof input.sessionTypes === "string")
        throw TypeError("Invalid session types");
      keys.sessionTypes = Array.from(input.sessionTypes,String);
    }
    for (const kind of ["audio","video"]) {
      const track = input[kind];
      if (track === undefined) continue;
      if (track != null && typeof track !== "object") throw TypeError("Invalid key system track");
      keys[kind] = {robustness:String(track?.robustness ?? ""),
        encryptionScheme:track?.encryptionScheme == null ? null : String(track.encryptionScheme)};
    }
    return keys;
  }

  // Preserve the single joint audio/video decision and document policy from EME.
  async function access(keys, configuration) {
    if (!keys?.keySystem || configuration.type === "webrtc") throw TypeError("Invalid key system");
    const request = {initDataTypes:keys.initDataType ? [keys.initDataType] : [],
      distinctiveIdentifier:keys.distinctiveIdentifier,persistentState:keys.persistentState,
      sessionTypes:keys.sessionTypes};
    for (const kind of ["audio","video"]) {
      if (keys[kind] !== undefined && !configuration[kind]) throw TypeError("Missing encrypted track");
      if (configuration[kind]) request[kind+"Capabilities"] = [{
        contentType:configuration[kind].contentType,
        robustness:keys[kind]?.robustness,encryptionScheme:keys[kind]?.encryptionScheme,
      }];
    }
    if (worker) throw new DOMException("Encrypted queries require a window","InvalidStateError");
    if (!isSecureContext) throw new DOMException("Insecure context","SecurityError");
    try {
      return await navigator.requestMediaKeySystemAccess(keys.keySystem,[request]);
    } catch (e) {
      if (e.name !== "NotSupportedError") throw e;
      return null;
    }
  }

  class MediaCapabilities {
    constructor() { throw TypeError("Illegal constructor"); }
    get [Symbol.toStringTag]() { return "MediaCapabilities"; }
    async decodingInfo(input) {
      if (this !== instance) throw TypeError("Invalid MediaCapabilities receiver");
      const type = choice(input.type,["file","media-source","webrtc"]);
      const configuration = {type};
      let supported = true, prediction;
      for (const kind of ["audio","video"]) {
        if (input[kind] === undefined) continue;
        const result = track(input[kind],kind,type);
        configuration[kind] = result.config;
        supported &&= result.supported;
        // The player sampled clear SDR MSE. File, encrypted and HDR
        // playback may use an entirely different decoder path.
        if (kind === "video" && type === "media-source" && result.mime.startsWith("video/mp4;") &&
            input.keySystemConfiguration === undefined && !result.config.hdrMetadataType &&
            !result.config.transferFunction && !result.config.colorGamut) {
          const {width,height,framerate,bitrate} = result.config;
          prediction = videoPrediction(result.codec,width,height,framerate,bitrate);
          supported &&= prediction?.supported !== false;
        }
      }
      const {audio,video} = configuration;
      if (!audio && !video) throw TypeError("No media tracks");
      supported &&= !audio?.spatialRendering || caps.spatial;
      let keySystemAccess = null;
      if (input.keySystemConfiguration !== undefined) {
        const keys = configuration.keySystemConfiguration = keyConfiguration(input.keySystemConfiguration);
        keySystemAccess = await access(keys,configuration);
        supported &&= !!keySystemAccess;
      }
      const smooth = supported && (prediction?.smooth ?? (!video || caps.frameRatesKnown));
      const powerEfficient = supported && !!prediction?.powerEfficient;
      return {configuration,supported,smooth,powerEfficient,keySystemAccess:supported ? keySystemAccess : null};
    }
  }
  __exposeMedia(MediaCapabilities);
  const instance = Object.create(MediaCapabilities.prototype);
  Object.defineProperty(NavigatorType.prototype,"mediaCapabilities",{
    configurable:true,enumerable:true,get() {
      if (this !== navigator) throw TypeError("Invalid Navigator receiver");
      return instance;
    },
  });
};
