// The QuickJS shell has native shared buffers but no WebAssembly engine.
// Supply only fixed shared linear memory for BufferSource interoperability.
// No WebAssembly API is installed in receiver applications.
if (!globalThis.WebAssembly) {
  class Memory {
    #buffer;
    constructor({initial,maximum,shared}) {
      if (!shared || maximum === undefined || initial !== maximum)
        throw new TypeError("Only fixed shared memory is supported in the test shell");
      if (!Number.isInteger(initial) || initial < 0 || initial > 65536)
        throw new RangeError("Invalid memory page count");
      this.#buffer = new SharedArrayBuffer(initial * 65536);
    }
    get buffer() { return this.#buffer; }
    grow(delta) {
      if (delta !== 0) throw new RangeError("Memory maximum exceeded");
      return this.#buffer.byteLength / 65536;
    }
  }
  globalThis.WebAssembly = {Memory};
}
