# Media Source Web Platform Tests

Run from the repository root with Python 3 and the workspace Rust toolchain.

```sh
python3 tools/wpt/mse.py
python3 tools/wpt/mse.py URL-createObjectURL.html
python3 tools/wpt/mse.py mediasource-closed.html mediasource-remove.html
```

The first invocation fetches a pinned sparse checkout of the upstream
[Web Platform Tests](https://github.com/web-platform-tests/wpt/tree/2aa891eb3024f058cba64dd21b947b49320ecafd/media-source)
into `target/wpt/`. The checkout includes upstream licenses and fixtures.
Use `--checkout PATH` for a dedicated sparse checkout at the same revision.
The runner adds missing fixture directories to its sparse checkout.

A loopback server supplies upstream scripts and media. Each document runs
in a fresh QuickJS receiver using the production initialization path with
AVC and AAC capabilities. Upstream testharness.js runs in JS shell mode,
with a JSON reporter in place of its browser UI. The test scripts and
assertions are unchanged. Each WPT line includes the page name, passing
subtest count and individual failures or a startup error. The command exits
nonzero if any page fails, cannot start or has incomplete results. The
Rust test stays ignored in ordinary offline Cargo runs.

The default run discovers HTML testharness pages recursively and generates
window wrappers for .window.js and .any.js. This is a compatibility probe.
It has no rendering surface, real decoder, worker variants, HTTPS WPT server
or browser automation. Visual reftests are excluded. Pages awaiting playback
or browser events may remain incomplete when the receiver finishes startup.
Use the [sender harness](../sender/README.md) for real decoder checks.
