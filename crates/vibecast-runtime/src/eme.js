// Expose EME only to secure Window contexts. The host owns the profiles.
((select,send,receive,installSessions,fire,available) => {
  const keysChanged = globalThis.__mediaKeysChanged;
  delete globalThis.__mediaKeysChanged;
  globalThis.__needsMediaKeys = element => available && !attachments.get(element);
  const internal = Symbol();
  const pending = new Map(), handles = new WeakMap(), attachments = new WeakMap();
  const elements = new WeakMap(), attaching = new WeakSet(), owners = new WeakMap();
  let nextRequest = 1, nextHandle = 1;
  const fail = name => name === "TypeError" ? TypeError("Invalid CDM input") :
    name === "QuotaExceededError" ? new QuotaExceededError("Player CDM quota exceeded") :
    new DOMException("Player CDM operation failed",name);
  function finish(id,outcome) {
    const entry = pending.get(id);
    if (!entry) return;
    pending.delete(id);
    clearTimeout(entry.timer);
    if (outcome.type === entry.expected) entry.resolve(outcome.value);
    else entry.reject(fail(outcome.type === "error" ? outcome.value : "OperationError"));
  }
  function encode(input) {
    const view = ArrayBuffer.isView(input);
    const buffer = view ? input.buffer : input;
    if (!(buffer instanceof ArrayBuffer) || buffer.resizable || !input.byteLength)
      throw TypeError("Expected nonempty binary data");
    if (input.byteLength > 1024*1024) throw fail("QuotaExceededError");
    return (view ? new Uint8Array(buffer,input.byteOffset,input.byteLength) : new Uint8Array(buffer)).toBase64();
  }
  function cancel(handle,reason) {
    for (const [id,entry] of pending) {
      if (handle !== undefined && entry.handle !== handle) continue;
      if (entry.name === "close" && reason === "closed-by-application") finish(id,{type:"done"});
      else finish(id,{type:"error",value:"AbortError"});
    }
  }
  const sessions = installSessions({internal,request,fail,encode,cancel,fire});
  const parse = JSON.parse;
  globalThis.__emeActive = sessions.active;
  globalThis.__emeAttachment = element => {
    const keys = attachments.get(element);
    if (keys) return [elements.get(element),handles.get(keys)];
  };
  globalThis.__emePending = () => pending.size > 0;
  globalThis.__emeEvent = element => {
    const data = receive();
    if (!data) return;
    const reply = parse(data);
    if (!reply) {
      cancel();
      sessions.disconnect();
    } else if (reply.requestId === 0 && reply.result.type === "event") {
      const event = reply.result.value;
      if (event.name === "waitingForKey") {
        if (!element || elements.get(element) !== event.elementId ||
            handles.get(attachments.get(element)) !== event.keysId) return;
        const stalled = !element.paused && element.readyState >= HTMLMediaElement.HAVE_FUTURE_DATA;
        element.readyState = event.hasCurrentData ?
          HTMLMediaElement.HAVE_CURRENT_DATA : HTMLMediaElement.HAVE_METADATA;
        fire(element,new Event("waitingforkey"));
        if (stalled) {
          fire(element,new Event("timeupdate"));
          fire(element,new Event("waiting"));
        }
      } else sessions.event(event);
    } else finish(reply.requestId,reply.result);
  };
  function request(operation,expected="done") {
    return new Promise((resolve,reject) => {
      if (pending.size >= 32 || nextRequest > 0xffffffff) throw fail("QuotaExceededError");
      const id = nextRequest++;
      const data = JSON.stringify(operation);
      const timer = setTimeout(()=>finish(id,{type:"error",value:"AbortError"}),5000);
      pending.set(id,{resolve,reject,expected,timer,handle:operation.handle,name:operation.name});
      if (!send(id,data)) finish(id,{type:"error",value:"NotSupportedError"});
    });
  }
  class MediaKeys {
    #types;
    constructor(token = null, id, types) {
      if (token !== internal) throw TypeError("Illegal constructor");
      handles.set(this,id);
      this.#types = types;
    }
    createSession(sessionType="temporary") {
      const type = string(sessionType);
      if (!["temporary","persistent-license"].includes(type)) throw TypeError("Invalid session type");
      if (!this.#types.includes(type)) throw fail("NotSupportedError");
      return sessions.create(handles.get(this),type);
    }
    get [Symbol.toStringTag]() { return "MediaKeys"; }
    async setServerCertificate(certificate) {
      const keysId = handles.get(this);
      if (!keysId) throw TypeError("Invalid MediaKeys receiver");
      return request({name:"setServerCertificate",keysId,certificate:encode(certificate)},"certificate");
    }
    async getStatusForPolicy(policy={}) {
      const keysId = handles.get(this);
      if (!keysId) throw TypeError("Invalid MediaKeys receiver");
      const {minHdcpVersion} = dictionary(policy);
      if (minHdcpVersion === undefined) throw TypeError("Missing output policy");
      return request({name:"getStatusForPolicy",keysId,minHdcpVersion:string(minHdcpVersion)},"policy");
    }
  }
  Object.defineProperties(HTMLMediaElement.prototype,{
    mediaKeys:{enumerable:true,configurable:true,get() {
      if (!(this instanceof HTMLMediaElement)) throw TypeError("Invalid element");
      return attachments.get(this) ?? null;
    }},
    setMediaKeys:{enumerable:true,configurable:true,writable:true,value:async function setMediaKeys(keys) {
      if (!(this instanceof HTMLMediaElement) || !arguments.length || (keys != null && !handles.has(keys)))
        throw TypeError("Expected MediaKeys or null");
      if (attaching.has(this)) throw fail("InvalidStateError");
      keys ??= null;
      const previous = attachments.get(this) ?? null;
      if (previous === keys) return;
      if (keys && owners.has(keys)) throw fail("QuotaExceededError");
      if (!elements.has(this)) elements.set(this,nextHandle++);
      attaching.add(this);
      if (keys) owners.set(keys,this);
      try {
        await request({name:"setMediaKeys",elementId:elements.get(this),keysId:handles.get(keys) ?? null});
        if (previous) owners.delete(previous);
        attachments.set(this,keys);
        if (keys) keysChanged(this);
      } catch (error) {
        if (keys) owners.delete(keys);
        throw error;
      } finally {
        attaching.delete(this);
      }
    }},
  });
  class MediaKeySystemAccess {
    #system;
    #configuration;
    constructor(token = null, system, configuration) {
      if (token !== internal) throw TypeError("Illegal constructor");
      this.#system = system;
      this.#configuration = configuration;
    }
    get keySystem() { return this.#system; }
    getConfiguration() { return JSON.parse(this.#configuration); }
    async createMediaKeys() {
      const keysId = nextHandle++;
      await request({name:"createMediaKeys",keysId,keySystem:this.#system,configuration:parse(this.#configuration)});
      return new MediaKeys(internal,keysId,parse(this.#configuration).sessionTypes);
    }
    get [Symbol.toStringTag]() { return "MediaKeySystemAccess"; }
  }
  for (const Type of [MediaKeySystemAccess,MediaKeys,...sessions.types]) {
    Object.defineProperty(globalThis,Type.name,{value:Type,writable:true,configurable:true});
    for (const key of Object.getOwnPropertyNames(Type.prototype)) {
      if (key !== "constructor") Object.defineProperty(Type.prototype,key,{enumerable:true});
    }
  }

  function dictionary(value) {
    if (value == null) return {};
    if (Object(value) !== value) throw TypeError("Expected a configuration dictionary");
    return value;
  }
  function sequence(input, convert, fallback = []) {
    if (input === undefined) return fallback;
    if (Object(input) !== input || typeof input[Symbol.iterator] !== "function") throw TypeError("Expected an iterable sequence");
    return Array.from(input,convert);
  }
  const string = value => `${value}`;
  function requirement(value = "optional") {
    const name = string(value);
    if (!["required","optional","not-allowed"].includes(name)) throw TypeError("Invalid media keys requirement");
    return name;
  }
  function capability(value) {
    const {contentType="",encryptionScheme=null,robustness=""} = dictionary(value);
    return {contentType:string(contentType),robustness:string(robustness),
      encryptionScheme:encryptionScheme === null ? null : string(encryptionScheme)};
  }
  function configuration(value) {
    const c = dictionary(value);
    return {
      audioCapabilities:sequence(c.audioCapabilities,capability),
      distinctiveIdentifier:requirement(c.distinctiveIdentifier),
      initDataTypes:sequence(c.initDataTypes,string),
      label:c.label === undefined ? "" : string(c.label),
      persistentState:requirement(c.persistentState),
      sessionTypes:sequence(c.sessionTypes,string,["temporary"]),
      videoCapabilities:sequence(c.videoCapabilities,capability),
    };
  }
  navigator.requestMediaKeySystemAccess = async function requestMediaKeySystemAccess(keySystem, supportedConfigurations) {
    if (arguments.length < 2) throw TypeError("Expected a key system and configurations");
    const system = string(keySystem);
    const candidates = sequence(supportedConfigurations,configuration);
    if (!system || !candidates.length) throw TypeError("Key system and configurations must be nonempty");
    const selected = select(system,JSON.stringify(candidates));
    if (!selected) throw new DOMException("Unsupported key system configuration","NotSupportedError");
    return new MediaKeySystemAccess(internal,system,selected);
  };
})
