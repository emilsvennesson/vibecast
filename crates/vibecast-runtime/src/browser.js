// A small, non-rendering document for receivers which bind UI at startup.
// All nodes and storage belong to this realm, including across sender joins.
(() => {
  const codes = new Map([
    ["IndexSizeError",1], ["NotFoundError",8], ["NotSupportedError",9],
    ["InvalidStateError",11], ["TypeMismatchError",17], ["SyntaxError",12], ["SecurityError",18], ["NetworkError",19],
    ["QuotaExceededError",22], ["DataCloneError",25],
  ]);
  class DOMException extends Error {
    constructor(message="", name="Error") {
      super(message);
      this.name = String(name);
    }
    get code() { return codes.get(this.name) ?? 0; }
  }
  class QuotaExceededError extends DOMException {
    constructor(message="", options={}) {
      super(message,"QuotaExceededError");
      this.quota = options.quota ?? null;
      this.requested = options.requested ?? null;
    }
  }
  Object.assign(globalThis,{DOMException,QuotaExceededError});

  const randomBytes = __randomBytes, viewBytes = __mediaBytes;
  delete globalThis.__randomBytes;
  const {isView} = ArrayBuffer;
  const tag = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(Uint8Array.prototype),Symbol.toStringTag).get;
  class Crypto {
    constructor() { throw TypeError("Illegal constructor"); }
    getRandomValues(view) {
      if (this !== crypto || !isView(view)) throw TypeError();
      const bytes = viewBytes(view);
      if (!/^(?:(?:Int|Uint)(?:8|16|32)|Uint8Clamped|BigInt64|BigUint64)Array$/.test(tag.call(view)))
        throw new DOMException("Expected an integer array","TypeMismatchError");
      if (bytes.length > 65536) throw new QuotaExceededError("Too many random bytes");
      const data = randomBytes(bytes.length);
      if (!data) throw new DOMException("Random source unavailable","OperationError");
      bytes.set(data);
      return view;
    }
  }
  const crypto = Object.create(Crypto.prototype);
  Object.assign(globalThis,{Crypto,crypto});
  if (isSecureContext) {
    __installSubtle(crypto,viewBytes,__importCtr);
    delete globalThis.__installSubtle;
    delete globalThis.__importCtr;
  }

  Object.assign(location, JSON.parse(__url(location.href, "")));
  if (!globalThis.__workerIndex) installWindowStorage();
  function installWindowStorage() {
    class Storage {
      #values = new Map();
      get length() { return this.#values.size; }
      key(index) { return [...this.#values.keys()][index] ?? null; }
      getItem(key) { return this.#values.get(String(key)) ?? null; }
      setItem(key, value) { this.#values.set(String(key), String(value)); }
      removeItem(key) { this.#values.delete(String(key)); }
      clear() { this.#values.clear(); }
    }
    globalThis.Intl ??= {};
    const start = Math.floor(performance.timeOrigin ?? Date.now() - performance.now());
    performance.timing ??= {navigationStart: start, responseStart: Date.now()};
    performance.navigation ??= {type:0, redirectCount:0};
    globalThis.history = {
      length: 1, state: null,
      pushState(state, title, url) {
        this.replaceState(state, title, url);
        this.length++;
      },
      replaceState(state, title, url) {
        if (url != null) {
          const next = new URL(url, location.href);
          if (next.origin !== location.origin) throw Error("cross-origin history");
          Object.assign(location, JSON.parse(__url(next.href,"")));
          document.URL = location.href = next.href;
        }
        this.state = state;
      },
    };
    globalThis.sessionStorage = new Storage();
    globalThis.localStorage = new Storage();
  }

  const trusted = new WeakSet();
  class Event {
    constructor(type, init = {}) {
      if (!arguments.length) throw TypeError();
      this.type = String(type);
      this.bubbles = !!init?.bubbles;
      this.cancelable = !!init?.cancelable;
      this.target = null;
    }
    get isTrusted() { return trusted.has(this); }
  }
  globalThis.Event = Event;
  const deliver = Symbol();
  const subscriptions = new WeakMap();
  class EventTarget {
    addEventListener(type, fn, options) {
      if (!fn) return;
      if (!subscriptions.has(this)) subscriptions.set(this,new Map());
      const types = subscriptions.get(this);
      if (!types.has(type)) types.set(type,new Map());
      const listeners = types.get(type);
      if (!listeners.has(fn)) listeners.set(fn, !!options?.once);
    }
    removeEventListener(type, fn) { subscriptions.get(this)?.get(type)?.delete(fn); }
    dispatchEvent(event) {
      trusted.delete(event);
      return this[deliver](event);
    }
    [deliver](event) {
      if (event instanceof Event) event.target = this;
      const listeners = subscriptions.get(this)?.get(event.type);
      // A handler first installed during dispatch starts with the next event.
      const handler = "on" + event.type;
      const registered = typeof this[handler] === "function";
      for (const [fn,once] of [...listeners || []]) {
        if (!listeners.has(fn)) continue;
        if (once) listeners.delete(fn);
        if (typeof fn === "function") fn.call(this,event);
        else fn.handleEvent(event);
      }
      if (registered) this[handler]?.(event);
      return true;
    }
  }
  globalThis.__fireEvent = (target,event) => {
    trusted.add(event);
    target[deliver](event);
  };
  const timeRangeKey = Symbol();
  class TimeRanges {
    #data;
    constructor(key, data) {
      if (key !== timeRangeKey) throw TypeError("Illegal constructor");
      this.#data = data;
    }
    get length() { return this.#data.length/2; }
    #at(i,offset) {
      i = i >>> 0;
      if (i >= this.length) throw new DOMException("Range index out of bounds","IndexSizeError");
      return this.#data[2*i+offset];
    }
    start(i) { return this.#at(i,0); }
    end(i) { return this.#at(i,1); }
  }
  const ranges = (data=[]) => new TimeRanges(timeRangeKey,data);
  globalThis.TimeRanges = TimeRanges;
  globalThis.__timeRanges = ranges;
  globalThis.EventTarget = EventTarget;
  if (globalThis.__workerIndex) return;
  class Window extends EventTarget {
    constructor() { throw TypeError("Illegal constructor"); }
    get [Symbol.toStringTag]() { return "Window"; }
  }
  globalThis.Window = Window;
  Object.setPrototypeOf(globalThis,Window.prototype);
  globalThis.dispatchEvent = EventTarget.prototype.dispatchEvent.bind(globalThis);
  let parsed = false;
  let frames;
  const framePolicies = new WeakMap();
  globalThis.__bindFrames = handlers => {
    frames = handlers;
    return (node,origin) => {
      if (!origin) return framePolicies.delete(node);
      framePolicies.set(node,new PermissionsPolicy(policyToken,[origin],raw=>{
        try { return new URL(raw).origin === origin; } catch { return false; }
      }));
    };
  };
  class Element extends EventTarget {
    constructor(name, attrs = {}) {
      super();
      this.tagName = this.nodeName = name.toUpperCase();
      this.nodeType = name === "#document" ? 9 : name === "#text" ? 3 : 1;
      this.ownerDocument = globalThis.document || null;
      this.attributes = new Map(Object.entries(attrs));
      this.children = [];
      this.parentNode = null;
      this.style = {setProperty(name, value) { this[name] = value; }};
      this.textContent = "";
      const classes = () => new Set(this.className.split(/\s+/).filter(Boolean));
      this.classList = {
        contains: key => classes().has(key),
        toggle: (key, force = !classes().has(key)) => {
          const values = classes();
          if (force) values.add(key);
          else values.delete(key);
          this.className = [...values].join(" ");
          return force;
        },
        add: (...keys) => keys.forEach(key => this.classList.toggle(key, true)),
        remove: (...keys) => keys.forEach(key => this.classList.toggle(key, false)),
      };
    }
    get childNodes() { return this.children; }
    hasChildNodes() { return this.children.length > 0; }
    get nextSibling() {
      const siblings = this.parentNode?.children;
      return siblings?.[siblings.indexOf(this)+1] ?? null;
    }
    get firstChild() { return this.children[0] ?? null; }
    get parentElement() { return this.parentNode?.nodeType === 1 ? this.parentNode : null; }
    contains(node) {
      for (let n=node; n; n=n.parentNode) if (n === this) return true;
      return false;
    }
    get src() {
      const value = this.getAttribute("src");
      return value == null ? "" : new URL(value,location.href).href;
    }
    set src(value) { this.setAttribute("src",value); }
    get id() { return this.getAttribute("id") || ""; }
    set id(id) { this.setAttribute("id", id); }
    get className() { return this.getAttribute("class") || ""; }
    set className(value) { this.setAttribute("class", value); }
    hasAttribute(key) { return this.attributes.has(key); }
    get dataset() {
      const pairs = [...this.attributes].filter(([key]) => key.startsWith("data-"));
      return Object.fromEntries(pairs.map(([key, value]) => [
        key.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase()), value
      ]));
    }
    getAttribute(key) { return this.attributes.get(key) ?? null; }
    setAttribute(key, value) {
      this.attributes.set(key, String(value));
      if (key === "href" && this.tagName === "A") {
        const url = new URL(value,location.href);
        for (const field of ["href","protocol","host","hostname","port","pathname","search","hash"])
          this[field] = url[field];
      }
    }
    removeAttribute(key) { this.attributes.delete(key); }
    insertBefore(node, before) {
      node.remove();
      const index = this.children.indexOf(before);
      this.children.splice(index < 0 ? this.children.length : index, 0, node);
      node.parentNode = this;
      if (parsed && frames && doc.contains(node)) frames.connect(node);
      if (parsed && node.tagName === "SCRIPT" && node.src && !node.started) {
        node.started = true;
        Promise.resolve().then(() => {
          const code = __script(String(node.src));
          if (code != null) {
            doc.currentScript = node;
            try { (0, eval)(code); }
            catch (err) { console.error(err); }
            finally { doc.currentScript = null; }
          }
          node.dispatchEvent({type: code == null ? "error" : "load", target: node});
        });
      }
      return node;
    }
    appendChild(node) { return this.insertBefore(node, null); }
    append(...nodes) {
      for (const node of nodes) this.appendChild(node instanceof Element ? node : doc.createTextNode(node));
    }
    prepend(node) { this.insertBefore(node, this.children[0]); }
    get lastChild() { return this.children.at(-1) ?? null; }
    removeChild(node) { if (node.parentNode !== this) throw Error("not a child"); node.remove(); return node; }
    remove() {
      if (!this.parentNode) return;
      if (frames && doc.contains(this)) frames.disconnect(this);
      const siblings = this.parentNode.children;
      siblings.splice(siblings.indexOf(this), 1);
      this.parentNode = null;
    }
    matches(selector) {
      if (selector.startsWith("#")) return this.id === selector.slice(1);
      if (selector.startsWith(".")) return this.classList.contains(selector.slice(1));
      return selector === "*" || this.tagName === selector.toUpperCase();
    }
    querySelectorAll(selector) {
      const result = [], pending = [...this.children].reverse();
      while (pending.length) {
        const node = pending.pop();
        if (node.matches(selector)) result.push(node);
        pending.push(...[...node.children].reverse());
      }
      return result;
    }
    querySelector(selector) { return this.querySelectorAll(selector)[0] ?? null; }
    getElementsByTagName(tag) { return this.querySelectorAll(tag); }

  }
  globalThis.Node = globalThis.Element = globalThis.HTMLElement = Element;
  globalThis.getComputedStyle = el => ({
    ...el.style,
    getPropertyValue: key => el.style[key] ?? (key === "font-size" ? "16px" : ""),
  });
  // The frame loader supplies the inherited encrypted-media policy on navigation.
  const policyToken = Symbol();
  class PermissionsPolicy {
    #origins;
    #allows;
    constructor(token = null,origins=[],allows=null) {
      if (token !== policyToken) throw TypeError("Illegal constructor");
      this.#origins = origins;
      this.#allows = allows;
    }
    features() { return ["encrypted-media"]; }
    allowsFeature(feature,origin = undefined) {
      if (!arguments.length) throw TypeError("Missing feature");
      if (String(feature) !== "encrypted-media" || !this.#origins.length) return false;
      return origin === undefined || this.#allows(String(origin));
    }
    allowedFeatures() { return this.features().filter(name=>this.allowsFeature(name)); }
    getAllowlistForFeature(feature) {
      if (!arguments.length) throw TypeError("Missing feature");
      return this.allowsFeature(feature) ? this.#origins.slice() : [];
    }
    get [Symbol.toStringTag]() { return "PermissionsPolicy"; }
  }
  __exposeMedia(PermissionsPolicy);
  globalThis.HTMLIFrameElement = class extends Element {
    contentWindow = null;
    contentDocument = null;
    get srcdoc() { return this.getAttribute("srcdoc") ?? ""; }
    set srcdoc(value) { this.setAttribute("srcdoc",value); }
    get sandbox() { return this.getAttribute("sandbox") ?? ""; }
    set sandbox(value) { this.setAttribute("sandbox",value); }
    setAttribute(key,value) {
      super.setAttribute(key,value);
      this.#changed(key);
    }
    removeAttribute(key) {
      if (!this.hasAttribute(key)) return;
      super.removeAttribute(key);
      this.#changed(key);
    }
    #changed(key) {
      if (key === "srcdoc" || (key === "src" && !this.hasAttribute("srcdoc")))
        frames?.navigate(this);
    }
    get allow() { return this.getAttribute("allow") ?? ""; }
    set allow(value) { this.setAttribute("allow",value); }
    #policy = new PermissionsPolicy(policyToken);
    get permissionsPolicy() { return framePolicies.get(this) ?? this.#policy; }
  };
  globalThis.Image = class Image extends Element { constructor() { super("img"); } };
  globalThis.MediaError = class MediaError {
    constructor(code) {
      this.code = code;
      this.message = "";
    }
  };
  for (const [index,name] of ["ABORTED","NETWORK","DECODE","SRC_NOT_SUPPORTED"].entries()) {
    for (const target of [MediaError,MediaError.prototype])
      Object.defineProperty(target,"MEDIA_ERR_"+name,{value:index+1,enumerable:true});
  }
  const mediaHandlers = new Set(["onencrypted","onwaitingforkey"]);
  globalThis.HTMLMediaElement = class HTMLMediaElement extends Element {
    constructor(name, attrs = {}) {
      super(name,attrs);
      for (const key of mediaHandlers) if (this.hasAttribute(key)) this.setAttribute(key,attrs[key]);
    }
    setAttribute(key,value) {
      super.setAttribute(key,value);
      if (mediaHandlers.has(key)) {
        try { this[key] = new Function("event",this.getAttribute(key)); }
        catch { this[key] = null; }
      }
    }
    removeAttribute(key) {
      if (mediaHandlers.has(key) && this.hasAttribute(key)) this[key] = null;
      super.removeAttribute(key);
    }
    error = null;
    paused = true;
    seeking = false;
    ended = false;
    readyState = 0;
    volume = 1;
    muted = false;
    duration = NaN;
    networkState = 0;
    buffered = ranges();
    seekable = ranges();
    currentSrc = "";
  };
  __exposeMedia(HTMLMediaElement,[...mediaHandlers].map(key=>key.slice(2)));
  for (const [value,name] of ["HAVE_NOTHING","HAVE_METADATA","HAVE_CURRENT_DATA","HAVE_FUTURE_DATA","HAVE_ENOUGH_DATA"].entries()) {
    for (const target of [HTMLMediaElement,HTMLMediaElement.prototype])
      Object.defineProperty(target,name,{value,enumerable:true});
  }
  for (const [value,name] of ["NETWORK_EMPTY","NETWORK_IDLE","NETWORK_LOADING","NETWORK_NO_SOURCE"].entries()) {
    for (const target of [HTMLMediaElement,HTMLMediaElement.prototype])
      Object.defineProperty(target,name,{value,enumerable:true});
  }
  const counts = new WeakMap();
  globalThis.__videoCounts = counts;
  class VideoPlaybackQuality {
    #time;
    #frames;
    constructor(token,frames) {
      if (token !== counts) throw TypeError("Illegal constructor");
      this.#time = performance.now();
      this.#frames = frames;
    }
    get creationTime() { return this.#time; }
    get totalVideoFrames() { return this.#frames?.decodedFrames ?? 0; }
    get droppedVideoFrames() { return this.#frames?.droppedFrames ?? 0; }
    get corruptedVideoFrames() { return this.#frames?.corruptedFrames ?? 0; }
  }
  __exposeMedia(VideoPlaybackQuality);
  globalThis.HTMLVideoElement = class extends HTMLMediaElement {
    getVideoPlaybackQuality() {
      if (!(this instanceof HTMLVideoElement)) throw TypeError("Invalid video element");
      return new VideoPlaybackQuality(counts,counts.get(this));
    }
  };
  globalThis.HTMLAudioElement = class extends HTMLMediaElement {};
  const create = (name, attrs) => {
    name = name.toLowerCase();
    if (name === "video") return new HTMLVideoElement(name, attrs);
    if (name === "audio") return new HTMLAudioElement(name, attrs);
    if (name === "iframe") return new HTMLIFrameElement(name, attrs);
    return new Element(name, attrs);
  };
  globalThis.Audio = class Audio extends HTMLAudioElement {
    constructor(src) { super("audio"); if (src) this.src = src; }
  };
  const doc = globalThis.document = new Element("#document");
  const policy = new PermissionsPolicy(policyToken,globalThis.__mediaOrigins,globalThis.__mediaAllows);
  delete globalThis.__mediaOrigins;
  delete globalThis.__mediaAllows;
  Object.defineProperty(doc,"permissionsPolicy",{enumerable:true,configurable:true,get:()=>policy});
  const nodes = [doc];
  for (const [parent, name, attrs, text] of JSON.parse(__elements)) {
    const element = create(name, attrs);
    if (name === "template") element.content = {textContent:text};
    nodes.push(nodes[parent].appendChild(element));
    // Named access for parsed elements. Existing globals take precedence.
    const id = element.id;
    if (id && !id.startsWith("__") && !(id in globalThis)) {
      Object.defineProperty(Window.prototype,id,{
        configurable:true,enumerable:true,
        get() { return doc.getElementById(id) ?? undefined; },
        set(value) { Object.defineProperty(this,id,{value,writable:true,configurable:true,enumerable:true}); },
      });
    }
  }
  parsed = true;
  delete globalThis.__elements;
  Object.assign(doc, {
    defaultView: globalThis,
    createTextNode: value => Object.assign(new Element("#text"), {textContent:String(value)}),
    createElementNS: (namespaceURI,name) => Object.assign(new Element(name), {namespaceURI}),
    documentElement: doc.querySelector("html"),
    head: doc.querySelector("head"),
    body: doc.querySelector("body"),
    activeElement: doc.querySelector("body"), styleSheets: [],
    location, URL: location.href, cookie: "", referrer: "", readyState: "loading", visibilityState: "visible",
    createElement: name => create(name),
    getElementById: id => doc.querySelector("#" + id),
  });
})();

(() => {
  const encode = s => encodeURIComponent(s).replace(/[!'()~]/g,
    c => "%" + c.charCodeAt(0).toString(16).toUpperCase()).replace(/%20/g, "+");
  const decode = s => decodeURIComponent(s.replace(/\+/g, " "));
  class URLSearchParams {
    #items = [];
    changed = false;
    constructor(value = "") {
      if (typeof value === "string") {
        for (const pair of value.replace(/^\?/, "").split("&")) {
          if (!pair) continue;
          const [key, ...rest] = pair.split("=");
          this.append(decode(key), decode(rest.join("=")));
        }
      } else {
        for (const [k,v] of value[Symbol.iterator] ? value : Object.entries(value)) this.append(k, v);
      }
    }
    append(k,v) { this.changed = true; this.#items.push([String(k), String(v)]); }
    get(key) { return this.#items.find(([k]) => k === String(key))?.[1] ?? null; }
    has(key) { return this.get(key) !== null; }
    delete(key) { this.changed = true; this.#items = this.#items.filter(([k]) => k !== String(key)); }
    set(k,v) { this.delete(k); this.append(k,v); }
    [Symbol.iterator]() { return this.#items.values(); }
    toString() { return this.#items.map(([k,v]) => encode(k) + "=" + encode(v)).join("&"); }
  }
  class URL {
    constructor(raw, base) {
      const parsed = __url(String(raw), base === undefined ? "" : String(base));
      if (!parsed) throw new TypeError("Invalid URL");
      Object.assign(this, JSON.parse(parsed));
    }
    set search(raw) {
      this.rawSearch = raw && !raw.startsWith("?") ? "?" + raw : raw;
      this.searchParams = new URLSearchParams(raw);
      this.searchParams.changed = false;
    }
    get search() {
      if (!this.searchParams.changed) return this.rawSearch;
      const s = String(this.searchParams);
      return s ? "?" + s : "";
    }
    get href() { return this.prefix + this.search + this.hash; }
    toString() { return this.href; }
    toJSON() { return this.href; }
  }
  Object.assign(globalThis, {URL, URLSearchParams});
})();

// A same-origin response may span many receiver turns (e.g. a long poll).
(() => {
  const pending = new Map();
  // Reserve a disjoint request ID range for each cooperative worker.
  let nextId = (globalThis.__workerIndex ?? 0) * 0x1000000 + 1;
  const blobs = new WeakMap();
  globalThis.TextEncoder = class TextEncoder {
    get encoding() { return "utf-8"; }
    get [Symbol.toStringTag]() { return "TextEncoder"; }
    encode(input = "") {
      return __encodeUtf8(`${input}`.toWellFormed());
    }
    encodeInto(input, destination) {
      if (!(destination instanceof Uint8Array)) throw TypeError();
      // One extra code unit keeps a pair intact at the capacity boundary.
      const text = `${input}`.slice(0,destination.length + 1).toWellFormed();
      const read = __utf8Prefix(text,destination.length);
      const bytes = __encodeUtf8(text.slice(0,read));
      destination.set(bytes);
      return {read,written:bytes.length};
    }
  };
  globalThis.btoa ??= function btoa(input) {
    if (!arguments.length) throw TypeError();
    const text = `${input}`;
    if (/[^\x00-\xff]/.test(text)) throw new DOMException("Invalid byte", "InvalidCharacterError");
    return Uint8Array.from(text,c => c.charCodeAt(0)).toBase64();
  };
  globalThis.atob ??= function atob(input) {
    if (!arguments.length) throw TypeError();
    const text = `${input}`.replace(/[\t\n\f\r ]/g,"");
    if (text.includes("=") && text.length % 4) throw new DOMException("Invalid base64","InvalidCharacterError");
    let bytes;
    try { bytes = Uint8Array.fromBase64(text); }
    catch { throw new DOMException("Invalid base64","InvalidCharacterError"); }
    let result = "";
    for (let i=0;i<bytes.length;i+=8192) result += String.fromCharCode(...bytes.subarray(i,i+8192));
    return result;
  };
  globalThis.TextDecoder = class TextDecoder {
    #tail;
    #seen = false;
    #fatal;
    #ignoreBOM;
    constructor(label = "utf-8", options) {
      if (!["utf-8","utf8","unicode-1-1-utf-8","unicode11utf8","unicode20utf8","x-unicode20utf8"]
          .includes(`${label}`.trim().toLowerCase())) throw RangeError("Unsupported encoding");
      this.#fatal = !!options?.fatal;
      this.#ignoreBOM = !!options?.ignoreBOM;
    }
    get encoding() { return "utf-8"; }
    get fatal() { return this.#fatal; }
    get ignoreBOM() { return this.#ignoreBOM; }
    get [Symbol.toStringTag]() { return "TextDecoder"; }
    decode(input = new Uint8Array(), options) {
      if (!(input instanceof ArrayBuffer || ArrayBuffer.isView(input))) throw TypeError();
      const stream = !!options?.stream;
      let bytes = bytesOf(input);
      if (this.#tail) bytes = join([this.#tail,bytes]);
      const result = __decodeChunk(bytes.toBase64(),stream,this.#fatal);
      this.#tail = undefined;
      if (result == null) {
        this.#seen = false;
        throw TypeError("Invalid UTF-8");
      }
      // A UTF-8 sequence can leave at most three bytes pending.
      const [pending,text] = result;
      if (pending) this.#tail = bytes.slice(-pending);
      const strip = !this.#seen && !this.#ignoreBOM && text.startsWith("\ufeff");
      this.#seen = stream && (this.#seen || text.length > 0);
      return strip ? text.slice(1) : text;
    }
  };
  function bytesOf(value) {
    if (blobs.has(value)) return blobs.get(value);
    if (value instanceof ArrayBuffer) return new Uint8Array(value);
    if (ArrayBuffer.isView(value)) return new Uint8Array(value.buffer,value.byteOffset,value.byteLength);
    return __encodeUtf8(String(value));
  }
  globalThis.__socketBytes = bytesOf;
  function join(parts) {
    const data = new Uint8Array(parts.reduce((size,part) => size + part.byteLength,0));
    let offset = 0;
    for (const part of parts) {
      data.set(part,offset);
      offset += part.byteLength;
    }
    return data;
  }
  globalThis.Blob = class Blob {
    constructor(parts = [], options = {}) {
      const type = String(options.type ?? "");
      this.type = /[^\x20-\x7e]/.test(type) ? "" : type.toLowerCase();
      blobs.set(this,join(Array.from(parts,bytesOf)));
    }
    get size() { return blobs.get(this).byteLength; }
    slice(start, end, type = "") {
      return new Blob([blobs.get(this).subarray(start,end)],{type});
    }
    async arrayBuffer() { return blobs.get(this).slice().buffer; }
    async text() { return __decodeUtf8(blobs.get(this).toBase64()); }
  };
  const objects = new Map();
  const lookup = url => objects.get(String(url).split("#",1)[0]);
  URL.createObjectURL = blob => {
    if (!blobs.has(blob) && !(globalThis.MediaSource && blob instanceof MediaSource)) throw TypeError("expected Blob or MediaSource");
    if (objects.size >= 1024) throw Error("object URL limit");
    const url = "blob:" + location.origin + "/" + __uuid();
    objects.set(url,blob);
    return url;
  };
  URL.revokeObjectURL = url => { objects.delete(String(url)); };
  globalThis.__objectURL = lookup;
  globalThis.__lookupBlob = url => {
    const blob = lookup(url);
    if (!blobs.has(blob)) throw TypeError("unknown object URL");
    return {type:blob.type, bytes:blobs.get(blob)};
  };
  globalThis.__abortRequests = () => {
    for (const id of pending.keys()) __xhrAbort(id);
    pending.clear();
  };
  globalThis.__xhrEvent = (raw, bytes) => {
    const event = JSON.parse(raw);
    pending.get(event.id)?.(event,bytes);
  };
  const stream = globalThis.__streamResponse = Symbol();
  globalThis.XMLHttpRequest = class XMLHttpRequest extends EventTarget {
    static HEADERS_RECEIVED = 2;
    static LOADING = 3;
    static DONE = 4;
    readyState = 0;
    status = 0;
    responseText = "";
    responseURL = "";
    responseType = "";
    timeout = 0;
    #timer;
    #parts = [];
    #loaded = 0;
    #headers = {};
    #responseHeaders = new Map();
    #id;
    #method;
    #change(state) {
      this.readyState = state;
      this.dispatchEvent({type:"readystatechange", target:this});
    }
    open(method, url, async = true) {
      if (!async || !["GET","POST"].includes(method)) throw Error("unsupported request");
      if (this.#id) this.abort();
      this.#method = method;
      this.url = new URL(url,location.href);
      this.#headers = {};
      this.#responseHeaders.clear();
      this.#parts = [];
      this.#loaded = 0;
      this.responseText = "";
      this.responseURL = "";
      this.response = null;
      this.status = 0;
      this.#change(1);
    }
    setRequestHeader(key, value) { this.#headers[key] = String(value); }
    getResponseHeader(key) { return this.#responseHeaders.get(key.toLowerCase()) ?? null; }
    getAllResponseHeaders() {
      return [...this.#responseHeaders].map(([key,value]) => key + ": " + value + "\r\n").join("");
    }
    abort() {
      if (this.#id) this.#cancel("abort");
      if (!this.#id) this.readyState = 0;
    }
    #cancel(type) {
      __xhrAbort(this.#id);
      this.#receive({done:true,ok:false,error:type});
    }
    #receive(event, bytes) {
      if (event.status != null) {
        this.responseURL = event.url ?? this.url.href.split("#",1)[0];
        if (this[stream]) {
          this[stream].redirected = !!event.redirected;
          this[stream].type = !event.status ? "opaqueredirect" : event.cors ? "cors" : "basic";
        }
        this.status = event.status;
        this.#responseHeaders = new Map(Object.entries(event.headers ?? {}));
        this.#change(2);
      } else if (bytes || event.chunk) {
        if (bytes) {
          this.#loaded += bytes.byteLength;
          if (this[stream]) this[stream].enqueue(bytes);
          else this.#parts.push(bytes);
        } else {
          this.responseText += event.chunk;
          if (!this.responseType || this.responseType === "text") this.response = this.responseText;
          this.#loaded += __encodeUtf8(event.chunk).byteLength;
        }
        this.#change(3);
        if (this.#id === event.id) this.dispatchEvent({type:"progress",target:this,loaded:this.#loaded});
      } else if (event.done) {
        clearTimeout(this.#timer);
        pending.delete(this.#id);
        this.#id = null;
        if (event.ok && this.responseType === "json") {
          try { this.response = JSON.parse(this.responseText); } catch { this.response = null; }
        }
        if (event.ok && this.responseType === "arraybuffer") this.response = join(this.#parts).buffer;
        if (event.ok && this.responseType === "blob")
          this.response = new Blob(this.#parts,{type:this.getResponseHeader("content-type") ?? ""});
        this.#parts = [];
        if (!event.ok) {
          this.status = 0;
          this.responseURL = "";
          this.response = null;
          this.responseText = "";
          this.#responseHeaders.clear();
        }
        this.#change(4);
        this.dispatchEvent({type:event.ok ? "load" : event.error ?? "error",target:this});
        this.dispatchEvent({type:"loadend",target:this});
      }
    }
    send(body, mode = this.withCredentials ? "include" : "same-origin") {
      if (this.readyState !== 1 || this.#id) throw Error("request not open");
      if (this.timeout > 0) this.#timer = setTimeout(() => this.#cancel("timeout"),this.timeout);
      const id = this.#id = nextId++;
      pending.set(id, (event,bytes) => this.#receive(event,bytes));
      const fail = () => pending.get(id)?.({done:true, ok:false});
      if (body instanceof Blob && body.type &&
          !Object.keys(this.#headers).some(k => k.toLowerCase() === "content-type"))
        this.setRequestHeader("content-type",body.type);
      const data = this.#method === "POST" ? bytesOf(body ?? "") : null;
      const binary = !!this[stream] || this.responseType === "arraybuffer" || this.responseType === "blob";
      if (this.url.protocol === "blob:") {
        const blob = lookup(this.url);
        const range = Object.entries(this.#headers).find(([key]) => key.toLowerCase() === "range");
        Promise.resolve().then(() => {
          if (!blobs.has(blob) || data) return fail();
          let bytes = blobs.get(blob);
          const headers = {"content-type":blob.type};
          if (range) {
            const slice = __byteRange(range[1], bytes.length);
            if (!slice) return fail();
            const [start,end] = slice;
            headers["content-range"] = `bytes ${start}-${end-1}/${bytes.length}`;
            bytes = bytes.subarray(start,end);
          }
          headers["content-length"] = String(bytes.length);
          pending.get(id)?.({id,status:range ? 206 : 200,headers});
          if (binary) pending.get(id)?.({id},this[stream] ? bytes.slice() : bytes);
          else pending.get(id)?.({id,chunk:__decodeUtf8(bytes.toBase64())});
          pending.get(id)?.({id,done:true,ok:true});
        });
        return;
      }
      if (data?.length > 256*1024 ||
          !__xhrStart(id,this.url.href,JSON.stringify(Object.entries(this.#headers)),data?.toBase64() ?? null,
            binary,{credentials:mode,redirect:this[stream]?.redirect ?? "follow",
                    cache:this[stream]?.cache ?? "default"}))
        Promise.resolve().then(fail);
    }
  };
})();
