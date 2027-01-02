// Exercise the shipped adapter without starting a browser or accessing a CDM.
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";

const source = readFileSync(new URL("../assets/eme.js",import.meta.url),"utf8");
const profile = {
  keySystem:"example.fixture",
  configuration:{sessionTypes:["temporary"],distinctiveIdentifier:"not-allowed",persistentState:"not-allowed"},
};
const target = {documentId:"doc",elementId:1,keysId:2};

function fixture(MediaSource = {isTypeSupported:()=>true}) {
  const frames = [];
  const video = Object.assign(new EventTarget(),{
    mediaKeys:null,
    async setMediaKeys(keys) { this.mediaKeys = keys; },
  });
  const sessions = [];
  const nativeKeys = {
    createSession(type) {
      assert.equal(type,"temporary");
      const closed = Promise.withResolvers();
      const session = Object.assign(new EventTarget(),{
        closed:closed.promise,
        keyStatuses:new Map(),
        expiration:NaN,
        async generateRequest(kind,bytes) {
          assert.equal(kind,"cenc");
          assert.deepEqual([...bytes],[1,2]);
          this.sessionId = "native-" + sessions.length;
          this.dispatchEvent(Object.assign(new Event("message"),{
            messageType:"license-request",message:Uint8Array.of(0,255).buffer,
          }));
        },
        async update(bytes) {
          if (bytes[0] !== 1) throw new TypeError("private diagnostic");
          this.keyStatuses.set(Uint8Array.of(7).buffer,"usable");
          this.expiration = 42;
          this.dispatchEvent(new Event("keystatuseschange"));
        },
        async close() { closed.resolve("closed-by-application"); },
      });
      sessions.push(session);
      return session;
    },
  };
  const navigator = {
    async requestMediaKeySystemAccess(system,[config]) {
      if (system !== profile.keySystem) throw new Error("unavailable");
      assert.equal(config.persistentState,"not-allowed");
      return {getConfiguration:()=>config,createMediaKeys:async()=>nativeKeys};
    },
  };
  const Adapter = runInNewContext(source+"\nBrowserEme",{navigator,MediaSource,isSecureContext:true,DOMException,atob,btoa});
  const adapter = new Adapter(video,[profile],frame=>frames.push(frame.reply));
  let id = 0;
  async function command(name,params={},origin="https://receiver.example") {
    const requestId = ++id;
    await adapter.handle({type:"eme",documentId:"doc",origin,requestId,operation:{name,...params}});
    return frames.find(f=>f.requestId === requestId)?.result;
  }
  async function attach() {
    assert.equal((await command("createMediaKeys",{...profile,keysId:2})).type,"done");
    assert.equal((await command("setMediaKeys",{elementId:1,keysId:2})).type,"done");
  }
  return {Adapter,adapter,attach,command,video,nativeKeys,sessions,frames,navigator};
}

test("probe and create require temporary sessions and no identifiers",async()=>{
  const {Adapter,command} = fixture();
  const profiles = await Adapter.profiles(["unavailable",profile.keySystem]);
  assert.equal(profiles.length,1);
  const configuration = {...profile.configuration,persistentState:"required"};
  assert.equal((await command("createMediaKeys",{...profile,configuration,keysId:2})).value,"NotSupportedError");
  assert.equal((await command("load",{keysId:2,handle:1,sessionId:"prior"})).value,"NotSupportedError");
});

test("the browser advertises only the CENC codecs accepted together by the CDM",async()=>{
  const {Adapter,navigator} = fixture();
  for (const kinds of [["audio","video"],["audio"],["video"]]) {
    navigator.requestMediaKeySystemAccess = async (_,candidates) => {
      const selected = candidates.find(c => ["audio","video"].every(kind =>
        Boolean(c[kind+"Capabilities"]?.length) === kinds.includes(kind)));
      if (!selected) throw new DOMException("Unsupported combination","NotSupportedError");
      const config = {...selected};
      for (const kind of kinds) {
        const name = kind+"Capabilities";
        const codec = kind === "audio" ? "opus" : "vp09.00.20.08";
        config[name] = selected[name].filter(c => c.encryptionScheme === "cenc" &&
          c.contentType === kind+'/mp4; codecs="'+codec+'"');
        if (!config[name].length) throw new DOMException("Unsupported codec","NotSupportedError");
      }
      return {getConfiguration:()=>config};
    };
    const profiles = await Adapter.profiles([profile.keySystem]);
    assert.equal(profiles.length,1,kinds.join("+"));
    for (const kind of ["audio","video"]) {
      const accepted = profiles[0].configuration[kind+"Capabilities"] || [];
      assert.equal(accepted.length,kinds.includes(kind) ? 1 : 0);
    }
  }
});

