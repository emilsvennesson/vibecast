// Expose EME only to secure Window contexts. The host owns the profiles.
(select => {
  const internal = Symbol();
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
      // License transport alone cannot acknowledge CDM operations.
      throw new DOMException("Session control unavailable","NotSupportedError");
    }
    get [Symbol.toStringTag]() { return "MediaKeySystemAccess"; }
  }
  Object.defineProperty(globalThis,"MediaKeySystemAccess",{
    value:MediaKeySystemAccess,writable:true,configurable:true,
  });
  for (const key of ["keySystem","getConfiguration","createMediaKeys"])
    Object.defineProperty(MediaKeySystemAccess.prototype,key,{enumerable:true});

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
