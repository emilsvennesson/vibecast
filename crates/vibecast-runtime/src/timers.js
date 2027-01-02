// Document-local timers. Each heap owns its callbacks and numeric IDs.
// The receiver scheduler only needs the earliest deadline for each document.
globalThis.__timers = (() => {
  const timers = new Map();
  let nextTimer = 1;
  function schedule(fn, delay, repeat, args) {
    if (typeof fn !== "function" || timers.size >= 192) throw Error("invalid timer");
    const id = nextTimer++;
    const ms = Math.min(86400000, Math.max(10, Number(delay) || 0));
    timers.set(id, {fn, args, due: Date.now() + ms, repeat: repeat ? ms : 0});
    return id;
  }
  globalThis.setTimeout = (fn, delay, ...args) => schedule(fn, delay, false, args);
  globalThis.setInterval = (fn, delay, ...args) => schedule(fn, delay, true, args);
  globalThis.clearTimeout = globalThis.clearInterval = id => timers.delete(id);
  function deadline() {
    return timers.size ? Math.min(...[...timers.values()].map(t => t.due)) : null;
  }
  function run() {
    const pending = [];
    const now = Date.now();
    for (const [id, timer] of [...timers]) {
      if (!timers.has(id) || timer.due > now) continue;
      if (timer.repeat) timer.due = now + timer.repeat;
      else timers.delete(id);
      pending.push(timer.fn(...timer.args));
    }
    return pending;
  }
  return {deadline,run};
})();