test("direct EME only offers MP4 types the player can buffer",async()=>{
  for (const codec of ["avc1.4d401f","hvc1.1.6.L120.B0","hev1.2.4.L153.B0","av01.0.05M.08","mp4a.40.2","ac-3","ec-3",
    "vp09.02.40.10","vp09.02.51.10","av01.0.08M.10","av01.0.13M.10"]) {
    const kind = ["mp4a.40.2","ac-3","ec-3"].includes(codec) ? "audio" : "video";
    const contentType = kind+'/mp4; codecs="'+codec+'"';
    const {Adapter} = fixture({isTypeSupported:type=>type === contentType});
    const [offer] = await Adapter.profiles([profile.keySystem]);
    assert.deepEqual(JSON.parse(JSON.stringify(offer.configuration[kind+"Capabilities"])),
      ["cenc","cbcs","cbcs-1-9"].map(encryptionScheme=>({contentType,encryptionScheme})));
    assert.equal(offer.configuration[kind === "video" ? "audioCapabilities" : "videoCapabilities"],undefined);
  }
  for (const MediaSource of [null,{isTypeSupported:()=>false}]) {
    const {Adapter,navigator} = fixture(MediaSource);
    let probes = 0;
    navigator.requestMediaKeySystemAccess = () => { probes++; };
    assert.equal((await Adapter.profiles([profile.keySystem])).length,0);
    assert.equal(probes,0);
  }
});

test("DASH binds only to the same CDM and stops on stale attachments",async()=>{
  const {adapter,attach,command,video,nativeKeys} = fixture();
  await attach();
  assert.equal(video.mediaKeys,nativeKeys);
  const player = {configure(config) { this.config = config; return true; }};
  const stream = {eme:target,contentType:"application/dash+xml"};
  for (const mismatch of [{documentId:"old"},{elementId:2},{keysId:3}]) {
    assert.throws(()=>adapter.configure(player,{...stream,eme:{...target,...mismatch}}));
  }
  assert.throws(()=>adapter.configure(player,{...stream,drm:{}}));
  assert.equal((await command("setMediaKeys",{keysId:null,elementId:1},"https://other.example")).type,"error");
  adapter.configure(player,stream);
  const process = player.config.manifest.dash.manifestPreprocessorTXml;
  const track = {children:[{tagName:"ContentProtection"},{tagName:"SegmentTemplate"}]};
  process({children:[track]});
  assert.equal(track.children.length,1);
  assert.equal(track.children[0].tagName,"SegmentTemplate");
  let duplicate = 0;
  video.addEventListener("encrypted",()=>duplicate++);
  video.dispatchEvent(new Event("encrypted"));
  assert.equal(duplicate,0);
  await adapter.release("doc");
  assert.equal(video.mediaKeys,null);
  assert.throws(()=>process(track));
  adapter.configure(player,{});
  assert.equal(player.config.manifest.dash.manifestPreprocessorTXml,undefined);
  video.dispatchEvent(new Event("encrypted"));
  assert.equal(duplicate,1);
});

test("update publishes key statuses before a delayed native change event",async()=>{
  const {attach,command,frames,sessions} = fixture();
  await attach();
  await command("generateRequest",{handle:5,keysId:2,sessionType:"temporary",initDataType:"cenc",initData:"AQI="});
  sessions[0].update = async function() {
    this.keyStatuses.set(Uint8Array.of(7).buffer,"usable");
  };
  await command("update",{handle:5,response:"AQ=="});
  assert.equal(frames.at(-1).result.type,"done");
  const statuses = frames.find(f=>f.result.value?.name==="statuses");
  assert.equal(statuses?.result.value.entries[0][1],"usable");
});

