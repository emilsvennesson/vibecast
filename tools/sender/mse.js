const context = cast.framework.CastReceiverContext.getInstance();
const namespace = "urn:x-cast:test.fragments";
let source, buffers, video;
function append(buffer,bytes) {
  return new Promise((resolve,reject) => {
    const trace = [];
    buffer.onupdatestart = () => trace.push(buffer.updating);
    buffer.onupdate = () => trace.push(buffer.updating);
    buffer.onerror = () => reject(Error("append"));
    buffer.onupdateend = () => {
      if (trace.join() !== "true,false" || buffer.updating) reject(Error("update events"));
      else resolve();
    };
    buffer.appendBuffer(bytes);
    if (!buffer.updating) reject(Error("not updating"));
  });
}
context.addCustomMessageListener(namespace,async event=>{
  const reply = data => context.sendCustomMessage(namespace,event.senderId,data);
  let step = "open";
  try {
    if (!source) {
      video = document.createElement("video");
      source = new MediaSource();
      const opened = new Promise(resolve => source.onsourceopen=resolve);
      const url = URL.createObjectURL(source);
      video.src = url;
      await opened;
      if (event.data.duration) source.duration = event.data.duration;
      URL.revokeObjectURL(url);
      step = "types";
      if (MediaSource.isTypeSupported('video/webm; codecs="vp9"')) throw Error();
      buffers = ['video/mp4; codecs="avc1.42c01e"','audio/mp4; codecs="mp4a.40.2"']
        .map(t=>source.addSourceBuffer(t));
      const aborted = [];
      buffers[0].onabort = () => aborted.push("abort");
      buffers[0].onupdateend = () => aborted.push("end");
      buffers[0].appendBuffer(new Uint8Array([0,1,2]));
      buffers[0].abort();
      await Promise.resolve();
      if (aborted.join() !== "abort,end") throw Error("abort events");
    }
    for (const [i,buffer] of buffers.entries()) {
      for (const name of event.data.tracks[i]) {
        step = name;
        const bytes = new Uint8Array(await (await fetch("/"+name)).arrayBuffer());
        await append(buffer,bytes.subarray(0,5));
        await append(buffer,bytes.subarray(5));
      }
    }
    step = "play";
    if (event.data.last) source.endOfStream();
    else if (video.paused) await video.play();
    step = "presentation duration";
    const duration = event.data.duration ?? (event.data.last ? 12 : Infinity);
    if (source.duration !== duration || video.duration !== duration ||
        video.seekable.length !== 1 || video.seekable.start(0) !== 0 ||
        video.seekable.end(0) !== (duration === Infinity ? video.buffered.end(0) : duration))
      throw Error("incorrect duration or seek bounds");
    reply({type:"ready",start:video.buffered.start(0),end:video.buffered.end(0),state:source.readyState});
  } catch(e) {reply({type:"failure",step,reason:e.message});}
});
context.start();
