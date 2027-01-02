// Test-player readback for unscaled, full video frames and mono spectra.
// The callbacks are bound to the DASH tracks when the player starts.
for (const canvas of document.querySelectorAll("canvas")) {
  let image;
  const context = {
    drawImage(video, x, y) {
      if (x !== 0 || y !== 0 || !(video instanceof HTMLVideoElement)) throw TypeError();
      const bytes = __wptVideo(video.currentTime,canvas.width,canvas.height);
      if (!bytes) throw Error("No decoded video frame");
      image = new Uint8ClampedArray(Uint8Array.fromBase64(bytes).buffer);
    },
    getImageData(x,y,width,height) {
      if (!image || x || y || width !== canvas.width || height !== canvas.height)
        throw Error("Expected full-frame readback");
      return {data:image.slice(), width, height};
    },
  };
  canvas.getContext = type => {
    if (type !== "2d") return null;
    globalThis.__wptReadback = true;
    return context;
  };
}

globalThis.AudioContext = class AudioContext {
  sampleRate = 48000;
  destination = {};
  createMediaElementSource(media) {
    if (!(media instanceof HTMLMediaElement)) throw TypeError();
    return {connect(node) { node.media = media; return node; }};
  }
  createAnalyser() {
    globalThis.__wptReadback = true;
    const destination = this.destination;
    let previous;
    return {
      fftSize:2048, smoothingTimeConstant:0.8,
      get frequencyBinCount() { return this.fftSize / 2; },
      connect(node) { if (node !== destination) throw TypeError(); },
      getFloatFrequencyData(target) {
        const bins = __wptSpectrum(this.media.currentTime,this.fftSize);
        if (!bins) throw Error("No decoded audio samples");
        if (previous?.length !== bins.length) previous = new Float32Array(bins.length);
        const s = this.smoothingTimeConstant;
        for (let i=0;i<bins.length;i++) {
          previous[i] = s * previous[i] + (1-s) * bins[i];
          if (i < target.length) target[i] = 20 * Math.log10(previous[i]);
        }
      },
    };
  }
};