test("native session events, rejected updates and release use the attached keys",async()=>{
  const {adapter,attach,command,frames,sessions,video} = fixture();
  await attach();
  const generate = handle => command("generateRequest",{
    keysId:2,handle,sessionType:"temporary",initDataType:"cenc",initData:"AQI=",
  });
  assert.equal((await generate(5)).value,"native-1");
  assert.equal(frames.at(-2).result.type,"session");
  assert.equal(frames.at(-1).result.value.message,"AP8=");
  assert.equal((await command("update",{handle:5,response:"AA=="})).value,"TypeError");
  assert.equal(frames.some(f=>f.result.value?.name==="statuses"),false);
  assert.equal(JSON.stringify(frames).includes("private diagnostic"),false);
  assert.equal((await command("update",{handle:5,response:"AQ=="})).type,"done");
  const statuses = frames.find(f=>f.result.value?.name==="statuses").result.value;
  assert.equal(statuses.entries[0][0],"Bw==");
  assert.equal(statuses.entries[0][1],"usable");
  assert.equal(statuses.handle,5);
  await command("close",{handle:5});
  assert.ok(frames.some(f=>f.result.value?.reason==="closed-by-application"));
  await generate(6);
  const count = frames.length;
  await adapter.dispose();
  await sessions[1].closed;
  sessions[1].dispatchEvent(new Event("keystatuseschange"));
  assert.equal(frames.length,count);
  assert.equal(video.mediaKeys,null);
});

async function registeredPlayer(MediaSource = {isTypeSupported:()=>true},drm = {[profile.keySystem]:true},textTracks = [],display = {}) {
  const {video,nativeKeys,navigator,adapter} = fixture();
  await adapter.dispose();
  Object.assign(video,{buffered:[],pause() {}});
  const messages = [], loads = [];
  let socket;
  class Socket extends EventTarget {
    static OPEN = 1;
    readyState = 1;
    constructor() {
      super();
      socket = this;
      queueMicrotask(()=>this.dispatchEvent(new Event("open")));
    }
    send(data) { messages.push(JSON.parse(data)); }
  }
  class Player extends EventTarget {
    static isBrowserSupported() { return true; }
    static probeSupport() { return typeof drm === "function" ? drm() : {drm}; }
    attach(element) { this.element = element; }
    getNetworkingEngine() { return null; }
    getVariantTracks() { return this.variants ?? []; }
    getTextTracks() { return textTracks; }
    isTextTrackVisible() { return false; }
    getConfiguration() { return {abr:{enabled:true}}; }
    configure(config) { this.config = config; return true; }
    isLive() { return false; }
    trickPlay() {}
    load() {
      loads.push({player:this,element:this.element,keys:this.element.mediaKeys,
        parser:this.config.manifest?.dash?.manifestPreprocessorTXml});
    }
  }
  const element = () => Object.assign(new EventTarget(),{
    dataset:{},appendChild() {},prepend() {},replaceChildren() {},
  });
  const document = {getElementById:id=>id==="video" ? video : element(),
    head:element(),createElement:element,createTextNode:element,querySelectorAll:()=>[]};
  Object.assign(navigator,display.navigator,{mediaCapabilities:display.mediaCapabilities});
  const window = {setTimeout,clearTimeout,...display,document,MediaSource,location:new URL("https://player.example/"),navigator,WebSocket:Socket,
    isSecureContext:true,DOMException,atob,btoa,setInterval() {},shaka:{Player,polyfill:{installAll() {}}}};
  window.window = window;
  const player = readFileSync(new URL("../assets/player.js",import.meta.url),"utf8");
  runInNewContext(source+"\n"+player,window);
  const tick = () => new Promise(resolve=>setImmediate(resolve));
  await tick();

  async function send(command) {
    socket.dispatchEvent(new MessageEvent("message",{data:JSON.stringify(command)}));
    await tick();
  }
  return {caps:messages[0].player.capabilities,messages,loads,video,nativeKeys,send};
}

test("state uses decoded dimensions and the active variant dynamic range",async()=>{
  const {messages,loads,video,send} = await registeredPlayer();
  const streams = [{url:"https://player.example/film.mpd",contentType:"application/dash+xml"}];
  await send({type:"load",sessionId:"cast",media:{loadId:1,autoplay:false,streams}});
  assert.equal(messages.at(-1).videoInfo,undefined);
  Object.assign(video,{videoWidth:1280,videoHeight:720,paused:true,readyState:4});
  const track = {active:true,width:3840,height:2160,videoCodec:"avc1.4d401e"};
  loads[0].player.variants = [{active:false,hdr:"PQ"},track];
  for (const [hdr,expected] of [["SDR","sdr"],["HLG","hdr"],["PQ","hdr"],[null,"sdr"]]) {
    track.hdr = hdr;
    video.dispatchEvent(new Event("resize"));
    assert.deepEqual(messages.at(-1).videoInfo,{width:1280,height:720,hdrType:expected});
  }
  track.videoCodec = "dvh1.05.06";
  Object.assign(video,{videoWidth:1920,videoHeight:1080});
  video.dispatchEvent(new Event("resize"));
  assert.deepEqual(messages.at(-1).videoInfo,{width:1920,height:1080,hdrType:"dv"});
  video.videoWidth = 0;
  video.dispatchEvent(new Event("resize"));
  assert.equal(messages.at(-1).videoInfo,undefined);
});

