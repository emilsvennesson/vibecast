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
      this.cache = options.cache ?? url.cache ?? "default";
      this.redirect = options.redirect ?? url.redirect ?? "follow";
      if (!["follow","error","manual"].includes(this.redirect)) throw TypeError("invalid redirect mode");
      this.method = options.method || url.method || "GET";
      this.headers = new Headers(options.headers || url.headers);
      this.body = options.body ?? url.body;
      this.signal = options.signal ?? url.signal;
    }
  };
  const stream = globalThis.__streamResponse;
  delete globalThis.__streamResponse;

  function finish(controller) {
    controller.close();
    controller.byobRequest?.respond(0);
  }

  // Byte streams pull only on demand. Track consumption separately for each
  // branch of a clone, including reads made directly through response.body.
  function track(source) {
    const state = {used:false,body:null};
    if (!source) return state;
    const reader = source.getReader();
    state.body = new ReadableStream({
      type:"bytes",
      start(out) { reader.closed.catch(error=>out.error(error)); },
      async pull(out) {
        state.used = true;
        const {done,value} = await reader.read();
        if (done) finish(out);
        else out.enqueue(value);
      },
      cancel(reason) {
        state.used = true;
        return reader.cancel(reason);
      },
    });
    return state;
  }

  function response(url,status,headers,source,redirected,type) {
    let state = track(source);
    function check() {
      if (state.used || state.body?.locked) throw TypeError("body unavailable");
    }
    async function consume() {
      check();
      const parts = [];
      if (state.body) {
        state.used = true;
        for await (const chunk of state.body) parts.push(chunk);
      }
      return new Blob(parts,{type:headers.get("content-type") ?? ""});
    }
    return {
      url, redirected, type, ok:status>=200 && status<300, status, headers,
      get body() { return state.body; },
      get bodyUsed() { return state.used; },
      clone() {
        check();
        const [left,right] = state.body?.tee() ?? [null,null];
        state = track(left);
        return response(url,status,new Headers(headers),right,redirected,type);
      },
      blob:consume,
      async arrayBuffer() { return (await consume()).arrayBuffer(); },
      async text() { return (await consume()).text(); },
      async json() { return JSON.parse(await this.text()); },
    };
  }
  globalThis.fetch = async (url, options = {}) => {
    const req = new Request(url, options);
    if (req.signal?.aborted) throw req.signal.reason;
    if (!["GET","POST"].includes(req.method) || (req.method === "GET" && req.body != null))
      throw Error("unsupported request");
    return new Promise((resolve,reject) => {
      const xhr = new XMLHttpRequest();
      xhr.open(req.method, req.url);
      let controller;
      for (const [k,v] of req.headers) xhr.setRequestHeader(k,v);
      const cancel = () => xhr.abort();
      const fail = error => {
        if (controller) controller.error(error);
        else reject(error);
      };
      xhr.onabort = () => fail(req.signal?.reason);
      xhr.onloadend = () => req.signal?.removeEventListener("abort",cancel);
      xhr.onerror = () => fail(new TypeError("fetch failed"));
      xhr[stream] = {
        redirect:req.redirect, cache:req.cache,
        enqueue(bytes) { if (bytes.length) controller?.enqueue(bytes); },
      };
      xhr.onload = () => { if (controller) finish(controller); };
      xhr.onreadystatechange = () => {
        if (xhr.readyState !== 2) return;
        const headers = new Headers();
        for (const line of xhr.getAllResponseHeaders().trim().split("\r\n")) {
          const index = line.indexOf(":");
          if (index > 0) headers.set(line.slice(0,index),line.slice(index+1).trim());
        }
        const body = [0,204,205,304].includes(xhr.status) ? null : new ReadableStream({
          type:"bytes",
          start(out) { controller = out; },
          cancel() { controller = null; cancel(); },
        });
        const {redirected,type} = xhr[stream];
        resolve(response(xhr.responseURL,xhr.status,headers,body,redirected,type));
      };
      xhr.send(req.body,req.credentials);
      req.signal?.addEventListener("abort",cancel);
    });
  };
})();
