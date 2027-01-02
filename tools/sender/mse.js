const context = cast.framework.CastReceiverContext.getInstance();
const namespace = "urn:x-cast:test.fragments";
let source, buffers, video;
const sizes = [];
let initialSize;
const streaming = [];
let evictions = 0;
function update(buffer,action) {
  return new Promise((resolve,reject) => {
    const trace = [];
    buffer.onupdatestart = () => trace.push(buffer.updating);
    buffer.onupdate = () => trace.push(buffer.updating);
    buffer.onerror = () => reject(Error("append"));
    buffer.onupdateend = () => {
      if (trace.join() !== "true,false" || buffer.updating) reject(Error("update events"));
      else resolve();
    };
    action();
    if (!buffer.updating) reject(Error("not updating"));
  });
}
function append(buffer,bytes) {
  return update(buffer,()=>buffer.appendBuffer(bytes));
}
function expectError(name,action) {
  try { action(); } catch(e) {
    if (e.name !== name) throw e;
    if (name === "TypeError" ? !(e instanceof TypeError) : !(e instanceof DOMException))
      throw Error("wrong exception class for "+name);
    return;
  }
  throw Error("missing "+name);
}
const transitions = [];
async function removeMiddle() {
  const [v,a] = buffers;
  const before = video.buffered, videoEnd = v.buffered.end(0);
  for (const [start,end] of [[-1,2],[1,1],[NaN,2],[2,NaN]])
    expectError("TypeError",()=>v.remove(start,end));
  const pending = update(v,()=>v.remove(2,4));
  expectError("InvalidStateError",()=>v.abort());
  expectError("InvalidStateError",()=>v.remove(0,1));
  await pending;
  if (before.length !== 1 || a.buffered.length !== 1 ||
      video.seekable.end(0) !== before.end(0)) throw Error("range snapshot");
  for (const r of [v.buffered,video.buffered]) {
    if (r.length !== 2 || r.start(0) !== 0 || r.end(0) !== 2 ||
        r.start(1) !== 4 || r.end(1) !== (r === v.buffered ? videoEnd : before.end(0))) throw Error("missing gap");
  }
}
context.addCustomMessageListener(namespace,async event=>{
  const reply = data => context.sendCustomMessage(namespace,event.senderId,data);
  let step = "open";
  try {
    if (event.data.direct) {
      const clip = document.createElement("video");
      const manager = context.getPlayerManager();
      const session = [manager.getStats().decodedFrames];
      const first = clip.getVideoPlaybackQuality();
      const events = [];
      for (const name of ["resize","loadedmetadata","playing"]) {
        clip.addEventListener(name, e=>{
          events.push([e.type,clip.videoWidth,clip.videoHeight,e.isTrusted]);
          if (name === "playing") clip.pause();
        });
      }
      let paused;
      clip.onpause = () => {
        paused = clip.getVideoPlaybackQuality();
        const stats = manager.getStats();
        reply({type:"paused",dimensions:[stats.width,stats.height]});
      };
      clip.onended = () => {
        const current = clip.getVideoPlaybackQuality();
        session.push(manager.getStats().decodedFrames);
        clip.removeAttribute("src");
        const frames = [first.totalVideoFrames,paused.totalVideoFrames,current.totalVideoFrames,
          clip.getVideoPlaybackQuality().totalVideoFrames];
        reply({type:"direct",events,session,frames,
          reset:[clip.videoWidth,clip.videoHeight,clip.readyState]});
      };
      clip.src = "/sample.mp4";
      await clip.play();
      return;
    }
    if (event.data.decoderFailure) {
      step = "prepare decoder failure";
      if (event.data.reopen) await update(buffers[0],()=>buffers[0].remove(10,Infinity));
      const events = [];
      source.onsourceended = ()=>events.push("sourceended");
      video.onerror = e=>{
        events.push("error");
        let rejected = false;
        try { buffers[0].appendBuffer(new Uint8Array()); }
        catch (error) { rejected = error.name === "InvalidStateError"; }
        reply({type:"decoderError",events,code:video.error?.code,
          valid:e.isTrusted && video.error instanceof MediaError && rejected &&
            video.paused && !video.ended && !video.seeking &&
            video.networkState === video.NETWORK_IDLE && source.readyState === "ended"});
      };
      reply({type:"armed"});
      return;
    }
    if (event.data.transitions) {
      reply({type:"transitions",events:transitions});
      return;
    }
    if ("language" in event.data) {
      step = "select multiplexed audio";
      const list = [...video.audioTracks];
      if (list.length !== 3 || list.some((t,i)=>buffers[0].audioTracks[i] !== t) ||
          video.videoTracks.length !== 1 || !video.videoTracks[0].selected)
        throw Error("multiplexed track metadata");
      for (const [i,track] of list.entries()) track.enabled = i === event.data.language;
      reply({type:"languages",names:list.map(t=>t.language)});
      return;
    }
    if (event.data.selection) {
      step = "track selection";
      const audio = video.audioTracks[0], picture = video.videoTracks[0];
      if (audio !== buffers.at(-1).audioTracks.getTrackById(audio.id) ||
          picture !== buffers[0].videoTracks.getTrackById(picture.id) ||
          audio.sourceBuffer !== buffers.at(-1) || picture.sourceBuffer !== buffers[0] ||
          audio.id === picture.id) throw Error("track identity");
      audio.enabled = event.data.selection.includes("audio");
      picture.selected = event.data.selection.includes("video");
      reply({type:"selection",active:source.activeSourceBuffers.length,
        selected:video.videoTracks.selectedIndex});
      return;
    }
    if (event.data.sizes) {
      reply({type:"sizes",sizes});
      return;
    }
    if (event.data.surround) {
      step = event.data.surround;
      const audio = buffers[1];
      await update(audio,()=>audio.remove(0,Infinity));
      audio.changeType(`audio/mp4; codecs="${step}"`);
      audio.timestampOffset = 0;
      await append(audio,await (await fetch("/"+step+".mp4")).arrayBuffer());
      reply({type:"surround",end:audio.buffered.end(0)});
      return;
    }
    if (event.data.splice) {
      step = "audio splice";
      const audio = buffers[1];
      if (event.data.init) {
        audio.changeType('audio/mp4; codecs="mp4a.40.2"');
        await append(audio,await (await fetch("/"+event.data.init)).arrayBuffer());
      }
      audio.timestampOffset = -1.5;
      await append(audio,await (await fetch("/"+event.data.splice)).arrayBuffer());
      reply({type:"spliced"});
      return;
    }
    if (event.data.clip) {
      step = "append window";
      for (const [i,buffer] of buffers.entries()) {
        await update(buffer,()=>buffer.remove(0,Infinity));
        buffer.mode = "segments";
        buffer.timestampOffset = -2;
        buffer.appendWindowStart = 0.5;
        buffer.appendWindowEnd = 5.51;
        for (const name of event.data.clip[i]) {
          const data = await (await fetch("/"+name)).arrayBuffer();
          await append(buffer,data);
        }
        buffer.abort();
        if (buffer.appendWindowStart !== 0 || buffer.appendWindowEnd !== Infinity)
          throw Error("abort must reset the window");
      }
      if (video.buffered.length !== 1 || video.buffered.start(0) !== 2 ||
          video.buffered.end(0) !== 5.5) throw Error("clipped range");
      source.endOfStream();
      reply({type:"clipped"});
      return;
    }
    if (event.data.remove) {
      step = "remove";
      const ended = source.readyState === "ended";
      if (ended) expectError("TypeError",()=>buffers[0].remove(source.duration+1,Infinity));
      let reopened = false;
      source.onsourceopen = ()=>{reopened = true;};
      if (ended) {
        const [v,a] = buffers;
        await update(v,()=>v.remove(2.5,3));
        if (v.buffered.end(0) !== 2.5 || v.buffered.start(1) !== 4)
          throw Error("video must resume at next keyframe");
        if (a) await update(a,()=>a.remove(2.5,3));
        const tick = time => (Math.ceil((time - a.timestampOffset)*48000/1024)*1024 +
          a.timestampOffset*48000)/48000;
        if (a && (a.buffered.end(0) !== tick(2.5) || a.buffered.start(1) !== tick(3)))
          throw Error("audio frame boundary");
      } else {
        await removeMiddle();
        for (const name of ["timeupdate","waiting","canplay","playing"]) {
          video.addEventListener(name,()=>{
            if (name !== "timeupdate" || video.readyState < 3)
              transitions.push([name,video.readyState,video.currentTime,video.seeking]);
          });
        }
      }
      if (ended !== reopened || source.readyState !== "open") throw Error("sourceopen");
      video.onseeking = ()=>reply({type:"seeking",time:video.currentTime});
      reply({type:"removed"});
      return;
    }
    if (event.data.refill) {
      const events = [];
      video.onwaiting = () => events.push("waiting");
      video.onseeked = () => {
        events.push("seeked");
        if (video.seeking || video.buffered.start(0) > 4 || video.buffered.end(0) <= 4)
          reply({type:"failure",step:"seek completion"});
        else reply({type:"seeked", events,time:video.currentTime});
      };
      video.onseeking = async () => {
        events.push("seeking");
        reply({type:"seeking",time:video.currentTime});
        if (video.currentTime === 1) return; // Hold the refill for a superseding seek.
        try {
          if (!video.seeking || video.buffered.length || source.duration !== 40)
            throw Error("missing seek state");
          for (const [i,buffer] of buffers.entries()) {
            for (const name of event.data.refill[i])
              await append(buffer,await (await fetch("/"+name)).arrayBuffer());
          }
        } catch(e) {reply({type:"failure",step:"refill",reason:e.message});}
      };
      reply({type:"armed"});
      return;
    }
    if (!source) {
      video = document.createElement("video");
      if (video.videoWidth !== 0 || video.videoHeight !== 0) throw Error("initial dimensions");
      video.onresize = () => sizes.push([video.videoWidth,video.videoHeight]);
      video.onloadedmetadata = () => { initialSize = sizes.at(-1); };
      source = event.data.managed ? new ManagedMediaSource() : new MediaSource();
      if (event.data.managed) {
        source.onstartstreaming = source.onendstreaming = () => streaming.push(source.streaming);
      }
      expectError("TypeError",()=>source.addSourceBuffer(""));
      expectError("NotSupportedError",()=>source.addSourceBuffer("invalid"));
      expectError("InvalidStateError",()=>source.endOfStream());
      const opened = new Promise(resolve => source.onsourceopen=resolve);
      const url = URL.createObjectURL(source);
      video.src = url;
      await opened;
      if (event.data.duration) source.duration = event.data.duration;
      URL.revokeObjectURL(url);
      step = "types";
      if (event.data.checkCodecs &&
          (MediaSource.isTypeSupported('video/mp4; codecs="vp09.00.30.08"') !== (event.data.highCodec === "vp9") ||
           MediaSource.isTypeSupported("video/webm") ||
           MediaSource.isTypeSupported('video/webm; codecs="vp9"') !== (event.data.highCodec === "vp9") ||
           MediaSource.isTypeSupported('video/webm; codecs="vp8"')))
        throw Error("VP9 capability mismatch");
      if (event.data.checkCodecs &&
          (MediaSource.isTypeSupported('video/mp4; codecs="av01.0.05M.10"') !== (event.data.highCodec === "av1") ||
           MediaSource.isTypeSupported('video/mp4; codecs="av01.0.00M.10.0.110.09.16.09.0"') !== (event.data.highCodec === "av1") ||
           MediaSource.isTypeSupported('video/mp4; codecs="av01.0.05M.10.0"') ||
           MediaSource.isTypeSupported('video/mp4; codecs="av01.0.05M.12"')))
        throw Error("AV1 capability mismatch");
      const types = event.data.tracks.length === 1 ? ['video/mp4; codecs="mp4a.40.2, avc1.42c01e"']
        : ['video/mp4; codecs="avc1.42c01e"','audio/mp4; codecs="mp4a.40.2"'];
      // A receiver can omit the codecs parameter and rely on the MP4 init.
      if (types.length === 1) types[0] = "video/mp4";
      buffers = types.map(t=>source.addSourceBuffer(t));
      if (event.data.managed) {
        for (const buffer of buffers) buffer.onbufferedchange = e => {
          if (e.removedRanges.length) evictions++;
        };
      }
      expectError("IndexSizeError",()=>buffers[0].buffered.start(0));
      expectError("QuotaExceededError",()=>source.addSourceBuffer('audio/mp4; codecs="mp4a.40.2"'));
      if (Number.isNaN(source.duration)) expectError("TypeError",()=>buffers[0].remove(0,1));
      const aborted = [];
      buffers[0].onabort = () => aborted.push("abort");
      const ended = new Promise(resolve=>buffers[0].onupdateend = () => {
        aborted.push("end");
        resolve();
      });
      buffers[0].appendBuffer(new Uint8Array([0,1,2]));
      buffers[0].abort();
      await Promise.resolve();
      if (aborted.length) throw Error("abort delivered as a microtask");
      await ended;
      if (aborted.join() !== "abort,end") throw Error("abort events");
    }
    for (const [i,buffer] of buffers.entries()) {
      if (event.data.sequence && i === 0) buffer.mode = "sequence";
      if (event.data.refresh) {
        step = "changeType";
        const type = buffers.length === 1 ? 'video/mp4; codecs="mp4a.40.2,mp4a.40.2,mp4a.40.2,avc1.42c01e"' :
          i === 0 ? 'video/mp4; codecs="avc1.42c01e"' : 'audio/mp4; codecs="mp4a.40.2"';
        const before = buffer.buffered.end(0), mode = buffer.mode;
        // A type change resets the parser, including an incomplete box.
        await append(buffer,new Uint8Array([0,0,0]));
        const vp9 = event.data.webm ? "video/webm" : 'video/mp4; codecs="vp09.00.30.08"';
        const videoType = {
          av1: 'video/mp4; codecs="av01.0.05M.10"',
          hevc: 'video/mp4; codecs="hvc1.2.4.L63.90"',
          vp9,
        }[event.data.highCodec] ?? type;
        buffer.changeType(i === 0 ? videoType : type);
        if (buffer.mode !== mode || buffer.buffered.end(0) !== before) throw Error("lost buffered data");
      }
      if (event.data.sequence && i === 0) buffer.timestampOffset = buffer.buffered.end(0);
      if (i === 1) buffer.appendWindowEnd = event.data.audioEnd ?? Infinity;
      if (event.data.clipEnd) buffer.appendWindowEnd = event.data.clipEnd;
      for (const name of event.data.tracks[i]) {
        step = name;
        const bytes = new Uint8Array(await (await fetch("/"+name)).arrayBuffer());
        await append(buffer,bytes.subarray(0,5));
        await append(buffer,bytes.subarray(5));
      }
    }
    if (!event.data.last && !event.data.duration && event.data.tracks[1]?.length) {
      step = "second media element";
      const other = new MediaSource(), audio = document.createElement("audio");
      const opened = new Promise(resolve=>other.onsourceopen=resolve);
      audio.src = URL.createObjectURL(other);
      await opened;
      let metadata = 0;
      audio.onloadedmetadata = ()=>metadata++;
      const secondary = other.addSourceBuffer("audio/mp4");
      const [header,first,second] = event.data.tracks[1];
      await append(secondary,await (await fetch("/"+header)).arrayBuffer());
      if (metadata !== 1 || audio.readyState !== audio.HAVE_METADATA || Number.isNaN(other.duration))
        throw Error("metadata before playback");
      step = "start with a future fragment";
      const pending = audio.play();
      const later = await (await fetch("/"+second)).arrayBuffer();
      await append(secondary,later);
      if (audio.readyState !== audio.HAVE_METADATA || audio.currentTime !== 0 ||
          secondary.buffered.start(0) <= 1) throw Error("skipped initial gap");
      audio.pause();
      if (await pending.then(()=>"resolved",error=>error.name) !== "AbortError")
        throw Error("played without the first fragment");
      await update(secondary,()=>secondary.remove(0,Infinity));
      step = "paused readiness";
      const readiness = [];
      for (const name of ["loadeddata","canplay","seeking","seeked"])
        audio.addEventListener(name,()=>readiness.push(name));
      await append(secondary,await (await fetch("/"+first)).arrayBuffer());
      if (!audio.paused || audio.readyState < audio.HAVE_FUTURE_DATA ||
          readiness.join() !== "loadeddata,canplay") throw Error("paused readiness");
      if (source.readyState !== "open" || secondary.buffered.end(0) >= buffers[1].buffered.end(0))
        throw Error("shared source state");
      if (other.activeSourceBuffers[0] !== secondary) throw Error("missing active buffer");
      const oldEnd = secondary.buffered.end(0);
      expectError("InvalidStateError",()=>{other.duration = oldEnd - 0.1;});
      other.duration = oldEnd - 1/48000;
      if (other.duration !== oldEnd || audio.duration !== oldEnd)
        throw Error("duration truncated the last audio frame");
      const init = await (await fetch("/"+event.data.tracks[1][0])).arrayBuffer();
      await append(secondary,init);
      if (secondary.buffered.end(0) !== oldEnd || metadata !== 1)
        throw Error("repeated initialization changed buffered media");
      other.duration = 6;
      audio.currentTime = 3;
      if (!audio.seeking) throw Error("pending seek");
      await Promise.resolve();
      if (audio.readyState !== audio.HAVE_METADATA || readiness.at(-1) !== "seeking")
        throw Error("unbuffered seek");
      await append(secondary,later);
      if (audio.seeking || !audio.paused || audio.currentTime !== 3 ||
          audio.readyState < audio.HAVE_CURRENT_DATA ||
          readiness.join() !== "loadeddata,canplay,seeking,canplay,seeked")
        throw Error("paused seek completion");
      expectError("NotFoundError",()=>source.removeSourceBuffer(secondary));
      const events = [];
      secondary.onabort = ()=>events.push("abort");
      secondary.onupdateend = ()=>events.push("end");
      other.activeSourceBuffers.onremovesourcebuffer = ()=>events.push("active");
      const removedBuffer = new Promise(resolve=>other.sourceBuffers.onremovesourcebuffer = ()=>{
        events.push("removed");
        resolve();
      });
      secondary.appendBuffer(new Uint8Array([0,1]));
      other.removeSourceBuffer(secondary);
      expectError("InvalidStateError",()=>secondary.abort());
      expectError("InvalidStateError",()=>secondary.buffered);
      const replacement = other.addSourceBuffer('audio/mp4; codecs="mp4a.40.2"');
      await removedBuffer;
      if (events.join() !== "abort,end,active,removed" || other.activeSourceBuffers.length ||
          other.sourceBuffers[0] !== replacement || replacement.buffered.length)
        throw Error("removeSourceBuffer lifecycle");
      step = "play before data";
      const stalled = new Promise(resolve=>audio.onwaiting=resolve);
      const playBeforeData = audio.play();
      await stalled;
      audio.pause();
      if (await playBeforeData.then(()=>"resolved",error=>error.name) !== "AbortError")
        throw Error("play resolved without data");
      step = "generated audio timestamps";
      replacement.changeType("audio/aac");
      if (replacement.mode !== "sequence" || MediaSource.isTypeSupported('audio/aac; codecs="aac"'))
        throw Error("ADTS type or mode");
      expectError("TypeError",()=>{replacement.mode = "segments";});
      replacement.timestampOffset = 0.5;
      const adts = new Uint8Array(await (await fetch("/audio.aac")).arrayBuffer());
      for (let pos = 0; pos < adts.length; pos += 1023)
        await append(replacement,adts.subarray(pos,pos+1023));
      if (replacement.buffered.length !== 1 || replacement.buffered.start(0) !== 0.5 ||
          replacement.buffered.end(0) !== 1.524 || replacement.timestampOffset !== 1.524)
        throw Error("ADTS clock");
      if (event.data.extraAudio !== undefined) {
        for (const codec of ["ac-3","ec-3","mp4a.A5","mp4a.A6"]) {
          if (MediaSource.isTypeSupported("audio/mp4; codecs="+codec) !== event.data.supportsAc3AndEac3)
            throw Error("unexpected codec support for "+codec);
        }
        const types = ["audio/mpeg", ...["mp4a.69","mp4a.6B","mp4a.40.5","mp4a.67","fLaC"]
          .map(c=>`audio/mp4; codecs="${c}"`)];
        for (const type of types)
          if (MediaSource.isTypeSupported(type) !== event.data.extraAudio)
            throw Error("unexpected codec support for "+type);
      }
      if (event.data.extraAudio) {
        step = "MPEG audio";
        replacement.changeType("audio/mpeg");
        expectError("TypeError",()=>{replacement.mode = "segments";});
        const start = replacement.timestampOffset;
        const mp3 = new Uint8Array(await (await fetch("/audio.mp3")).arrayBuffer());
        for (let pos = 0; pos < mp3.length; pos += 521)
          await append(replacement,mp3.subarray(pos,pos+521));
        if (replacement.buffered.length !== 1 ||
            Math.abs(replacement.buffered.end(0) - start - event.data.mp3Packets*1152/44100) > 1/44100)
          throw Error("MP3 clock");
      }
      replacement.changeType("audio/mp4");
      if (replacement.mode !== "sequence") throw Error("lost sequence mode");
      replacement.mode = "segments";
      other.removeSourceBuffer(replacement);
      if (event.data.extraAudio) {
        step = "FLAC in MP4";
        const lossless = other.addSourceBuffer('audio/mp4; codecs="fLaC"');
        await append(lossless,new Uint8Array(await (await fetch("/audio.flac.mp4")).arrayBuffer()));
        if (lossless.audioTracks.length !== 1 || lossless.buffered.length !== 1 ||
            lossless.buffered.start(0) !== 0 || lossless.buffered.end(0) !== 1.25)
          throw Error("FLAC timeline");
        other.removeSourceBuffer(lossless);
        step = "alternate MP4 audio";
        const dual = other.addSourceBuffer('audio/mp4; codecs="mp4a.40.2,mp4a.40.2"');
        const added = [], removed = [];
        dual.audioTracks.onaddtrack = e=>added.push(e);
        dual.audioTracks.onremovetrack = e=>removed.push(e);
        const pair = await (await fetch("/dual.mp4")).arrayBuffer();
        await append(dual,pair);
        const [main,alt] = dual.audioTracks;
        if (audio.audioTracks.length !== 2 || audio.audioTracks.getTrackById(alt.id) !== alt ||
            main.language !== "eng" || alt.language !== "swe" || !main.enabled || alt.enabled)
          throw Error("audio track metadata");
        main.enabled = false;
        if (other.activeSourceBuffers.length) throw Error("inactive audio buffer");
        alt.enabled = true;
        await append(dual,pair);
        if (other.activeSourceBuffers[0] !== dual || !audio.buffered.length ||
            dual.audioTracks[1] !== alt || !alt.enabled || main.enabled)
          throw Error("alternate selection lost on reappend");
        other.removeSourceBuffer(dual);
        await Promise.resolve();
        for (const events of [added,removed]) {
          if (events.length !== 2 || events[0].track !== main || events[1].track !== alt ||
              events.some(e=>!(e instanceof TrackEvent) || !e.isTrusted || e.target !== dual.audioTracks))
            throw Error("track events");
        }
        if (audio.audioTracks.length || dual.audioTracks.length || main.sourceBuffer || alt.sourceBuffer)
          throw Error("stale audio tracks");
      }
      step = "WebM audio";
      const opusType = 'audio/webm; codecs="opus"';
      if (!MediaSource.isTypeSupported(opusType) ||
          (event.data.checkCodecs && MediaSource.isTypeSupported('audio/webm; codecs="vorbis"') !== event.data.webm))
        throw Error("WebM codec support");
      const opus = other.addSourceBuffer(opusType);
      const bytes = new Uint8Array(await (await fetch("/audio.webm")).arrayBuffer());
      await append(opus,bytes.subarray(0,53));
      await append(opus,bytes.subarray(53));
      if (opus.audioTracks.length !== 1 || opus.buffered.length !== 1 ||
          opus.buffered.start(0) !== 0 || opus.buffered.end(0) !== 1.231)
        throw Error("Opus clock");
      opus.timestampOffset = 2;
      await append(opus,bytes);
      if (opus.buffered.length !== 2) throw Error("missing Opus gap");
      const next = opus.buffered.start(1);
      audio.currentTime = next - 0.001;
      await Promise.resolve();
      if (!audio.seeking || audio.readyState !== audio.HAVE_METADATA)
        throw Error("seek crossed a gap");
      const waiting = new Promise(resolve=>audio.onwaiting=resolve);
      const pendingPlay = audio.play();
      await waiting;
      audio.pause();
      const reason = await pendingPlay.then(()=>"resolved",error=>error.name);
      if (reason !== "AbortError" || !audio.paused) throw Error("pause during pending play");
      audio.currentTime = next - 0.0000005;
      await Promise.resolve();
      if (audio.seeking || audio.readyState < audio.HAVE_CURRENT_DATA)
        throw Error("rounded seek missed range");
      step = "duration below playhead";
      await update(opus,()=>opus.remove(next,Infinity));
      other.duration = opus.buffered.end(0);
      if (!audio.seeking || audio.currentTime !== other.duration)
        throw Error("duration did not start seek");
      await Promise.resolve();
      if (!audio.seeking) throw Error("seek finished without data");
      opus.timestampOffset = other.duration;
      await append(opus,bytes);
      if (audio.seeking || audio.currentTime !== 1.231 || audio.readyState < audio.HAVE_CURRENT_DATA)
        throw Error("append did not complete seek");
      other.removeSourceBuffer(opus);
      if (event.data.opusHead) {
        step = "multichannel Opus description";
        const description = new Uint8Array(event.data.opusHead);
        const skip = new DataView(description.buffer).getUint16(10,true);
        const encoded = other.addSourceBuffer({audioConfig:{
          codec:"opus",numberOfChannels:8,sampleRate:48000,description,
        }});
        description.fill(0);
        const data = await (await fetch("/first.opus")).arrayBuffer();
        await encoded.appendEncodedChunks(new EncodedAudioChunk({type:"key",timestamp:0,duration:20000,data}));
        if (encoded.buffered.length !== 1 || encoded.buffered.end(0) !== (960-skip)/48000)
          throw Error("multichannel Opus pre-skip");
        other.removeSourceBuffer(encoded);
      }
      const picture = other.addSourceBuffer("video/mp4");
      for (const name of event.data.tracks[0].slice(0,2))
        await append(picture,await (await fetch("/"+name)).arrayBuffer());
      if (picture.videoTracks.length !== 1 || picture.audioTracks.length || picture.buffered.length !== 1)
        throw Error("inferred video tracks");
      if (event.data.webm) {
        step = "video-only container switch";
        const track = picture.videoTracks[0];
        for (const type of ["video/webm","video/mp4"]) {
          picture.changeType(type);
          const before = picture.buffered.end(0);
          picture.timestampOffset = before;
          for (const file of event.data.tracks[0].slice(0,2)) {
            const name = type === "video/webm" ? "high-" + file.replace(".m4s",".webm") : file;
            await append(picture,await (await fetch("/"+name)).arrayBuffer());
          }
          if (picture.videoTracks[0] !== track || picture.audioTracks.length ||
              picture.buffered.length !== 1 || picture.buffered.end(0) <= before)
            throw Error("changed inferred track set");
        }
      }
      other.removeSourceBuffer(picture);
      step = "multiplexed WebM";
      const combined = 'video/webm; codecs="opus, vp9"';
      if (event.data.checkCodecs &&
          (MediaSource.isTypeSupported(combined) !== (event.data.highCodec === "vp9") ||
           MediaSource.isTypeSupported('video/webm; codecs="vp8,opus"')))
        throw Error("multiplexed codec capabilities");
      if (event.data.webm) {
        const mux = other.addSourceBuffer(combined);
        const data = new Uint8Array(await (await fetch("/mux.webm")).arrayBuffer());
        await append(mux,data.subarray(0,7));
        mux.abort();
        await append(mux,data.subarray(0,311));
        await append(mux,data.subarray(311));
        if (mux.audioTracks.length !== 1 || mux.videoTracks.length !== 1 ||
            mux.buffered.length !== 1 || mux.buffered.end(0) !== 1.24)
          throw Error("multiplexed WebM tracks");
        mux.changeType('video/webm; codecs="vp9,vorbis"');
        mux.timestampOffset = 1.24;
        await append(mux,new Uint8Array(await (await fetch("/vorbis.webm")).arrayBuffer()));
        if (mux.audioTracks.length !== 1 || mux.videoTracks.length !== 1 ||
            mux.buffered.end(mux.buffered.length-1) < 2.45)
          throw Error("multiplexed WebM changeType");
        other.removeSourceBuffer(mux);
      }
      const finalBuffer = other.addSourceBuffer("audio/mp4");
      step = "secondary network failure";
      await append(finalBuffer,init);
      const failed = new Promise(resolve=>audio.onerror=resolve);
      other.endOfStream("network");
      await failed;
      if (audio.error.code !== MediaError.MEDIA_ERR_NETWORK || other.readyState !== "ended" ||
          video.error || source.readyState !== "open") throw Error("shared error state");
      expectError("InvalidStateError",()=>finalBuffer.appendBuffer(init));
      URL.revokeObjectURL(audio.src);
      audio.removeAttribute("src");
      if (audio.error || other.readyState !== "closed" || source.readyState !== "open")
        throw Error("unrelated detach");
      step = "recover after network error";
      if (audio.currentTime !== 0 || audio.currentSrc || audio.ended || !audio.paused)
        throw Error("detached playback state");
      const retry = new MediaSource();
      const reopened = new Promise(resolve=>retry.onsourceopen=resolve);
      audio.src = URL.createObjectURL(retry);
      await reopened;
      const fresh = retry.addSourceBuffer("audio/mp4");
      await append(fresh,init);
      await append(fresh,await (await fetch("/"+first)).arrayBuffer());
      if (audio.error || audio.readyState !== audio.HAVE_FUTURE_DATA || audio.currentTime !== 0)
        throw Error("replacement source not ready");
      URL.revokeObjectURL(audio.src);
      audio.removeAttribute("src");
    }
    if (event.data.roundtrip) {
      step = "remove";
      await removeMiddle();
      await append(buffers[0],await (await fetch("/"+event.data.tracks[0][2])).arrayBuffer());
    }
    if (event.data.replace) {
      step = "replace buffered fragment";
      const buffer = buffers[0], end = buffer.buffered.end(0);
      // Reuse the first video fragment at two seconds. For a multiplexed
      // stream retry the original second fragment with both track clocks.
      const separate = buffers.length === 2;
      const name = event.data.tracks[0][separate ? 1 : 2];
      if (separate) buffer.timestampOffset = 2;
      await append(buffer,await (await fetch("/"+name)).arrayBuffer());
      buffer.timestampOffset = 0;
      if (buffer.buffered.length !== 1 || buffer.buffered.end(0) !== end)
        throw Error("replacement changed coverage");
    }
    if (event.data.sequence && buffers[0].timestampOffset !== 6) throw Error("sequence offset");
    if (video.buffered.length !== 1) throw Error("unfilled gap");
    step = "play";
    if (event.data.last) source.endOfStream();
    else if (video.paused) await video.play();
    step = "presentation duration";
    const duration = event.data.duration ?? (event.data.last ? (event.data.clipEnd ?? 12) : Infinity);
    if (source.duration !== duration || video.duration !== duration ||
        video.seekable.length !== 1 || video.seekable.start(0) !== 0 ||
        video.seekable.end(0) !== (duration === Infinity ? video.buffered.end(0) : duration))
      throw Error("incorrect duration or seek bounds");
    reply({type:"ready",start:video.buffered.start(0),end:video.buffered.end(0),state:source.readyState,sizes,initialSize,streaming,evictions});
  } catch(e) {reply({type:"failure",step,reason:e.message});}
});
context.start();