test("state reports only measured playback metrics for the ready player",async()=>{
  const {messages,loads,video,send} = await registeredPlayer();
  const streams = [{url:"https://player.example/film.mpd",contentType:"application/dash+xml"}];
  await send({type:"load",sessionId:"cast",media:{loadId:9,autoplay:false,streams}});
  assert.equal(messages.at(-1).metrics,undefined);
  Object.assign(video,{paused:true,videoWidth:640,videoHeight:360,readyState:4});
  loads[0].player.getStats = ()=>({estimatedBandwidth:5400000,streamBandwidth:2100000,
    loadLatency:0,manifestTimeSeconds:0.21,liveLatency:Infinity,licenseTime:NaN,
    maxSegmentDuration:-1,stallsDetected:3,gapsJumped:0.5,privateField:"private"});
  video.dispatchEvent(new Event("resize"));
  assert.deepEqual(messages.at(-1).metrics,{estimatedBandwidth:5400000,streamBandwidth:2100000,
    loadLatency:0,manifestTimeSeconds:0.21,stallsDetected:3});
});

test("paused track changes publish bounded CAF choices without player internals",async()=>{
  const {messages,loads,video,send} = await registeredPlayer();
  const streams = [{url:"https://player.example/film.mpd",contentType:"application/dash+xml"}];
  await send({type:"load",sessionId:"cast",media:{loadId:9,autoplay:false,streams}});
  Object.assign(video,{paused:true,readyState:4});
  const player = loads[0].player;
  const variant = {timestamp:123.5,type:"variant",fromAdaptation:true,bandwidth:1250000};
  const text = {timestamp:124,type:"text",fromAdaptation:false,bandwidth:null};
  const switchHistory = [{...variant,id:73,privateField:"private"}];
  player.getStats = ()=>({switchHistory});
  player.dispatchEvent(new Event("adaptation"));
  assert.deepEqual(messages.at(-1).metrics.switchHistory,[variant]);
  player.dispatchEvent(new Event("textchanged"));
  assert.equal(messages.at(-1).metrics,undefined);
  switchHistory.push({...variant,bandwidth:NaN},{...text,id:42});
  player.dispatchEvent(new Event("textchanged"));
  assert.deepEqual(messages.at(-1).metrics.switchHistory,[variant,text]);
  for (let i=0;i<130;i++) switchHistory.push({...variant,timestamp:125+i});
  player.dispatchEvent(new Event("variantchanged"));
  const choices = messages.at(-1).metrics.switchHistory;
  assert.equal(choices.length,128);
  assert.equal(choices[0].timestamp,127);
  assert.equal(choices.at(-1).timestamp,254);
});

test("quality samples include dropped frames and the last report at EOF",async()=>{
  const {messages,video,send} = await registeredPlayer();
  const streams = [{url:"https://player.example/film.mpd",contentType:"application/dash+xml"}];
  await send({type:"load",sessionId:"cast",media:{loadId:9,autoplay:false,streams}});
  assert.equal(messages.at(-1).videoQuality,undefined);
  let total = 100;
  Object.assign(video,{videoWidth:640,videoHeight:360,paused:true,readyState:4,
    getVideoPlaybackQuality:()=>({creationTime:12,totalVideoFrames:total,droppedVideoFrames:2})});
  video.dispatchEvent(new Event("resize"));
  assert.deepEqual(messages.at(-1).videoQuality,{totalVideoFrames:100,droppedVideoFrames:2});
  total = 115;
  video.dispatchEvent(new Event("ended"));
  assert.equal(messages.at(-1).idleReason,"FINISHED");
  assert.equal(messages.at(-1).loadId,9);
  assert.deepEqual(messages.at(-1).videoQuality,{totalVideoFrames:115,droppedVideoFrames:2});
});

