// A Cast player has one playback target. Register each selected test with
// WPT immediately, then give callback-style tests that target in turn.
(() => {
  const register = globalThis.async_test;
  const batch = globalThis.wptBatch;
  if (batch) {
    wptReport.registered = [];
    add_completion_callback(tests => wptReport.executed = tests.map(t=>t.name));
  }
  const pending = [];
  let active;
  function start() {
    if (active || !pending.length) return;
    const [test, callback] = pending.shift();
    active = test;
    test.step(callback, test, test);
  }
  add_result_callback(test => {
    if (test !== active) return;
    active = null;
    setTimeout(start, 0);
  });
  globalThis.async_test = (callback, ...args) => {
    if (typeof callback !== "function") return register(callback, ...args);
    if (batch) {
      const index = wptReport.registered.push(args[0]) - 1;
      if (index < batch.start || index >= batch.end) return;
    }
    return register(test => {
      pending.push([test, callback]);
      start();
    }, ...args);
  };
})();
