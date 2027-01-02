(() => {
  globalThis.Headers = class Headers extends Map {
    constructor(init = {}) {
      super(init[Symbol.iterator] ? init : Object.entries(init));
    }
    get(key) { return super.get(String(key).toLowerCase()) ?? null; }
    set(key, value) { super.set(String(key).toLowerCase(), String(value)); }
  };
  globalThis.AbortSignal = class AbortSignal extends EventTarget {
    aborted = false;
    throwIfAborted() { if (this.aborted) throw this.reason; }
  };
  globalThis.AbortController = class AbortController {
    signal = new AbortSignal();
    abort(reason = Object.assign(new Error("request aborted"),{name:"AbortError"})) {
      if (this.signal.aborted) return;
      this.signal.aborted = true;
      this.signal.reason = reason;
      this.signal.dispatchEvent({type:"abort",target:this.signal});
    }
  };
  globalThis.Request = class Request {
    constructor(url, options = {}) {
      this.url = new URL(url instanceof Request ? url.url : url, location.href).href;
      this.credentials = options.credentials ?? url.credentials ?? "same-origin";
      this.method = options.method || url.method || "GET";
      this.headers = new Headers(options.headers || url.headers);
      this.body = options.body ?? url.body;
      this.signal = options.signal ?? url.signal;
    }
  };
  globalThis.fetch = async (url, options = {}) => {
    const req = new Request(url, options);
    if (req.signal?.aborted) throw req.signal.reason;
    if (!["GET","POST"].includes(req.method) || (req.method === "GET" && req.body != null))
      throw Error("unsupported request");
    return new Promise((resolve,reject) => {
      const xhr = new XMLHttpRequest();
      xhr.open(req.method, req.url);
      xhr.responseType = "blob";
      for (const [k,v] of req.headers) xhr.setRequestHeader(k,v);
      const cancel = () => xhr.abort();
      xhr.onabort = () => reject(req.signal.reason);
      xhr.onloadend = () => req.signal?.removeEventListener("abort",cancel);
      xhr.onerror = () => reject(new TypeError("fetch failed"));
      xhr.onload = () => {
        const headers = new Headers();
        for (const line of xhr.getAllResponseHeaders().trim().split("\r\n")) {
          const index = line.indexOf(":");
          if (index > 0) headers.set(line.slice(0,index),line.slice(index+1).trim());
        }
        const {status,response:body} = xhr;
        const response = () => {
          let used = false;
          const check = () => { if (used) throw TypeError("body already consumed"); };
          const consume = () => { check(); used = true; return body; };
          return {
            url:req.url, ok:status>=200 && status<300, status, headers:new Headers(headers),
            get bodyUsed() { return used; },
            clone() { check(); return response(); },
            async blob() { return consume(); },
            async arrayBuffer() { return consume().arrayBuffer(); },
            async text() { return consume().text(); },
            async json() { return JSON.parse(await consume().text()); },
          };
        };
        resolve(response());
      };
      xhr.send(req.body,req.credentials);
      req.signal?.addEventListener("abort",cancel);
    });
  };
})();
