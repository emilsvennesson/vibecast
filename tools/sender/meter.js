// Count rendered input frames. Leave the output silent.
class Meter extends AudioWorkletProcessor {
  item = 0;
  count = 0;
  last = null;

  process([channels]) {
    if (this.item === 2 && this.count && currentFrame - this.last > sampleRate / 5) {
      this.port.postMessage([2, 0, this.count]);
      return false;
    }
    if (channels.length !== 2) return true;
    for (let i = 0; i < channels[0].length; ++i) {
      const frame = currentFrame + i;
      const left = Math.abs(channels[0][i]);
      const right = Math.abs(channels[1][i]);
      if (Math.max(left, right) < 0.001) continue;
      const channel = right > left ? 1 : 0;
      if (channel !== this.item % 2) {
        if (this.last === null) continue;
        this.port.postMessage([this.item++, frame - this.last - 1, this.count]);
        this.count = 0;
      }
      this.count++;
      this.last = frame;
    }
    return true;
  }
}
registerProcessor("meter", Meter);
