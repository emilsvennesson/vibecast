((connect,send,close,release) => {
  const fire = __fireEvent, bytesOf = __socketBytes;
  delete globalThis.__socketBytes;
  const sockets = new Map(), decode = new TextDecoder("utf-8",{ignoreBOM:true});
  let next = 1;
  class CloseEvent extends Event {
    constructor(type,init = {}) {
      super(type,init);
      this.code = init.code ?? 0;
      this.reason = init.reason ?? "";
      this.wasClean = !!init.wasClean;
    }
  }
  class WebSocket extends EventTarget {
    #id = next++;
    #url;
    #state = 0;
    #protocol = "";
    #binaryType = "blob";
    #buffered = 0;
    onopen = null;
    onmessage = null;
    onerror = null;
    onclose = null;

    constructor(url,protocols = []) {
      super();
      if (!arguments.length) throw TypeError("URL required");
      try {
        this.#url = new URL(String(url),location.href).href.replace(/^http/,"ws");
        if (!/^wss?:/.test(this.#url) || this.#url.includes("#")) throw Error();
      } catch {
        throw new DOMException("Invalid WebSocket URL","SyntaxError");
      }
      const list = typeof protocols === "string" ? [protocols] : Array.from(protocols,String);
      if (new Set(list).size !== list.length || list.some(p=>!/^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/.test(p)))
        throw new DOMException("Invalid WebSocket protocol","SyntaxError");
      sockets.set(this.#id,(event,bytes)=>this.#receive(event,bytes));
      if (!connect(this.#id,this.#url,list.join(", "))) this.#fail();
    }
    get url() { return this.#url; }
    get protocol() { return this.#protocol; }
    get extensions() { return ""; }
    get readyState() { return this.#state; }
    get bufferedAmount() { return this.#buffered; }
    get binaryType() { return this.#binaryType; }
    set binaryType(value) {
      if (value === "blob" || value === "arraybuffer") this.#binaryType = value;
    }
    send(value) {
      if (!arguments.length) throw TypeError("Data required");
      if (this.#state === 0) throw new DOMException("Still connecting","InvalidStateError");
      const binary = value instanceof Blob || value instanceof ArrayBuffer || ArrayBuffer.isView(value);
      const bytes = bytesOf(binary ? value : String(value));
      this.#buffered += bytes.byteLength;
      if (this.#state === 1 && !send(this.#id,bytes,binary)) this.#fail();
    }
    close(code,reason = "") {
      reason = String(reason);
      if (code !== undefined && code !== 1000 && !(Number.isInteger(code) && code >= 3000 && code <= 4999))
        throw new DOMException("Invalid close code","InvalidAccessError");
      if (bytesOf(reason).length > 123) throw new DOMException("Close reason too long","SyntaxError");
      if (this.#state >= 2) return;
      if (!this.#state || !close(this.#id,code ?? (reason ? 1000 : 0),reason)) this.#fail();
      else this.#state = 2;
    }
    #fail() {
      this.#state = 2;
      release(this.#id);
      setTimeout(()=>this.#receive({kind:"close",code:1006}),0);
    }
    #receive(event,bytes) {
      if (this.#state === 3) return;
      if (event.kind === "close") {
        sockets.delete(this.#id);
        release(this.#id);
        this.#state = 3;
        try { if (!event.wasClean) fire(this,new Event("error")); }
        finally { fire(this,new CloseEvent("close",event)); }
      } else if (event.sent != null) {
        this.#buffered -= event.sent;
      } else if (event.kind === "open" && !this.#state) {
        this.#state = 1;
        this.#protocol = event.protocol;
        fire(this,new Event("open"));
      } else if (this.#state === 1) {
        const data = event.kind === "text" ? decode.decode(bytes)
          : this.#binaryType === "blob" ? new Blob([bytes]) : bytes.buffer;
        fire(this,new MessageEvent("message",{origin:new URL(this.#url).origin,data}));
      }
    }
  }
  for (const [name,value] of Object.entries({CONNECTING:0,OPEN:1,CLOSING:2,CLOSED:3}))
    for (const target of [WebSocket,WebSocket.prototype])
      Object.defineProperty(target,name,{value,enumerable:true});
  globalThis.WebSocket = WebSocket;
  globalThis.CloseEvent = CloseEvent;
  globalThis.__socketEvent = (event,bytes) => sockets.get(event.id)?.(event,bytes);
})
