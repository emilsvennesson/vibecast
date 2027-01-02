// The native closure owns the imported key. Only the Web Crypto operations
// below can invoke it, and only for the usages selected at import.
globalThis.__installSubtle = (crypto,bytes,importCtr) => {
  const internal = Symbol();
  const includes = Function.call.bind(Array.prototype.includes);
  let apply;
  class CryptoKey {
    #apply;
    #usages;
    #algorithm;
    constructor(token,operation,length,usages) {
      if (token !== internal) throw TypeError("Illegal constructor");
      this.#apply = operation;
      this.#algorithm = {name:"AES-CTR",length};
      this.#usages = Object.freeze(usages);
    }
    get type() { return "secret"; }
    get extractable() { return false; }
    get algorithm() { return this.#algorithm; }
    get usages() { return this.#usages; }
    static {
      apply = (key,usage,iv,bits,data) => {
        if (!includes(key.#usages,usage)) throw new DOMException("Invalid usage","InvalidAccessError");
        return key.#apply(iv,bits,data);
      };
    }
  }
  function check(algorithm) {
    const name = typeof algorithm === "string" ? algorithm : algorithm.name;
    if (name === undefined) throw TypeError("Missing algorithm");
    if (String(name).toUpperCase() !== "AES-CTR")
      throw new DOMException("Unsupported algorithm","NotSupportedError");
  }
  function transform(usage,algorithm,key,data) {
    check(algorithm);
    const counter = bytes(algorithm.counter);
    const bits = Math.trunc(+algorithm.length);
    if (!Number.isInteger(bits) || bits < 0 || bits > 255) throw TypeError("Invalid length");
    if (counter.length !== 16 || bits < 1 || bits > 128)
      throw new DOMException("Invalid counter","OperationError");
    const input = bytes(data);
    if (input.length > 16*1024*1024) throw new DOMException("Input too large","OperationError");
    const output = apply(key,usage,Array.from(counter),bits,input.toBase64());
    if (output == null) throw new DOMException("Operation failed","OperationError");
    return Uint8Array.fromBase64(output).buffer;
  }
  class SubtleCrypto {
    constructor() { throw TypeError("Illegal constructor"); }
    async importKey(format,data,algorithm,extractable,usages) {
      if (this !== subtle) throw TypeError();
      check(algorithm);
      if (format !== "raw" || extractable) throw new DOMException("Unsupported import","NotSupportedError");
      const permissions = Array.from(usages);
      if (!permissions.length || permissions.some(u=>u!=="encrypt" && u!=="decrypt"))
        throw new DOMException("Invalid key usages","SyntaxError");
      const raw = bytes(data);
      if (![16,24,32].includes(raw.length)) throw new DOMException("Invalid key size","DataError");
      const operation = importCtr(Array.from(raw));
      if (!operation) throw new DOMException("Import failed","OperationError");
      return new CryptoKey(internal,operation,raw.length*8,permissions);
    }
    async encrypt(algorithm,key,data) {
      if (this !== subtle) throw TypeError();
      return transform("encrypt",algorithm,key,data);
    }
    async decrypt(algorithm,key,data) {
      if (this !== subtle) throw TypeError();
      return transform("decrypt",algorithm,key,data);
    }
  }
  const subtle = Object.create(SubtleCrypto.prototype);
  Object.defineProperty(Crypto.prototype,"subtle",{enumerable:true,configurable:true,get(){
    if (this !== crypto) throw TypeError();
    return subtle;
  }});
  __exposeMedia(CryptoKey);
  __exposeMedia(SubtleCrypto);
};