test("forced text and regular subtitles retain distinct Cast IDs",async()=>{
  const text = [{id:1,language:"sv",forced:true},{id:2,language:"sv"}];
  const {messages,send} = await registeredPlayer(undefined,{},text);
  const tracks = [{type:"TEXT",trackId:7,language:"sv"}];
  const streams = [{url:"https://player.example/film.mpd",contentType:"application/dash+xml"}];
  await send({type:"load",sessionId:"cast",media:{autoplay:false,tracks,streams}});
  const report = messages.find(m=>m.type === "tracks");
  assert.equal(report.tracks.length,2);
  assert.deepEqual(report.tracks.find(t=>t.trackId<0).roles,["forced-subtitle"]);
  assert.equal(report.tracks.find(t=>t.trackId===7).roles,undefined);
});

test("registration preserves separate HD and UHD decoder predictions",async()=>{
  const {caps} = await registeredPlayer({isTypeSupported:type=>type.includes("avc1")},{},[],{
    screen:{width:3840,height:2160},
    mediaCapabilities:{async decodingInfo({video}) {
      if (video.width===1920 && video.framerate===30) throw Error();
      const supported = video.width===1920 || video.framerate<=30;
      return {supported,smooth:video.width===1920,powerEfficient:false};
    }},
  });
  assert.deepEqual(caps.videoDecoding.map(p=>[p.codec,p.width,p.framerate,p.supported,p.smooth]),[
    ["avc1.64002a",1920,60,true,true],
    ["avc1.640033",3840,30,true,false],
    ["avc1.640034",3840,60,false,false],
  ]);
  assert.ok(caps.videoDecoding.every(p=>p.bitrate>0 && !p.powerEfficient));
});

test("a stalled Shaka probe still allows clear player registration",async()=>{
  const {caps} = await registeredPlayer(undefined,()=>new Promise(()=>{}),[],{
    setTimeout:fn=>process.nextTick(fn),
  });
  assert.deepEqual(caps.drm,[]);
  assert.deepEqual(caps.emeProfiles,[]);
  assert.ok(caps.videoCodecs.includes("h264"));
});

test("registration retains completed CDM probes and ignores late grants",async()=>{
  const late = Promise.withResolvers();
  let requests = 0;
  const {caps,messages} = await registeredPlayer(undefined,{[profile.keySystem]:true,"other.system":true},[],{
    setTimeout:fn=>process.nextTick(fn),
    navigator:{async requestMediaKeySystemAccess(system,[config]) {
      requests++;
      if (system === "other.system") await late.promise;
      return {getConfiguration:()=>config};
    }},
  });
  assert.equal(requests,2);
  assert.deepEqual(caps.drm.map(d=>d.system),[profile.keySystem,"other.system"]);
  assert.deepEqual(caps.emeProfiles.map(p=>p.keySystem),[profile.keySystem]);
  late.resolve();
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(messages.filter(m=>m.type==="register").length,1);
});

test("a stalled frame-rate query cannot discard completed results or block registration",async()=>{
  const {caps} = await registeredPlayer({isTypeSupported:type=>type.includes("avc1")},{},[],{
    setTimeout:fn=>process.nextTick(fn),
    mediaCapabilities:{async decodingInfo({video}) {
      if (video.framerate===60) return new Promise(()=>{});
      return {supported:true,smooth:true,powerEfficient:false};
    }},
  });
  assert.deepEqual(caps.videoDecoding.map(p=>p.framerate),[30]);
});

test("registration separates HDR formats and ten-bit codecs on a scaled display",async()=>{
  const requests = [];
  const display = {
    screen:{width:1920,height:1080},devicePixelRatio:2,
    matchMedia:query=>({matches:query === "(video-dynamic-range: high)"}),
    mediaCapabilities:{async decodingInfo({type,video}) {
      requests.push({type,video});
      if (video.contentType.includes("av01")) throw Error("unsupported");
      const supported = video.contentType.includes("hvc1") ? video.transferFunction === "pq" :
        video.contentType.includes("vp09") && video.transferFunction === "hlg";
      return {supported};
    }},
  };
  const {caps} = await registeredPlayer(undefined,{},[],display);
  assert.deepEqual(caps.maxResolution,{width:3840,height:2160});
  assert.deepEqual(caps.hdrFormats,["hdr10","hlg"]);
  assert.deepEqual(caps.hdrVideoCodecs,{hdr10:["hvc1"],hlg:["vp09"]});
  assert.ok(requests.length > 0);
  assert.ok(requests.every(({type})=>type==="media-source"));
  assert.ok(requests.some(({video})=>video.colorGamut==="rec2020"));
});

