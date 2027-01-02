// The same script runs in the receiver page and as its classic worker.
if (typeof window !== "undefined") {
  const context = cast.framework.CastReceiverContext.getInstance();
  const namespace = "urn:x-cast:test.fragments";
  const video = document.createElement("video");
  const worker = new Worker("/mse-worker.js");
  const added = [];
  for (const list of [video.audioTracks,video.videoTracks])
    list.onaddtrack = e=>{
      if (e instanceof TrackEvent && e.isTrusted && e.target === list) added.push(e.track);
    };
  const attached = new Promise((resolve,reject)=>{
    worker.onerror = reject;
    worker.onmessage = ({data})=>{
      video.srcObject = data;
      resolve();
    };
  });
  context.addCustomMessageListener(namespace,async event=>{
    const reply = data => context.sendCustomMessage(namespace,event.senderId,data);
    try {
      await attached;
      if ("language" in event.data) {
        const list = [...video.audioTracks];
        if (list.length !== 3 || !video.videoTracks[0].selected) throw Error("missing tracks");
        for (const [i,track] of list.entries()) track.enabled = i === event.data.language;
      }
      if (event.data.selection) {
        video.audioTracks[0].enabled = event.data.selection.includes("audio");
        video.videoTracks[0].selected = event.data.selection.includes("video");
      }
      const result = await new Promise((resolve,reject)=>{
        worker.onerror = reject;
        worker.onmessage = e=>resolve(e.data);
        worker.postMessage(event.data);
      });
      if (result.type === "languages") {
        result.names = [...video.audioTracks].map(t=>t.language);
      } else if (result.type === "ready") {
        if (video.buffered.length !== 1 || video.duration !== result.duration)
          throw Error("worker and window timelines differ");
        if (added.length !== 4 || [...video.audioTracks,...video.videoTracks].some(t=>
            !added.includes(t) || t.sourceBuffer !== null))
          return reply({type:"failure",step:"worker buffer visible in window"});
        if (video.paused) await video.play();
        result.start = video.buffered.start(0);
        result.end = video.buffered.end(0);
      } else if (result.type === "selection") result.selected = video.videoTracks.selectedIndex;
      else if (result.type === "removed") video.onseeking = ()=>reply({type:"seeking",time:video.currentTime});
      reply(result);
    } catch { reply({type:"failure",step:"window"}); }
  });
  context.start();
} else {
  const source = new MediaSource();
  const type = 'video/mp4; codecs="avc1.42c01e,mp4a.40.2"';
  const opened = new Promise(resolve=>source.onsourceopen=resolve);
  postMessage(source.handle,[source.handle]);
  let buffer;
  function update(operation) {
    return new Promise((resolve,reject)=>{
      buffer.onupdateend = resolve;
      buffer.onerror = reject;
      operation();
    });
  }
  async function append(file) {
    const response = await fetch("/route/" + file);
    if (!response.ok || !response.redirected || response.url !== new URL(file,location.href).href)
      throw Error();
    for await (const chunk of response.body) {
      await update(()=>buffer.appendBuffer(chunk));
    }
  }
  onmessage = async ({data})=>{
    try {
      await opened;
      buffer ??= source.addSourceBuffer(type);
      if (["audioTracks","videoTracks","textTracks"].some(key=>key in buffer))
        return postMessage({type:"failure",step:"track list exposed to worker"});
      if ("language" in data) {
        if (source.activeSourceBuffers[0] !== buffer) throw Error();
        postMessage({type:"languages"});
      } else if (data.selection) {
        postMessage({type:"selection",active:source.activeSourceBuffers.length});
      } else if (data.remove) {
        await update(()=>buffer.remove(2.5,3));
        if (source.readyState !== "open" || buffer.buffered.length !== 2) throw Error();
        postMessage({type:"removed"});
      } else if (data.clip) {
        await update(()=>buffer.remove(0,Infinity));
        buffer.timestampOffset = -2;
        buffer.appendWindowStart = 0.5;
        buffer.appendWindowEnd = 5.51;
        for (const file of data.clip[0]) await append(file);
        buffer.abort();
        source.endOfStream();
        postMessage({type:"clipped"});
      } else {
        if (data.refresh) buffer.changeType(type);
        if (data.clipEnd) buffer.appendWindowEnd = data.clipEnd;
        for (const file of data.tracks[0]) await append(file);
        if (data.replace) await append(data.tracks[0][2]);
        if (data.last) source.endOfStream();
        postMessage({type:"ready",state:source.readyState,duration:source.duration});
      }
    } catch { postMessage({type:"failure",step:"worker"}); }
  };
}
