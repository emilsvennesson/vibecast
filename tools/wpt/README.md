# Media Source, Encrypted Media and Media Capabilities Web Platform Tests

Run from the repository root with Python 3.9+, FFprobe and the workspace Rust toolchain.

```sh
python3 tools/wpt/mse.py
python3 tools/wpt/mse.py mediasource-seek-during-pending-seek.html mediasource-seek-unbuffered-readystate.html
python3 tools/wpt/mse.py --no-decode URL-createObjectURL.html
python3 tools/wpt/mse.py --decode mediasource-play.html mediasource-config-change-mp4-av-framesize.html
python3 tools/wpt/mse.py mediasource-closed.html mediasource-remove.html
```

Run [Media Capabilities](https://www.w3.org/TR/media-capabilities/) decoding
queries without starting playback.

```sh
python3 tools/wpt/mse.py --suite media-capabilities --no-decode --workers decodingInfo.any.html decodingInfo.any.worker.html decodingInfoEncryptedMedia.http.html
python3 tools/wpt/mse.py --suite media-capabilities --no-decode
```

The first command covers 37 decoding checks in each of the window and
dedicated worker realms plus one insecure-context check. `--workers` adds
the dedicated worker variant for `.any.js` files without a global directive.
For `.http.html` pages the test client resolves `insecure.test` to the same
loopback server. This tests an actual untrusted HTTP origin without disabling
the browser's loopback exception. The second command includes the encrypted
page, where 17 of 21 checks pass. Four expect encrypted WebM with VP9 and
Opus. The WPT player advertises encrypted MP4. Encoding and WebRTC remain
outside the receiver playback implementation. Their pages and the full Web
IDL page do not pass.

The first invocation fetches a pinned sparse checkout of the upstream
[Web Platform Tests](https://github.com/web-platform-tests/wpt/tree/2aa891eb3024f058cba64dd21b947b49320ecafd/media-source)
into `target/wpt/`. The checkout includes upstream licenses and fixtures.
Use `--checkout PATH` for a dedicated sparse checkout at the same revision.
The runner adds missing fixture directories and checks out three shared
clips from `media/` and two protected MP4 fixtures from `encrypted-media/content/`
without downloading the full WPT media collection.

A loopback server supplies upstream scripts and media. Each document runs
in a fresh QuickJS receiver using the production document loader with
AVC, VP8, VP9, Opus and AAC capabilities. WPT pages do not start CAF.
The driver services player commands after document load and acknowledges
stopped loads before accepting replacements. Upstream testharness.js runs in JS shell mode,
with a JSON reporter in place of its browser UI. The test scripts and
assertions are unchanged. Each WPT line includes the page name, passing
subtest count and individual failures or a startup error. The command exits
nonzero if any page fails, cannot start or has incomplete results. The
Rust test stays ignored in ordinary offline Cargo runs.

The [shell memory binding](memory.js) exposes fixed shared linear memory
using QuickJS's native SharedArrayBuffer. The upstream shared-buffer page
passes that buffer and a typed view through the production Web IDL checks.
The binding runs only in the WPT shell. Growing memory, module compilation
and WebAssembly execution are outside this test.

When bootstrap returns with a timer pending and no player actions, the
runner waits for timers within the original startup deadline. This covers
the four-second check for unexpected `stalled` events in
`mediasource-append-buffer.html`. The page still fails the separate event
order assertion. Its first `updateend` listener registers a `test.step_func`
wrapper and attempts to remove the inner function, leaving the wrapper
registered for the second append.

Run the tentative clear WebCodecs tests with

```sh
python3 tools/wpt/mse.py --decode \
  mse-for-webcodecs/tentative/mediasource-webcodecs-addsourcebuffer.html \
  mse-for-webcodecs/tentative/mediasource-webcodecs-appendencodedchunks-play.html
cargo test --locked -p vibecast-mse --test mp4 encoded_opus -- --ignored
```

The configuration page expects `TypeError` for `addSourceBuffer(null)` in
three source states. The core `mediasource-addsourcebuffer.html` test requires
`NotSupportedError` for the same call on an open MediaSource. Vibecast preserves the
core behavior. The playback page decodes ten VP9 frames. The Rust test checks
fragment numbering across separate appends and uses FFmpeg to count decoded
Opus samples. The encrypted tentative page imports its own raw AES-CTR test key. It
negotiates Clear Key for VP9, then supplies an eight-byte key ID.
The DASH path requires a sixteen-byte CENC key ID and rejects that
chunk. The page also encrypts the complete key frame without providing
coded dimensions. The [sender harness](../sender/README.md) includes
`mse-cenc-chunks` for the supported MP4 case with explicit dimensions.
It compares the recovered packets against their original hashes.

The headless player advertises the Simple profile IAMF Opus codec. Run
`python3 tools/wpt/mse.py --decode mediasource-iamf-playback.html` with an
IAMF-capable FFprobe. The vendor script dispatches a synthetic click on
the connected element so WPT's `test_driver.bless` can start playback.
The player clock advances from decoded frame timestamps. This checks no
browser gesture policy or spatial rendering. The native MP4 test also
compares the configuration bytes and decoded PCM before and after DASH
packaging, and rejects damaged descriptors and mismatched capabilities.

The MP4 tests use FFmpeg to compare decoded samples before and after DASH
packaging for FLAC and MPEG-2 AAC-LC. They also switch between two AAC
tracks and decode the segments referenced by each DASH manifest. The test
splits the first fragment across two media-data boxes, checks that neither
track is published early and compares each generated segment byte for byte
with the single-box version. On macOS the tests also require the
AudioToolbox encoder for HE-AAC with explicit SBR signaling. A separate
test checks the short-frame WPT timeline, unchanged media payload, exact
clock reduction and stable addresses across manifest refreshes. The upstream
`SourceBuffer-short-frame-endOfStream.html` test also runs through FFprobe.
It decodes eight frames and verifies the final playback position.

The native MP4 suite also appends the WPT `test-boxes` tracks, reads both
DASH representations, reappends audio and checks the sealed presentation.
FFmpeg compares decoded frame checksums, timestamps and durations against
the source clips at both steps.

With FFmpeg and FFprobe on PATH, the two upstream frame checks also
run in the headless player. They count lit boxes and compare audio
frequencies at eight positions during playback, including after an
audio reappend.

```sh
python3 tools/wpt/mse.py --decode mediasource-correct-frames.html mediasource-correct-frames-after-reappend.html
```

The [test bindings](frames.js) support full-frame canvas reads and
a media element feeding a mono spectrum analyser. The [test player](../../crates/vibecast-runtime/src/worker/wpt/frames.rs)
selects the video frame by its presentation timestamp and uses FFmpeg
to read RGBA pixels and 48 kHz PCM from the generated DASH tracks.
RustFFT computes the spectrum of the preceding samples with a Blackman
window. This path supports clear, single-period MP4 at timeline origin
zero. It uses no microphone or audio output. These bindings exist only
in the test harness and do not provide general Canvas or Web Audio
support to receiver applications.

To run the native MP4 checks separately, use

```sh
WPT_ROOT="$PWD"/target/wpt/2aa891eb3024f058cba64dd21b947b49320ecafd cargo test --locked -p vibecast-mse --test mp4 -- --ignored
```

Run the complete encrypted-media directory with
`python3 tools/wpt/mse.py --suite encrypted-media --decode`. The WPT shell
uses the receiver's default user agent and a temporary Clear Key player.
The upstream DRM helper chooses a proprietary system based on browser
identity. It does not recognize the default Vibecast identity. A test can
pass by accepting an unsupported configuration or returning early.
Check decoded frame counts before drawing conclusions about playback.

At the pinned revision the headless run produced the following page counts.

| Group | Passed | Failed | Incomplete or unable to start |
| --- | ---: | ---: | ---: |
| Clear Key | 44 | 0 | 1 |
| DRM | 9 | 31 | 10 |
| Other EME pages | 5 | 0 | 0 |

Run the five upstream inheritance checks with
`python3 tools/wpt/mse.py --suite encrypted-media encrypted-media-default-permissions-policy.https.sub.html`.
The fixture substitutes the second WPT origin with `localhost` on the same
port as the top-level `127.0.0.1` document. Both are trustworthy loopback
hosts with distinct origins. The checks cover top-level and same-origin
access, default cross-origin denial, delegation and explicit denial. They
verify key system negotiation only. They exercise neither TLS nor CDM playback.

Run
`python3 tools/wpt/mse.py --suite encrypted-media idlharness.https.html`
to check the EME bindings against the pinned IDL, including the inherited
Navigator operation, promise getters, session handlers and status map iteration.
The seventeen pages below exercise
media element event handler attributes, rejection of a protected sample
entry missing its scheme information box, key system access syntax, configuration
selection, encryption scheme and output policy queries, session syntax,
calls before initialization, sandboxed origin isolation and repeated MediaKeys attachment.

```sh
python3 tools/wpt/mse.py --suite encrypted-media --no-decode \
  media-element-event-handler-attributes.html missing-sinf.html clearkey-mp4-unique-origin.https.html \
  clearkey-mp4-requestmediakeysystemaccess.https.html clearkey-check-encryption-scheme.https.html \
  clearkey-mp4-syntax-mediakeysystemaccess.https.html clearkey-mp4-syntax-mediakeys.https.html \
  clearkey-mp4-syntax-mediakeysession.https.html clearkey-not-callable-after-createsession.https.html \
  clearkey-check-initdata-type.https.html clearkey-check-status-for-hdcp.https.html \
  clearkey-mp4-setmediakeys.https.html clearkey-mp4-setmediakeys-at-same-time.https.html \
  clearkey-mp4-setmediakeys-multiple-times-with-different-mediakeys.https.html \
  clearkey-mp4-setmediakeys-multiple-times-with-the-same-mediakeys.https.html \
  clearkey-mp4-setmediakeys-to-multiple-video-elements.https.html \
  clearkey-mp4-reset-src-after-setmediakeys.https.html
```

Run the additional temporary session and playback cases with FFprobe
support for the MOV demuxer's `-/decryption_key` file option (tested
with 8.1.2).

```sh
python3 tools/wpt/mse.py --suite encrypted-media --decode \
  clearkey-mp4-setmediakeys-again-after-resetting-src.https.html \
  clearkey-mp4-playback-temporary.https.html \
  clearkey-mp4-playback-temporary-two-videos.https.html \
  clearkey-mp4-setmediakeys-again-after-playback.https.html \
  clearkey-events-session-closed-event.https.html \
  clearkey-keystatuses.https.html \
  clearkey-invalid-license.https.html \
  clearkey-keystatuses-multiple-sessions.https.html \
  clearkey-mp4-update-disallowed-input.https.html \
  clearkey-update-non-ascii-input.https.html \
  clearkey-mp4-playback-temporary-events.https.html \
  clearkey-mp4-playback-temporary-setMediaKeys-after-src.https.html \
  clearkey-mp4-playback-temporary-setMediaKeys-after-update.https.html \
  clearkey-mp4-playback-temporary-setMediaKeys-immediately.https.html \
  clearkey-mp4-playback-temporary-setMediaKeys-onencrypted.https.html \
  clearkey-events.https.html clearkey-generate-request-disallowed-input.https.html \
  clearkey-mp4-waiting-for-a-key.https.html \
  clearkey-mp4-playback-temporary-clear-encrypted-segmented.https.html \
  clearkey-mp4-playback-temporary-clear-encrypted.https.html \
  clearkey-mp4-playback-temporary-encrypted-clear-sources.https.html \
  clearkey-mp4-playback-temporary-encrypted-clear.https.html \
  clearkey-mp4-playback-temporary-multikey-missing-saio.https.html \
  clearkey-mp4-playback-temporary-multikey-missing-senc.https.html \
  clearkey-mp4-playback-temporary-multikey.https.html \
  clearkey-mp4-playback-temporary-multikey-sequential.https.html \
  clearkey-mp4-playback-temporary-multikey-sequential-readyState.https.html \
  clearkey-mp4-playback-temporary-waitingforkey.https.html
```

Both suites use the same test player. It models temporary Clear Key
sessions with CENC, AAC, AVC and VP9 profile 0 level 1, with no HDCP.
MediaKeys-bound loads advance one period at a time. Clear loads can
span multiple periods without waiting for license events. It limits license responses to 64 KiB.
The upstream scripts supply public test keys. FFprobe reads each matching
key from a temporary file outside the command arguments. It decodes the
generated DASH tracks, including the clear AAC track used by attachment
tests. FFprobe and license parsing are confined to tests.

For sequential keys the test player decodes one DASH period at a time.
When a new period needs a missing key the player holds the last decoded
position while the page acquires the key. Both sequential tests check
that playback resumes and the readyState case also checks the stall.

Protected tracks use FFprobe's seekable `fd:` input. The MOV demuxer can
then follow auxiliary offsets when a track has no inline `senc` box.

The two-video case starts both temporary sessions in the same document.
Each video reaches its timeupdate threshold using its own decoded frames
and key attachment. The runner services queued presentations one at a time.
This does not measure simultaneous hardware decoding or rendering.

The `unique-origin` page creates MediaKeys in the main document and then
runs a script in an isolated sandboxed frame. The child reports the rejected
request back to its parent via `postMessage`. The remaining incomplete
Clear Key page exercises key rotation within a fragment. To reproduce it, run

```sh
python3 tools/wpt/mse.py --suite encrypted-media --decode clearkey-mp4-playback-temporary-multisession.https.html
```

This clip switches keys within a fragment using `seig` sample groups.
The CENC integration test compares the reassembled video byte for byte
with the fixture. The test player supplies only the representation's
default key to FFprobe. FFprobe 8.1.2 reports video decoding errors even
with a successful exit code, so the runner withholds playback progress.
A separate FFprobe 8.1.2 run supplied both licensed fixture keys through
the [MOV demuxer's key dictionary](https://ffmpeg.org/ffmpeg-formats.html#mov_002fmp4_002f3gp).
The single-key control decoded 360 frames. The rotating video still
produced H.264 errors. The experiment used temporary files for the options
and left the runner unchanged.

In FFmpeg 8.1.2 the [MOV group readers](https://github.com/FFmpeg/FFmpeg/blob/n8.1.2/libavformat/mov.c#L3810-L3894)
skip `seig` descriptions and mappings. The [CENC decoder](https://github.com/FFmpeg/FFmpeg/blob/n8.1.2/libavformat/mov.c#L8182-L8208)
selects a key when initializing the stream's AES-CTR context. Supplying
multiple keys by ID cannot make that implementation follow sample group
changes. This limitation is distinct from changing the default ID across
DASH periods, where the runner opens a new decoder.

A separate GPAC 26.07 experiment used the two public fixture keys and
then ran FFprobe on the result. Of the 122 video packets overlapping
`video_512x288_h264-360k_clear_dashinit.mp4`, 121 matched by SHA-256.
Packet 28 (zero-based) differed and the decoder reported an H.264 error.
An independent FFprobe packet comparison also differed only at index 28.
That experiment used separate probes for the two public fixture keys and
selected each packet's SHA-256 digest by its `sbgp` run and `sgpd` key ID.
Each individual probe reported errors because it read samples belonging to
both keys. The matching discrepancy does not prove which fixture is correct.
The runner has no GPAC dependency. The [sender harness](../sender/README.md#encrypted-delivery)
separately verifies rotation across DASH periods with generated media.
Its `mse-cenc-groups` test also uses GPAC on an independently generated
AVC clip with changes inside every fragment. All 120 decoded frames match
the clear input. This result does not change the WPT page outcome.

The runner uses loopback HTTP. It has no hardware CDM, external license
service or full WPT HTTPS server. The permissions fixture substitutes a
second loopback hostname.
The encryption scheme page permits rejection of unsupported schemes, so a
pass does not imply support for CBCS.

The CENC integration tests use the pinned encrypted AAC and AVC clips.
They compare each emitted initialization and all media fragments byte for
byte with the input, verify DASH key IDs and PSSH boxes and reject invalid
sample metadata. For removal and shifted append windows they compare each
retained sample and encryption record to the original. Inline AAC and AVC
cuts are also reappended with each combination of optional offset and
size tables. Unsupported splices must leave the buffered fragment intact.
A combined fixture tests splitting two protected tracks with zero, one
or both tracks using auxiliary-only records, rejecting a corrupt second
track and reappending each output. These tests require no license or content keys and do not exercise
a CDM.

```sh
WPT_ROOT="$PWD"/target/wpt/2aa891eb3024f058cba64dd21b947b49320ecafd cargo test --locked -p vibecast-mse --test cenc -- --ignored
```

Run the elementary audio tests with FFmpeg and libmp3lame. They check
decoded samples across packet boundaries, variable bitrates, metadata
and overlapping appends.

```sh
WPT_ROOT="$PWD"/target/wpt/2aa891eb3024f058cba64dd21b947b49320ecafd cargo test --locked -p vibecast-mse --test adts --test mp3 -- --include-ignored
```

To compare the original WebM samples with the receiver's DASH segments,
run the following after fetching the checkout. FFprobe compares compressed
packet hashes, timestamps, frame dimensions and keyframe flags. FFmpeg with libopus
compares decoded floating-point audio over the published duration for
the WPT Opus clip and generated stereo WebM with several frame lengths.
The surround test uses a distinct signal per channel for all eight family 1
layouts. It compares WebM with both remuxed and reappended MP4, checks a
custom 5.1 channel order and rejects invalid stream counts and mappings.
The same 7.1 fixture also supplies individual encoded packets and a separate
OpusHead. FFmpeg verifies the samples and the single pre-skip across calls.
The adjacent-clip test decodes each period separately and checks both
sample counts and DASH timestamps at the join. The multiplexed test
requires libvpx and libopus. It checks VP8 and VP9 with Opus in opposite
track orders, rejects clusters missing a track and replays after a reset.
Vorbis tests compare compressed packets and decoded samples from WPT
clips and FFmpeg's native encoder. A resize test checks period boundaries
when audio leads video by three milliseconds.

The encrypted VP9 and Opus tests require Shaka Packager (`packager` on PATH).
They append synthetic clips in 37-byte pieces and check the WebM key IDs.
FFmpeg compares all 25 decoded VP9 frame hashes, timestamps and time bases
with the original. For Opus it compares every decoded PCM sample across
multiple DASH segments at six packet lengths from 2.5 to 60 ms.
Add `--skip encrypted_` after `--ignored` to run only the clear tests.

```sh
WPT_ROOT="$PWD"/target/wpt/2aa891eb3024f058cba64dd21b947b49320ecafd cargo test --locked -p vibecast-mse --test webm -- --ignored
```

The default run discovers HTML testharness pages recursively and generates
window wrappers for .window.js and .any.js. For .any.js files declaring
a dedicated worker variant, the runner also creates a worker script and
collects its results with WPT's `fetch_tests_from_worker`. The IDL harness
checks both realms. The HTML transfer test also starts classic shared
and service workers, checks that plain objects arrive and requires
`messageerror` for transferred MediaSourceHandles. Registrations last for
one test document. Visual reftests and the HTTPS WPT server are outside
this compatibility probe.

```sh
python3 tools/wpt/mse.py idlharness.any.worker.html dedicated-worker/mediasource-worker-play.html
python3 tools/wpt/mse.py dedicated-worker/mediasource-worker-detach-element.html
python3 tools/wpt/mse.py dedicated-worker/mediasource-worker-handle-transfer-to-shared-and-service-workers.https.html
python3 tools/wpt/mse.py dedicated-worker/mediasource-worker-play-terminate-worker.html
```

The default run allows overlapping tests in one document. The decoder
queues loads issued during callbacks, timer ticks and key acquisition.
Each state update and seek carries the original presentation ID so a later
load cannot take over an earlier element's timeline. Detached sources
release their queued work. The worker termination page exercises 30 cases,
including ten that wait for an independent playback end event.

Use `--serial` for a separate diagnostic run that queues callback-style
async tests until the preceding test finishes.
WPT still registers and scores each test. A stalled test holds up the queue.
Keep these results separate from the default concurrent run.

A page with many independent callback tests can exhaust a receiver's
32 startup requests or its 64 shared SourceBuffer slots. To isolate
resource pressure, start a fresh realm for each group on a single page.

```sh
python3 tools/wpt/mse.py --serial --batch-size 10 mediasource-changetype-play-negative.html
```

This mode requires uniquely named callback-style `async_test` cases.
It checks that each group sees the same list of tests and that WPT scored
exactly the expected names. The run stops at the first failing or incomplete
group. Batched results do not count as a full-page pass. The negative
codec-switch page passes all 49 cases in one realm in both concurrent
and serial runs.

The default mode uses FFprobe on PATH to drive pending playback tests.
Use `--no-decode` to stop after receiver startup. The runner follows up
to 32 consecutive loads, including replays. For each autoplay load with
a start in the last continuous buffered range, the test player reads the
generated initialization and media segments for each DASH representation.
FFprobe decodes each track from a temporary file. The runner checks frame
dimensions and timestamps, then feeds the sorted timestamps through the
receiver's player state interface. Buffered seeks reposition the clock.
An unbuffered seek sends a buffering report and requests a refill. The
replacement load must supply decodable media at the new position.
The driver refreshes the decoded snapshot up to four times as the buffered
end changes. A seek to the end also rechecks whether the app sealed the
presentation. Only a static MPD can signal playback completion.
`decodedFrames` counts decoded frames across snapshots, including repeated
decodes of retained media. Unsupported loads, timeline gaps and decoder failures
can leave pages incomplete.

This clock advances by decoded timestamps without rendering or recording
audio or video. It cannot measure output gaps, wall-clock timing or player
buffering. Use the [sender harness](../sender/README.md) to exercise a
connected player.