test("HDR uses graphics fallback only without video queries and respects MSE support",async()=>{
  const {caps} = await registeredPlayer({isTypeSupported:type=>type.includes("av01")},{},[],{
    screen:{width:1920,height:1080,devicePixelRatio:1.5},devicePixelRatio:2,
    matchMedia:query=>({matches:query === "(dynamic-range: high)"}),
    mediaCapabilities:{async decodingInfo({video}) {
      return {supported:video.transferFunction==="pq" && video.hdrMetadataType==="smpteSt2086"};
    }},
  });
  assert.deepEqual(caps.maxResolution,{width:2880,height:1620});
  assert.deepEqual(caps.hdrVideoCodecs,{hdr10:["av01"]});
});

test("registration keeps SDR when the video plane or HDR decoding is unavailable",async()=>{
  const graphicsOnly = query => ({matches:query === "(dynamic-range: high)" ||
    query === "(video-dynamic-range: standard)"});
  const high = () => ({matches:true});
  for (const display of [
    {matchMedia:graphicsOnly,mediaCapabilities:{decodingInfo:async({video})=>({supported:!!video.transferFunction})}},
    {matchMedia:high,mediaCapabilities:{decodingInfo:async()=>({supported:true})}},
    {matchMedia:high,mediaCapabilities:{decodingInfo:async()=>{throw Error();}}},
    {matchMedia:high},
  ]) {
    const {caps} = await registeredPlayer(undefined,{},[],display);
    assert.deepEqual(caps.hdrFormats,[]);
    assert.deepEqual(caps.maxResolution,{width:1920,height:1080});
  }
});

test("registration reflects bounded codec probes and available key systems",async()=>{
  const {caps} = await registeredPlayer({
    isTypeSupported(type) {
      if (type.includes('"vp9"')) return true;
      if (type.includes("vp09.")) return Number(type.split(".")[2]) <= 41;
      if (type.includes("av01.")) return parseInt(type.split(".")[2],10) <= 9;
      if (type.includes("avc1.")) return parseInt(type.slice(-3,-1),16) <= 41;
      if (type.includes("hvc1.")) return Number(/L([0-9]+)/.exec(type)[1]) <= 153;
      return false;
    },
  },{"com.widevine.alpha":null,"org.w3.clearkey":{persistentState:false}});
  assert.equal(caps.maxAvcLevelIdc,41);
  assert.equal(caps.maxHevcLevelIdc,153);
  assert.equal(caps.maxVp9Level,41);
  assert.equal(caps.maxAv1LevelIdx,9);
  assert.deepEqual(caps.drm,[{system:"org.w3.clearkey"}]);
  assert.deepEqual(caps.emeProfiles,[]);
});

test("inconclusive browser probes leave decoder levels unspecified",async()=>{
  for (const isTypeSupported of [
    () => true,
    type => !type.includes("64002a") && !type.includes("L120.") &&
      !type.includes("vp09.00.41") && !type.includes("av01.0.09"),
    type => !type.includes("hvc1.") || Number(/L([0-9]+)/.exec(type)[1]) <= (type.includes("hvc1.2.") ? 123 : 153),
    () => false,
  ]) {
    const {caps} = await registeredPlayer({isTypeSupported},{});
    assert.equal(caps.maxAvcLevelIdc,undefined);
    assert.equal(caps.maxHevcLevelIdc,undefined);
    assert.equal(caps.maxVp9Level,undefined);
    assert.equal(caps.maxAv1LevelIdx,undefined);
    assert.deepEqual(caps.drm,[]);
  }
});

