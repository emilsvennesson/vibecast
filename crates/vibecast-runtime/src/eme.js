// Expose EME only to secure Window contexts. The host owns the profiles.
((send,receive,installSessions,fire,available) => {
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
  const bytes = __mediaBytes;
  function encode(data) {
    if (!data.byteLength) throw TypeError("Expected nonempty binary data");
    if (data.byteLength > 1024*1024) throw fail("QuotaExceededError");
    return data.toBase64();
  }
  function cancel(handle,reason) {
    for (const [id,entry] of pending) {
      if (handle !== undefined && entry.handle !== handle) continue;
      if (entry.name === "close" && reason === "closed-by-application") finish(id,{type:"done"});
      else finish(id,{type:"error",value:"AbortError"});
    }
  }
  const sessions = installSessions({internal,request,fail,bytes,encode,cancel,fire});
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
      const type = `${sessionType}`;
      if (!["temporary","persistent-license"].includes(type)) throw TypeError("Invalid session type");
      if (!this.#types.includes(type)) throw fail("NotSupportedError");
      return sessions.create(handles.get(this),type);
    }
    get [Symbol.toStringTag]() { return "MediaKeys"; }
    async setServerCertificate(certificate) {
      const keysId = handles.get(this);
      if (!keysId) throw TypeError("Invalid MediaKeys receiver");
      return request({name:"setServerCertificate",keysId,certificate:encode(bytes(certificate))},"certificate");
    }
    async getStatusForPolicy(policy={}) {
      const keysId = handles.get(this);
      if (!keysId) throw TypeError("Invalid MediaKeys receiver");
      if (Object(policy) !== policy) throw TypeError("Expected a policy dictionary");
      const {minHdcpVersion} = policy;
      if (minHdcpVersion === undefined) throw TypeError("Missing output policy");
      return request({name:"getStatusForPolicy",keysId,minHdcpVersion:`${minHdcpVersion}`},"policy");
    }
  }
  const mediaProperties = {
    get mediaKeys() {
      if (!(this instanceof HTMLMediaElement)) throw TypeError("Invalid element");
      return attachments.get(this) ?? null;
    },
    async setMediaKeys(keys) {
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
    },
  };
  Object.defineProperties(HTMLMediaElement.prototype,Object.getOwnPropertyDescriptors(mediaProperties));
  __exposeMedia(MediaKeys);
  return async (keySystem,configuration) => {
    const keysId = nextHandle++;
    await request({name:"createMediaKeys",keysId,keySystem,configuration});
    return new MediaKeys(internal,keysId,configuration.sessionTypes);
  };
})
