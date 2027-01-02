// The bridge bundles this file before player.js. Each socket owns a separate
// set of document handles. Never log operation payloads or native error text.
class BrowserEme {
  static async profiles(systems,deadline) {
    if (!globalThis.isSecureContext || !navigator.requestMediaKeySystemAccess) return [];
    const profiles = [];
    const temporary = {
      initDataTypes:["cenc","keyids"], sessionTypes:["temporary"],
      distinctiveIdentifier:"not-allowed", persistentState:"not-allowed",
    };
    // Key system support alone does not establish that the generated
    // DASH stream can be appended to this browser's SourceBuffers.
    const capabilities = (kind, codecs) => codecs
      .map(codec => `${kind}/mp4; codecs="${codec}"`)
      .filter(type => globalThis.MediaSource?.isTypeSupported?.(type))
      .flatMap(contentType => ["cenc","cbcs","cbcs-1-9"].map(encryptionScheme =>
        ({contentType,encryptionScheme})));
    const videoCapabilities = capabilities("video", [
      "avc1.4d401e","avc1.4d401f","avc1.640028","avc1.640029","avc1.64002a",
      "vp09.00.10.08","vp09.00.20.08","av01.0.05M.08",
      ...["40","41","50","51"].flatMap(level => [`vp09.00.${level}.08`,`vp09.02.${level}.10`]),
      ...["08","09","12","13"].flatMap(level => [`av01.0.${level}M.08`,`av01.0.${level}M.10`]),
      ...["hvc1","hev1"].flatMap(entry => ["1.6","2.4"].flatMap(profile =>
        [93,120,150,153].map(level => `${entry}.${profile}.L${level}.B0`))),
    ]);
    const audioCapabilities = capabilities("audio", ["mp4a.40.2","opus","ac-3","ec-3"]);
    if (!videoCapabilities.length && !audioCapabilities.length) return [];
    const software = ["SW_SECURE_DECODE","SW_SECURE_CRYPTO"];
    const hardware = ["HW_SECURE_ALL","HW_SECURE_DECODE","HW_SECURE_CRYPTO"];
    const expand = (caps,levels) => [
      ...levels.flatMap(robustness=>caps.map(c=>({...c,robustness}))),...caps,
    ];
    for (const keySystem of systems) {
      // Keep software and hardware probes separate. A CDM may exclude
      // incompatible capabilities after selecting the first supported one.
      const groups = keySystem === "com.widevine.alpha" ? [[],software,hardware] : [[]];
      for (const group of groups) {
        if (profiles.length === 32) return profiles;
        const video = expand(videoCapabilities,group);
        // Secure video may be supported alongside software audio.
        const audio = expand(audioCapabilities,group === hardware ? [...hardware,...software] : group);
        const candidates = [];
        if (video.length && audio.length)
          candidates.push({...temporary,videoCapabilities:video,audioCapabilities:audio});
        if (audio.length) candidates.push({...temporary,audioCapabilities:audio});
        if (video.length) candidates.push({...temporary,videoCapabilities:video});
        const probe = async options => {
          const request = navigator.requestMediaKeySystemAccess(keySystem,options);
          const access = await (deadline ? Promise.race([request,deadline]) : request);
          if (!access) return null;
          const configuration = access.getConfiguration();
          const accepted = [...(configuration.audioCapabilities || []),...(configuration.videoCapabilities || [])];
          if (BrowserEme.temporary(configuration) && accepted.length &&
              (!group.length || accepted.some(c=>group.includes(c.robustness)))) {
            profiles.push({keySystem,configuration});
          }
          return configuration;
        };
        try {
          const selected = await probe(candidates);
          if (!selected || profiles.length === 32) return profiles;
          // EME stops at the first viable candidate. An audio-only grant
          // leaves the final video-only candidate untested.
          if (video.length && selected.audioCapabilities?.length && !selected.videoCapabilities?.length) {
            if (!await probe([{...temporary,videoCapabilities:video}])) return profiles;
          }
        } catch {
          // Other robustness levels may still be supported.
        }
      }
    }
    return profiles;
  }

  static temporary(config) {
    return config.persistentState === "not-allowed" && config.distinctiveIdentifier === "not-allowed" &&
      config.sessionTypes.length === 1 && config.sessionTypes[0] === "temporary";
  }

  // Native negotiation may succeed after filtering out an entry that
  // the receiver already saw in MediaKeySystemAccess.getConfiguration().
  static granted(request,actual) {
    return BrowserEme.temporary(actual) &&
      (request.initDataTypes || []).every(type=>actual.initDataTypes?.includes(type)) &&
      ["videoCapabilities","audioCapabilities"].every(kind=>(request[kind] || []).every(
        wanted=>actual[kind]?.some(c=>c.contentType === wanted.contentType &&
          (c.robustness ?? "") === (wanted.robustness ?? "") &&
          (c.encryptionScheme ?? null) === (wanted.encryptionScheme ?? null))));
  }