test("the player registers probed profiles and loads on the exact element that received MediaKeys",async()=>{
  const {caps,messages,loads,video,nativeKeys,send} = await registeredPlayer();
  assert.equal(caps.emeProfiles[0].keySystem,profile.keySystem);
  const base = {type:"eme",documentId:"doc",origin:"https://receiver.example"};
  await send({...base,requestId:1,operation:{name:"createMediaKeys",keysId:2,...profile}});
  await send({...base,requestId:2,operation:{name:"setMediaKeys",elementId:1,keysId:2}});
  assert.equal(messages.at(-1).reply.result.type,"done");
  const stream = {url:"https://player.example/media/index.mpd",contentType:"application/dash+xml",eme:target};
  await send({type:"load",sessionId:"cast",media:{autoplay:false,streams:[stream]}});
  assert.equal(loads[0].element,video);
  assert.equal(loads[0].keys,nativeKeys);
  assert.equal(typeof loads[0].parser,"function");
  assert.equal(messages.at(-1).playerState,"PAUSED",JSON.stringify(messages.at(-1)));
  video.readyState = 2;
  video.dispatchEvent(new Event("waitingforkey"));
  const wait = messages.at(-1);
  assert.equal(wait.type,"emeReply");
  assert.equal(wait.documentId,"doc");
  assert.equal(wait.reply.requestId,0);
  assert.deepEqual(wait.reply.result.value,{name:"waitingForKey",elementId:1,keysId:2,hasCurrentData:true});
  await send({type:"emeRelease",documentId:"doc"});
  const count = messages.length;
  video.dispatchEvent(new Event("waitingforkey"));
  assert.equal(messages.length,count);
  assert.equal(video.mediaKeys,null);
});

test("release during native attachment detaches and suppresses late replies",async()=>{
  const {adapter,command,frames,video} = fixture();
  await command("createMediaKeys",{...profile,keysId:2});
  const started = Promise.withResolvers(), proceed = Promise.withResolvers();
  video.setMediaKeys = async keys => {
    if (keys) {
      started.resolve();
      await proceed.promise;
    }
    video.mediaKeys = keys;
  };
  const attaching = command("setMediaKeys",{keysId:2,elementId:1});
  await started.promise;
  const released = adapter.release("doc");
  proceed.resolve();
  await Promise.all([attaching,released]);
  assert.equal(video.mediaKeys,null);
  assert.equal(frames.length,1);
});

test("pending MediaKeys count toward the document limit and rejection frees a slot",async()=>{
  const {command,navigator} = fixture();
  const create = keysId => command("createMediaKeys",{...profile,keysId});
  for (let id=1; id<32; id++) assert.equal((await create(id)).type,"done");
  const access = navigator.requestMediaKeySystemAccess;
  const gate = Promise.withResolvers();
  navigator.requestMediaKeySystemAccess = () => gate.promise;
  const pending = create(32);
  navigator.requestMediaKeySystemAccess = access;
  assert.equal((await create(33)).value,"QuotaExceededError");
  gate.reject(new DOMException("Unavailable","NotSupportedError"));
  assert.equal((await pending).value,"NotSupportedError");
  assert.equal((await create(34)).type,"done");
});

test("release during key system negotiation prevents late MediaKeys creation",async()=>{
  const {command,navigator,adapter,frames} = fixture();
  const gate = Promise.withResolvers();
  navigator.requestMediaKeySystemAccess = () => gate.promise;
  const pending = command("createMediaKeys",{...profile,keysId:2});
  await adapter.release("doc");
  let creations = 0;
  gate.resolve({
    getConfiguration:()=>profile.configuration,
    async createMediaKeys() { creations++; return {}; },
  });
  await pending;
  assert.equal(creations,0);
  assert.equal(frames.length,0);
});

test("explicit robustness is advertised only as negotiated with the other track",async()=>{
  const {Adapter,navigator} = fixture({isTypeSupported:type=>/avc1.640028|mp4a/.test(type)});
  navigator.requestMediaKeySystemAccess = async (_, [candidate]) => {
    const video = candidate.videoCapabilities.filter(c=>c.robustness === "HW_SECURE_DECODE" && c.encryptionScheme === "cbcs-1-9");
    const audio = candidate.audioCapabilities.filter(c=>c.robustness === "SW_SECURE_CRYPTO" && c.encryptionScheme === "cbcs");
    if (!video.length && audio.length) throw new DOMException("Unsupported","NotSupportedError");
    const configuration = video.length ? {...candidate,videoCapabilities:video,audioCapabilities:audio} : candidate;
    return {getConfiguration:()=>configuration};
  };
  const offers = await Adapter.profiles(["com.widevine.alpha"]);
  assert.equal(offers.length,2);
  const secure = offers.find(p=>p.configuration.videoCapabilities[0].robustness)?.configuration;
  assert.equal(secure.videoCapabilities.length,1);
  assert.equal(secure.videoCapabilities[0].robustness,"HW_SECURE_DECODE");
  assert.equal(secure.videoCapabilities[0].encryptionScheme,"cbcs-1-9");
  assert.equal(secure.audioCapabilities.length,1);
  assert.equal(secure.audioCapabilities[0].encryptionScheme,"cbcs");
  assert.equal(secure.audioCapabilities[0].robustness,"SW_SECURE_CRYPTO");
});

