// Expose EME only to secure Window contexts. The host owns the profiles.
((select,send,receive) => {
  const internal = Symbol();
  const pending = new Map(), handles = new WeakMap(), attachments = new WeakMap();
  const elements = new WeakMap(), attaching = new WeakSet(), owners = new WeakMap();
  let nextRequest = 1, nextHandle = 1;
  const fail = name => name === "TypeError" ? TypeError("Invalid CDM input") :
    new DOMException("Player CDM operation failed",name);
  function finish(id,outcome) {
    const entry = pending.get(id);
    if (!entry) return;
    pending.delete(id);
    clearTimeout(entry.timer);
    if (outcome.type === entry.expected) entry.resolve(outcome.value);
    else entry.reject(fail(outcome.type === "error" ? outcome.value : "OperationError"));
  }
  const parse = JSON.parse;
  globalThis.__emePending = () => pending.size > 0;
  globalThis.__emeEvent = () => {
    const data = receive();
    if (!data) return;
    const reply = parse(data);
    if (reply) finish(reply.requestId,reply.result);
    else for (const id of pending.keys()) finish(id,{type:"error",value:"AbortError"});
  };
  function request(operation,expected="done") {
    return new Promise((resolve,reject) => {
      if (pending.size >= 32 || nextRequest > 0xffffffff) throw fail("QuotaExceededError");
      const id = nextRequest++;
      const data = JSON.stringify(operation);
      const timer = setTimeout(()=>finish(id,{type:"error",value:"AbortError"}),5000);
      pending.set(id,{resolve,reject,expected,timer});
      if (!send(id,data)) finish(id,{type:"error",value:"NotSupportedError"});
    });
  }
  class MediaKeys {
    constructor(token = null, id) {
      if (token !== internal) throw TypeError("Illegal constructor");
      handles.set(this,id);
    }
    get [Symbol.toStringTag]() { return "MediaKeys"; }
    async setServerCertificate(certificate) {
      const keysId = handles.get(this);
      if (!keysId) throw TypeError("Invalid MediaKeys receiver");
      const view = ArrayBuffer.isView(certificate);
      const buffer = view ? certificate.buffer : certificate;
      if (!(buffer instanceof ArrayBuffer) || buffer.resizable || !certificate.byteLength)
        throw TypeError("Expected a nonempty certificate");
      if (certificate.byteLength > 1024*1024) throw fail("QuotaExceededError");
      const bytes = view ? new Uint8Array(buffer,certificate.byteOffset,certificate.byteLength) : new Uint8Array(buffer);
      return request({name:"setServerCertificate",keysId,certificate:bytes.toBase64()},"certificate");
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
      await request({name:"createMediaKeys",keysId,keySystem:this.#system,configuration:this.getConfiguration()});
      return new MediaKeys(internal,keysId);
    }
    get [Symbol.toStringTag]() { return "MediaKeySystemAccess"; }
  }
  for (const Type of [MediaKeySystemAccess,MediaKeys]) {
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