  constructor(video, profiles, send) {
    this.video = video;
    this.systems = new Set(profiles.map(profile => profile.keySystem));
    this.send = send;
    this.documents = new Map();
    this.closing = new WeakSet();
    this.attached = null;
    this.changes = Promise.resolve();
    this.onEncrypted = event => {
      // The receiver already got the init data from the same MSE append.
      // Shaka's clear-stream listener would report a second DRM owner.
      if (this.playing && this.matches(this.playing)) event.stopImmediatePropagation();
    };
    this.onWaitingForKey = () => {
      if (!this.playing || !this.matches(this.playing)) return;
      const {documentId,elementId,keysId} = this.playing;
      const value = {name:"waitingForKey",elementId,keysId,hasCurrentData:video.readyState >= 2};
      this.send({type:"emeReply",documentId,reply:{requestId:0,result:{type:"event",value}}});
    };
    video.addEventListener("waitingforkey",this.onWaitingForKey);
    video.addEventListener("encrypted",this.onEncrypted,true);
  }

  matches(target) {
    const a = this.attached;
    return a && this.documents.has(a.documentId) && a.documentId === target.documentId && a.elementId === target.elementId &&
      a.keysId === target.keysId && this.video.mediaKeys === a.keys;
  }

  // This preprocessor operates only on Shaka's parser tree for a bound
  // presentation. The MPD, encrypted samples and CDM stay unchanged.
  configure(player, stream) {
    const target = stream.eme;
    if (target && (stream.drm || stream.contentType !== "application/dash+xml" || !this.matches(target))) {
      throw new DOMException("Missing MediaKeys attachment","InvalidStateError");
    }
    if (!target && this.attached) throw new DOMException("MediaKeys in use","InvalidStateError");
    if (!target && !this.external) return;
    this.playing = target;
    const external = node => {
      if (!this.matches(target)) throw new DOMException("Detached MediaKeys","InvalidStateError");
      if (!node.children) return;
      node.children = node.children.filter(child => child.tagName !== "ContentProtection");
      for (const child of node.children) external(child);
    };
    if (!player.configure({drm:{servers:undefined, advanced:undefined, clearKeys:undefined},
        manifest:{dash:{manifestPreprocessorTXml:target ? external : undefined}}})) {
      throw new DOMException("Unsupported DASH configuration","NotSupportedError");
    }
    this.external = Boolean(target);
  }

  static publishStatus(session,emit) {
    const entries = Array.from(session.keyStatuses, ([id,status]) => [BrowserEme.encode(id),status]);
    emit({name:"expiration",expiration:Number.isFinite(session.expiration) ? session.expiration : null});
    emit({name:"statuses",entries});
  }

  static encode(data) {
    const bytes = new Uint8Array(data);
    if (bytes.toBase64) return bytes.toBase64();
    let result = "";
    for (let i = 0; i < bytes.length; i += 8192) {
      result += String.fromCharCode(...bytes.subarray(i,i + 8192));
    }
    return btoa(result);
  }

  static decode(text) {
    return Uint8Array.fromBase64 ? Uint8Array.fromBase64(text) : Uint8Array.from(atob(text), c => c.charCodeAt(0));
  }

  change(fn) {
    const next = this.changes.then(fn);
    this.changes = next.catch(() => {});
    return next;
  }

  release(documentId) {
    const doc = this.documents.get(documentId);
    if (!doc) return;
    this.documents.delete(documentId);
    doc.released = true;
    for (const session of doc.sessions.values()) void session.close().catch(() => {});
    doc.sessions.clear();
    doc.keys.clear();
    return this.change(async () => {
      if (this.attached?.documentId !== documentId) return;
      if (this.video.mediaKeys === this.attached.keys) await this.video.setMediaKeys(null);
      this.attached = null;
      this.playing = null;
    });
  }

  async dispose() {
    this.video.removeEventListener("waitingforkey",this.onWaitingForKey);
    this.video.removeEventListener("encrypted",this.onEncrypted,true);
    await Promise.allSettled([...this.documents.keys()].map(id => this.release(id)));
    await this.changes;
  }

