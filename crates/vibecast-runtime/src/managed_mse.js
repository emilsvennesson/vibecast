// MSE 2 managed buffering uses the same presentation and eviction budget
// as MediaSource. Only the notifications and fetch policy differ.
globalThis.__bufferedChangeEvent = ranges => {
  class BufferedChangeEvent extends Event {
    #added;
    #removed;
    get addedRanges() { return this.#added; }
    get removedRanges() { return this.#removed; }
    get [Symbol.toStringTag]() { return "BufferedChangeEvent"; }
    constructor(type,init = {}) {
      if (!arguments.length) throw TypeError();
      super(type,init);
      const {addedRanges = ranges(),removedRanges = ranges()} = init ?? {};
      if (!(addedRanges instanceof TimeRanges) || !(removedRanges instanceof TimeRanges))
        throw TypeError("Expected TimeRanges");
      this.#added = addedRanges;
      this.#removed = removedRanges;
    }
  }
  return BufferedChangeEvent;
};
globalThis.__installManaged = (MediaSource,SourceBuffer,ranges,dispatch,coversPosition,expose) => {
  const BufferedChangeEvent = __bufferedChangeEvent(ranges);
  delete globalThis.__bufferedChangeEvent;
  class ManagedSourceBuffer extends SourceBuffer {
    get [Symbol.toStringTag]() { return "ManagedSourceBuffer"; }
  }
  const streaming = new WeakSet();
  class ManagedMediaSource extends MediaSource {
    get streaming() {
      if (!(this instanceof ManagedMediaSource)) throw TypeError();
      return streaming.has(this);
    }
    get [Symbol.toStringTag]() { return "ManagedMediaSource"; }
  }
  expose(BufferedChangeEvent);
  expose(ManagedSourceBuffer,["bufferedchange"]);
  expose(ManagedMediaSource,["startstreaming","endstreaming"]);

  // Both lists are sorted and non-overlapping. Subtract b from a without
  // coalescing holes or rounding away short frames.
  function difference(a,b) {
    const data = [];
    let j = 0;
    for (let i = 0; i < a.length; i++) {
      let start = a.start(i);
      const end = a.end(i);
      while (j < b.length && b.end(j) <= start) j++;
      while (j < b.length && b.start(j) < end) {
        if (start < b.start(j)) data.push(start,b.start(j));
        start = b.end(j);
        if (start >= end) break;
        j++;
      }
      if (start < end) data.push(start,end);
    }
    return ranges(data);
  }
  function changed(buffer,before,after) {
    if (!(buffer instanceof ManagedSourceBuffer)) return;
    const addedRanges = difference(after,before), removedRanges = difference(before,after);
    if (!addedRanges.length && !removedRanges.length) return;
    const event = new BufferedChangeEvent("bufferedchange",{addedRanges,removedRanges});
    Promise.resolve().then(()=>dispatch(buffer,event));
  }
  function monitor(source) {
    if (!(source instanceof ManagedMediaSource)) return;
    const el = source.element;
    let needed = source.readyState !== "closed" && !el.error;
    // Stop at ten seconds of continuous data, resume below five. A
    // complete tail can play through even when shorter than the target.
    for (let i = 0; needed && i < el.buffered.length; i++) {
      if (!coversPosition(el,i)) continue;
      const end = el.buffered.end(i);
      const complete = source.readyState === "ended" && end >= el.duration;
      needed = !complete && end - el.currentTime < (source.streaming ? 10 : 5);
      break;
    }
    if (source.streaming === needed) return;
    if (needed) streaming.add(source);
    else streaming.delete(source);
    const event = new Event(needed ? "startstreaming" : "endstreaming");
    Promise.resolve().then(()=>dispatch(source,event));
  }
  return {changed,monitor,ManagedMediaSource,ManagedSourceBuffer};
};
