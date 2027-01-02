// A Cast player has one playback target. Register every async test with
// WPT immediately, then give callback-style tests that target in turn.
(() => {
  const register = globalThis.async_test;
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
    return register(test => {
      pending.push([test, callback]);
      start();
    }, ...args);
  };
})();