  async handle(command) {
    const {documentId,origin,requestId,operation:op} = command;
    if (command.type === "emeRelease") return this.release(documentId);
    let doc = this.documents.get(documentId);
    if (!doc && op.name === "createMediaKeys") {
      doc = {documentId,origin,keys:new Map(),sessions:new Map(),released:false};
      this.documents.set(documentId,doc);
    }
    const reply = (id,result) => {
      if (!doc?.released) this.send({type:"emeReply",documentId,reply:{requestId:id,result}});
    };
    try {
      if (!doc || doc.origin !== origin) throw new DOMException("Invalid document","InvalidStateError");
      // The receiver needs the session ID before it can consume its first event.
      let early = op.name === "generateRequest" ? [] : null;
      const event = data => {
        if (early) early.push(data);
        else reply(0,{type:"event",value:{handle:op.handle,...data}});
      };
      const result = await this.execute(doc,op,event);
      reply(requestId,result);
      const buffered = early;
      early = null;
      if (buffered) buffered.forEach(event);
    } catch (error) {
      const known = ["TypeError","NotSupportedError","InvalidStateError","QuotaExceededError","NotAllowedError","AbortError"];
      reply(requestId,{type:"error",value:known.includes(error.name) ? error.name : "OperationError"});
    }
  }

  async execute(doc,op,event) {
    const {keysId,elementId,handle} = op;
    const keys = doc.keys.get(keysId);
    const session = doc.sessions.get(handle);
    const invalid = () => new DOMException("Invalid handle","InvalidStateError");
    const unsupported = () => new DOMException("Unsupported operation","NotSupportedError");
    switch (op.name) {
      case "createMediaKeys": {
        if (doc.keys.has(keysId) || !this.systems.has(op.keySystem) || !BrowserEme.temporary(op.configuration)) throw unsupported();
        if (doc.keys.size >= 32) throw new DOMException("MediaKeys limit","QuotaExceededError");
        // Reserve before yielding. Pending handles cannot be attached or used.
        doc.keys.set(keysId,null);
        try {
          const access = await navigator.requestMediaKeySystemAccess(op.keySystem,[op.configuration]);
          if (doc.released) throw invalid();
          if (!BrowserEme.granted(op.configuration,access.getConfiguration())) throw unsupported();
          const native = await access.createMediaKeys();
          if (!doc.released) doc.keys.set(keysId,native);
        } catch (error) {
          doc.keys.delete(keysId);
          throw error;
        }
        break;
      }
      case "setMediaKeys":
        await this.change(async () => {
          if (doc.released || (keysId !== null && !keys)) throw invalid();
          if (this.attached && (this.attached.documentId !== doc.documentId ||
              this.attached.elementId !== elementId)) throw new DOMException("Element busy","QuotaExceededError");
          if (this.video.mediaKeys && this.video.mediaKeys !== this.attached?.keys) throw invalid();
          await this.video.setMediaKeys(keys || null);
          this.attached = keys ? {documentId:doc.documentId,elementId,keysId,keys} : null;
        });
        break;
      case "setServerCertificate":
        if (!keys) throw invalid();
        return {type:"certificate",value:await keys.setServerCertificate(BrowserEme.decode(op.certificate))};
      case "getStatusForPolicy":
        if (!keys?.getStatusForPolicy) throw unsupported();
        return {type:"policy",value:await keys.getStatusForPolicy({minHdcpVersion:op.minHdcpVersion})};
      case "generateRequest": {
        if (!keys || session) throw invalid();
        if (op.sessionType !== "temporary") throw unsupported();
        if (doc.sessions.size >= 64) throw new DOMException("Session limit","QuotaExceededError");
        const native = keys.createSession(op.sessionType);
        doc.sessions.set(handle,native);
        const emit = data => {
          if (doc.sessions.get(handle) === native) event(data);
        };
        native.addEventListener("message", e => {
          emit({name:"message",messageType:e.messageType,message:BrowserEme.encode(e.message)});
        });
        native.addEventListener("keystatuseschange", () => BrowserEme.publishStatus(native,emit));
        native.closed.then(reason => {
          // Older implementations resolve closed without a reason.
          const fallback = this.closing.has(native) ? "closed-by-application" : "internal-error";
          emit({name:"closed",reason:reason || fallback});
          doc.sessions.delete(handle);
        });
        try {
          await native.generateRequest(op.initDataType,BrowserEme.decode(op.initData));
          if (doc.released) await native.close();
          return {type:"session",value:native.sessionId};
        } catch (error) {
          doc.sessions.delete(handle);
          throw error;
        }
      }
      case "update":
        if (!session) throw invalid();
        await session.update(BrowserEme.decode(op.response));
        // The native change event may run in a later task. Publish the
        // current map before acknowledging update. The receiver deduplicates it.
        if (doc.sessions.get(handle) === session) BrowserEme.publishStatus(session,event);
        break;
      case "remove":
        if (!session) throw invalid();
        await session.remove();
        break;
      case "close":
        if (!session) throw invalid();
        this.closing.add(session);
        try {
          await session.close();
        } catch (error) {
          this.closing.delete(session);
          throw error;
        }
        break;
      default:
        throw unsupported();
    }
    return {type:"done"};
  }
}