test("creation rejects a narrowed native configuration and releases the reservation",async()=>{
  const {navigator,command,nativeKeys} = fixture();
  const video = {contentType:'video/mp4; codecs="avc1.640028"',robustness:"secure",encryptionScheme:"cenc"};
  const audio = {contentType:'audio/mp4; codecs="mp4a.40.2"'};
  const configuration = {...profile.configuration,initDataTypes:["cenc","keyids"],
    videoCapabilities:[video],audioCapabilities:[audio]};
  let creations = 0;
  let actual;
  navigator.requestMediaKeySystemAccess = async () => ({
    getConfiguration:()=>actual,
    async createMediaKeys() { creations++; return nativeKeys; },
  });
  const create = () => command("createMediaKeys",{...profile,configuration,keysId:2});
  for (const change of [
    {initDataTypes:["cenc"]}, {audioCapabilities:[]},
    {videoCapabilities:[{...video,robustness:""}]},
    {videoCapabilities:[{...video,encryptionScheme:null}]},
    {videoCapabilities:[{...video,contentType:'video/mp4; codecs="avc1.640029"'}]},
  ]) {
    actual = {...configuration,...change};
    assert.equal((await create()).value,"NotSupportedError");
  }
  assert.equal(creations,0);
  actual = {...configuration,audioCapabilities:[{...audio,robustness:"",encryptionScheme:null}]};
  assert.equal((await create()).type,"done");
  assert.equal(creations,1);
});

test("unsupported robustness leaves only the default configuration",async()=>{
  const {Adapter,navigator} = fixture();
  navigator.requestMediaKeySystemAccess = async (_, [candidate]) => {
    const defaults = entries => entries.filter(c=>!c.robustness);
    return {getConfiguration:()=>({...candidate,
      videoCapabilities:defaults(candidate.videoCapabilities),
      audioCapabilities:defaults(candidate.audioCapabilities),
    })};
  };
  const offers = await Adapter.profiles(["com.widevine.alpha"]);
  assert.equal(offers.length,1);
  assert.ok(offers[0].configuration.videoCapabilities.length);
});

test("surround formats are reported independently when supported in MP4", async () => {
  for (const [codec, expected] of [["ac-3","ac3"],["ec-3","eac3"],["mp4a.40.2",null]]) {
    const {caps} = await registeredPlayer({
      isTypeSupported:type=>type === `audio/mp4; codecs="${codec}"`,
    },{});
    assert.deepEqual([...caps.audioCodecs].filter(c=>c==="ac3" || c==="eac3"),expected ? [expected] : []);
  }
});

test("an audio fallback does not hide a separately supported video configuration",async()=>{
  const {Adapter,navigator} = fixture({isTypeSupported:type=>/avc1.640028|mp4a/.test(type)});
  navigator.requestMediaKeySystemAccess = async (_,candidates) => {
    const selected = candidates.find(c=>!c.audioCapabilities || !c.videoCapabilities);
    if (!selected) throw new DOMException("Unsupported combination","NotSupportedError");
    return {getConfiguration:()=>selected};
  };
  const offers = await Adapter.profiles([profile.keySystem]);
  assert.equal(offers.length,2);
  assert.ok(offers.some(p=>p.configuration.videoCapabilities?.length));
  assert.ok(offers.some(p=>p.configuration.audioCapabilities?.length));
  assert.ok(offers.every(p=>!p.configuration.audioCapabilities || !p.configuration.videoCapabilities));
});

test("the registration deadline preserves audio when the separate video probe stalls",async()=>{
  const {Adapter,navigator} = fixture();
  const deadline = Promise.withResolvers();
  let requests = 0;
  navigator.requestMediaKeySystemAccess = async (_,candidates) => {
    requests++;
    const audio = candidates.find(c=>c.audioCapabilities && !c.videoCapabilities);
    if (audio) return {getConfiguration:()=>audio};
    deadline.resolve();
    return new Promise(()=>{});
  };
  const offers = await Adapter.profiles([profile.keySystem,"other.system"],deadline.promise);
  assert.equal(requests,2);
  assert.equal(offers.length,1);
  assert.ok(offers[0].configuration.audioCapabilities.length);
});
