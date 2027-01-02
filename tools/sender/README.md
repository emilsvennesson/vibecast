# Cast sender and playback checks

This standalone [PyChromecast](https://github.com/home-assistant-libs/pychromecast)
client uses the real CastV2 connection. Python and uv are development dependencies
only. Start at the repository root with Rust, uv and Python 3.12 or 3.13.

```sh
cargo build --locked -p vibecast-platform --example sender_fixture
cd tools/sender
uv run --locked sender.py test --all
uv run --locked sender.py test --all --dynamic
uv run --locked python -m unittest
```

Each scenario starts an isolated loopback receiver with temporary TLS material,
a synthetic service and an ephemeral player. No mDNS advertisement, installed
certificates, accounts or service credentials are used. The simulated WebSocket
player reads the audio and reports state. Selected MSE scenarios also
decode generated DASH with FFprobe. The fixture
exits on stdin close. Rebuild the example after changing Rust or embedded assets.

| Scenario | What it exercises |
| --- | --- |
| `test default` | Built-in Default Media Receiver (`CC1AD845`) loading a WAV from `contentId` |
| `test default --dynamic` | Local JavaScript receiver loading a WAV from `contentUrl` alone and reporting an opaque content ID |
| `test load` | Dynamic receiver requiring binary range reads via fetch and XHR, sender fields, credentials, queue context and omitted versus explicit zero time. Two senders check dynamic break insertion, clip timing, event order, removal, command changes, targeted and broadcast status, structured errors and modified, suppressed and rejected seeks. The simulated player checks playback time, state history and automatic and manual track choices across a paused seek and item change. It reports a terminal failure and checks that a typed receiver error event updates the sender display. |
| `test vast` | Two senders verify a VMAP percentage break and repeat after the player supplies duration, separate watched flags and clip IDs, a VAST wrapper, pause, resume, skip and local tracking requests. Checks a mixed pod in sequence order, substitution for an empty wrapper, wrapper and inline error beacons and programme resumption. The simulated HD player registers level 4.1 for AVC, VP9 and AV1 and level 4 for HEVC. It must skip higher-bitrate AVC 4.2, AVC 5.1, HEVC 4.1, VP9 5 and AV1 5 candidates with no dimensions. It fails both remaining renditions of a pod entry and repeats terminal errors. The test checks that one reserve wrapper is fetched on demand, the new clip plays before the next entry and the session stays unchanged. Two creatives in reverse document order must play in sequence with separate start events and one ad impression. Real players also exercise a 404 on the first rendition and recovery with the alternate mid-roll. Add `--dynamic` to check creative IDs, tracking interception and recoverable error events, including a failed request without tracking URLs. |
| `test stitched` | Two senders share a programme with separate pre-, mid- and post-roll media. The simulated player crosses two mid-rolls in a single update and checks ordering, seek selection, watched flags and final playback. Chrome and Kodi also check HTTP failure recovery, natural clip completion and skip timing. Add `--dynamic` to test opaque clip resolution, omission, rejected clip recovery, event order, URL privacy and watched-break replay. |
| `test ads` | Downloaded receiver selects multiple embedded breaks, replays a watched break, bypasses breaks on a backward seek and changes the destination. Two senders share the playback session. The fixture checks rejection recovery and an asynchronous receiver-initiated seek. |
| `test transfer` | Two headless receivers transfer a paused playlist and a live stream across simulated DVR windows. Verify request events, private snapshot delivery, rate, queue position, oversized response rejection and ownership on reconnect. Run with `--live-receiver` for Google's page and FFmpeg decoding. |
| `test cloud` | Receiver starts from a collection ID. Two senders exercise async paging, duplicate request rejection during a blocked fetch, same-ID replacement by another sender, continued playback after stale and malformed STOP requests during paging, ID reuse after cancellation, queue manager edits, range queries, custom shuffle order, automatic continuation, preload activation and failure recovery. They also send SET_CREDENTIALS and LOAD_BY_ENTITY, checking single items, playlists, invalid replacements, sender isolation, credential clearing and public status. USER_ACTION, DISPLAY_STATUS and CUSTOM_COMMAND cover app-managed likes, stale sessions and errors. The simulated player also checks that replay resolves the last item again. |
| `test queue` | Two senders editing a playlist, filtering status, paging items, repeat, invalid requests, clipped playback, auto-advance and stop. The simulated player checks PLAY_AGAIN during playback, after completion and after stop. |
| `test live` | Check video dimensions and SDR, HDR and Dolby Vision reports across two senders. Simulate a live edge, explicit zero start, expired pause, DVR bounds, live completion, a non-seekable window and preloaded queue jumps. Add `--dynamic` for receiver clock conversions and live events. The simulated player advertises HDR10 for HEVC Main 10 and HLG for ten-bit VP9. The receiver queries six combinations and returns the supported pairs to the sender. It also checks smooth 1080p59.94, supported but non-smooth 2160p30, unsupported 2160p60 and isolation of bitrate-specific efficiency predictions. With `--chrome "$chrome"` or `--kodi /Applications/Kodi.app`, ffmpeg generates local HLS streams. The sender pauses until its current segment expires and checks that playback resumes in the new window. It also exercises an EVENT playlist directly and through a two-resolution master. The sender pauses through ENDLIST, replays the tail and waits for FINISHED. |
| `test eme` | Verify that a restricted receiver gets `SecurityError`, navigate to an allowed document, check iframe permissions, independent sessions and teardown across same-origin and cross-origin navigations, then verify joint audio and video robustness selection, ten-bit VP9 and AV1 with different clear and encrypted support, concurrent sessions, a loopback license exchange, rejected updates, renewal, key rotation, cancellation, persistent load, reset isolation, stale replies, recovery, failed attachment and teardown with a simulated player. No browser or CDM required. |
| `test mse-cenc-chunks` | Package encrypted VP9 and Opus chunks into DASH. Verify packet hashes, decoded frame times, seek and session closure. Requires `WPT_ROOT`, FFmpeg with libvpx-vp9 and libopus, and FFprobe. |
| `test mse-cenc-rotation` | Rotate video keys across three DASH periods with two concurrent Clear Key sessions. Uses the same tools as `mse-cenc-chunks`. |
| `test mse-clearkey` | Acquire two public WPT test keys before loading media. FFprobe decodes both DASH tracks and the Cast sender seeks backward before session closure. Requires `WPT_ROOT` and the headless fixture. |
| `test mse-eme-late` | Start encrypted playback without keys, attach on `waitingforkey` and verify the first DASH load waits for acknowledgment. Requires `WPT_ROOT` and the headless fixture. |
| `test mse-eme` | Verify generated encrypted DASH binds to the acknowledged document, element and MediaKeys. Requires `WPT_ROOT` and the headless fixture. |
| `test mse-cenc` | Read protected AAC and AVC through the local DASH bridge, compare all delivered bytes and verify a synthetic challenge reaches the receiver license hook. Requires `WPT_ROOT` and the headless fixture. See [encrypted delivery](#encrypted-delivery). |
| `test mse-seek` | After three evictions, rewind to four seconds. The app responds to `seeking` by fetching the missing fragments. Verify the new decoder input, event order and stable Cast session on the simulated player, Shaka or desktop Kodi. |
| `test mse-window` | Generate 40 seconds at 24 Mb/s with FFmpeg to force three evictions. The simulated player checks managed streaming and eviction notifications, that the Cast duration remains 40 seconds without a live range, retired URLs return 404 and retained segments remain byte-identical. With `--chrome "$CHROME"` or `--kodi /Applications/Kodi.app`, check the player clock, a backward seek in the final window, elapsed time and natural completion. |
| `test mse-switch` | Switch from 320×180 at 24 fps to 640×360 at 30 fps with a new MP4 timescale at six seconds. Check both resolutions during playback on Chrome and Kodi. The simulated player checks Cast video dimensions against FFprobe after forward and backward seeks. It verifies both DASH periods, all decoded video timestamps and that every AAC packet occurs once across the boundary. It also plays the first video period by URL and verifies resize, metadata, playback and source removal in the receiver script. The receiver checks the video element frame count against FFprobe at EOF, preserves the paused snapshot and verifies that CAF counts both loads exactly once. |
| `test mse-av1` | Switch from AVC to 10-bit AV1 in fragmented MP4 at six seconds. The headless player checks the DASH codec strings, decoded pixel formats, dimensions and timestamps, and seeks across both periods. Requires FFmpeg with libsvtav1. |
| `test mse-hevc` | Switch from AVC to 10-bit HEVC in fragmented MP4 at six seconds. The headless player advertises HEVC and checks decoded codecs, pixel format, dimensions, timestamps and seeking across periods. Requires FFmpeg with 10-bit libx265. |
| `test mse-vp9` | Switch from AVC to VP9 in fragmented MP4 at six seconds. The headless player advertises VP9 and checks both decoded codecs, dimensions and timestamps. Requires an FFmpeg build with libvpx-vp9. |
| `test mse-webm` | Switch from AVC in MP4 to VP9 in WebM with continuous AAC. Check decoded frames and packet timing across the two DASH periods with FFprobe. A second element switches from multiplexed VP9/Opus to VP9/Vorbis and checks both tracks and their shared range. Requires FFmpeg with libvpx-vp9, libopus and the native Vorbis encoder. |
| `test mse-surround` | Switch from 48 kHz 5.1 to 32 kHz 7.1 AAC at 6.016 seconds with continuous video. Verify the DASH channel indices, FFprobe channel counts and timestamps across both periods. Append split 5.1 ADTS and 7.1 WebM Opus through the receiver script. Supply the Opus header separately to WebCodecs and verify the first packet’s pre-skip. Reinitialize 5.1, splice inside a frame, and check the new period starts where the six-channel silent frame ends. Switch to 5.1 AC-3 and E-AC-3, verify DASH channel signaling and compare decoded PCM with the original six distinct tones. |
| `test mse-rate` | Switch from 48 kHz mono AAC to 32 kHz stereo at 6.016 seconds while video continues. FFprobe verifies decoded audio timestamps and channels, plus all 288 presented video frames. The simulated player also checks a transition from ADTS to variable-bitrate MP3 using FFmpeg with libmp3lame, plus the track and buffered duration of FLAC in MP4. A two-track AAC file checks language, selection across reappend and track removal. |
| `test mse-audio` | Measure sample alignment and silence across the same switch with FFmpeg and seeded noise. Requires `--extra meter`. Optional `--kodi-gap` measures rendered output in isolated Kodi 22. |
| `test mse-worker` | Run the multiplexed append, selection, clipping and seek checks through a dedicated worker. It transfers a MediaSourceHandle to the window and follows a relative HTTP 307 for each fragment. The worker checks the final URL and appends each incoming response chunk. FFprobe verifies both tracks through the player bridge. |
| `test mse-mux` | Append AVC and three AAC languages in one fragmented MP4 SourceBuffer and retry the second fragment, then refresh all tracks with `changeType()` at six seconds. Verify DASH tracks, packet timestamps after a negative offset, decoded frames, append windows, removal and seeking with the simulated player. Shaka and Kodi play the 12-second input through a window ending at 11.5 seconds. |
| `test mse` | Replace buffered video, verify packet hashes and timestamps with the simulated player, then replay video in sequence mode at six seconds while switching to 160 kbps AAC via `changeType()`. Generate separate H.264 and AAC fragments with FFmpeg. A downloaded receiver appends six seconds per track, starts playback, then appends six more seconds and ends the stream. The app removes and restores a middle video fragment before playback on real players. The simulated player checks the gap during playback, stable fragment URLs, decoded frame counts with ffprobe, reopening after end of stream and a Cast seek into the gap. Use `--chrome "$CHROME"` or `--kodi /Applications/Kodi.app` to verify playback past the append boundary and natural completion. Run separately from `--all` because it requires FFmpeg. |
| `test blob` | A downloaded receiver fetches a WAV, reads a range from its Blob URL and revokes it on load. The sender seeks and checks that a second load fails. The simulated player checks HEAD, ranges and cleanup after STOP. Use `--chrome "$chrome"` or `--kodi /Applications/Kodi.app` for real playback. |
| `test tracks` | A downloaded receiver selects audio and adds WebVTT at playback time. A second sender hides it. The simulated player checks restoration of the previous caption and precedence of language, IDs and the captions toggle. Use `--cors --chrome "$chrome"` or `--kodi /Applications/Kodi.app` for dual-audio DASH. |
| `test controls` | External WebVTT subtitles, forced subtitle selection with two senders (simulated), track edits, playback rate, absolute and relative seeks, expanded and unexpanded embedded ad clocks, skip thresholds and error replies |
| `test viaplay` | Bundled Viaplay (`6313CF39`), setup, session reply, service lookup and position messages |
| `test viaplay --dynamic` | Same traffic against a synthetic module with an asynchronous catalog lookup |
| `test custom` | Unregistered ID (`FACECAFE`) starting playback via a custom message. Headless `--dynamic` also verifies CAF and legacy receiver exit, a delayed shutdown handler, replacement and sender stop. |
| `test reference --reference DIR` | Unmodified Google sample served by the local fixture |

The MSE scenarios generate DASH. The simulated client checks the MIME
type, fragment numbering, timescales, presentation origin, final duration
and the transition from dynamic to static. It feeds the MPD's URLs to
ffprobe one track at a time, so ffprobe can run without its optional DASH
demuxer.

For a headless audio continuity check, run from `tools/sender`:

```sh
cargo build --locked -p vibecast-platform --example sender_fixture
uv run --locked --extra meter sender.py test mse-audio
```

This fetches the AAC fragments in MPD order and decodes them with one
continuous FFmpeg decoder using the first initialization segment. The two
periods have compatible AAC configurations. The meter compares decoded
samples against the original signal across the six-second boundary.
A nonzero net sample shift or a quiet run of at least 48 samples at 48 kHz
fails the check. This exercises the media bytes without a sound device.
It cannot detect stalls caused by player scheduling or decoder restarts.

After decoding and seeking, the headless switch scenarios inject a terminal
player error over the bridge. `mse-switch` and `mse-audio` leave the source
ended. `mse-vp9` and `mse-webm` reopen it by removing the tail. The receiver
checks event order, the media error code and rejection of further appends.
The sender checks the Cast idle reason and expiry of the DASH URL.

To test real players, build the fixture first and run each scenario separately.

```sh
cargo build --locked -p vibecast-platform --example sender_fixture
for scenario in mse mse-switch mse-mux mse-window mse-seek; do
  uv run --locked sender.py test "$scenario" --chrome "$CHROME"
  uv run --locked sender.py test "$scenario" --kodi /Applications/Kodi.app
done
```

The separate-track MSE fixtures also append 48 ADTS audio frames across
arbitrary byte boundaries on a second media element. They check the
generated clock, sequence mode and switching back to MP4. They also check
Opus playback ranges across multiple WebM clusters on the second element.
These tests require FFmpeg with libopus. To compare the
decoded samples of mono and stereo AAC before and after remuxing, run
`cargo test --locked -p vibecast-mse --test adts -- --include-ignored`
from the repository root with FFmpeg on PATH.

The simulated `mse`, `mse-mux` and `mse-worker` scenarios also exercise track selection.
The receiver app disables audio, switches to audio only and restores both
tracks. The sender checks the track lists, active buffers and the DASH
adaptation sets served over HTTP after each change. After `changeType()`,
both multiplexed tests switch among Swedish, French and English. Each checks the language
on the selected DASH adaptation set and decodes a second of audio from
the refreshed segments with FFmpeg. Each language has a distinct generated
tone, so the test detects a correct label paired with the wrong audio.
The separate-buffer
test also shifts an AAC fragment back by 1.5 seconds and checks the MPD
timestamps and decoded silence at the resulting splice.

With `test queue --chrome "$CHROME" --cors`, the origin serves separate
manifest and segment paths for a DASH to DASH to HLS queue. For each
transition, the test requires a segment request during playback of the prior
item, advancing playback after handoff, and exactly one fetch of the next
top-level manifest. Requires ffmpeg.

Local `--dynamic` runs omit every bundled provider. The single-item cases attempt to replace the
playing app with a broken script, then verify the original transport survives.
A second sender joins, reads status and leaves. The first pauses, seeks, resumes
and stops. A timeout or failed check gives a nonzero exit status.

### Google's Default Media Receiver

Use `--live-receiver` to download Google's Default Media Receiver page into
vibecast's JavaScript runtime. These tests use local media and an empty
provider registry. They require internet access and allow the remote receiver
script to reach the LAN. Regular `--all` runs skip this download.

From `tools/sender`, after building the fixture, run the headless checks with
FFmpeg on PATH.

```sh
uv run --locked sender.py test default --live-receiver
uv run --locked sender.py test queue --live-receiver
uv run --locked sender.py test controls --live-receiver
uv run --locked sender.py test transfer --live-receiver
```

The simulated player passes the received WAV bytes to FFmpeg and checks the
entire decoded PCM against the 60-second silent fixture before reporting a
load. No output device or microphone is used. The playback clock and seeks
are simulated. The default scenario also asks the downloaded receiver to
resolve a second item by entity and checks that status hides the stream URL.
The queue scenario exercises replay and the controls scenario checks captions,
rate changes and ad skip eligibility. The transfer scenario starts a second
loopback receiver and forwards the source snapshot using PyChromecast. Both
receivers execute the downloaded page. The live cases use absolute and
window-relative clocks, a shorter window, a nonseekable stream and an
explicit return to the edge. This tests Cast messages without
using Google Home or an Assistant account. Desktop player options for the
single-receiver scenarios are shown below.

### Real browser player

Specify a Chrome executable. Chrome runs headless with a fresh profile and
muted audio. The tests require media reads and an advancing clock both before
and after seeking. The player page needs access to its Shaka dependency.

```sh
chrome='/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'
uv run --locked sender.py test --all --chrome "$chrome"
uv run --locked sender.py test custom --chrome "$chrome"
uv run --locked sender.py test default --live-receiver --chrome "$chrome"
uv run --locked sender.py test queue --live-receiver --chrome "$chrome"
uv run --locked sender.py test controls --live-receiver --cors --chrome "$chrome"
# Requires manifest and subtitle rewrites and binary segment repair on the first load.
uv run --locked sender.py test load --cors --chrome "$chrome"
uv run --locked sender.py test viaplay --dynamic --cors --chrome "$chrome"
uv run --locked sender.py test reference --reference /path/to/CastReceiver --chrome "$chrome"
```

The reference input is a local checkout of
[googlecast/CastReceiver](https://github.com/googlecast/CastReceiver/tree/ddfb06c7fb94db902d7706f610553d8dd4ba85e7)
containing `receiver.html` and `js/`. Use trusted source only. The CORS case
needs ffmpeg with libx264. It packages a test pattern and silent audio as DASH
and serves them without CORS headers. Both tracks must be requested.
The origin must observe both a direct browser segment request and a relayed one.

### Kodi on macOS

Use a trusted local Kodi installation with InputStream Adaptive, InputStream
Helper and the WebSocket module installed. Close Kodi first. This opens a
window using temporary copies of Kodi resources, those add-ons and this repo's
service. The harness sets a temporary home and [portable profile](https://kodi.wiki/view/Portable_mode).
It does not load your existing Kodi settings, databases or accounts.

```sh
uv run --locked sender.py test queue --live-receiver --kodi /Applications/Kodi.app
uv run --locked sender.py test controls --live-receiver --kodi /Applications/Kodi.app
uv run --locked sender.py test viaplay --dynamic --kodi /Applications/Kodi.app
uv run --locked sender.py test viaplay --dynamic --cors --kodi /Applications/Kodi.app
uv run --locked sender.py test viaplay --dynamic --cors --kodi /Applications/Kodi.app --force-relay
```

The Kodi controls test always uses the ffmpeg DASH fixture. Both the browser
and Kodi DASH controls tests switch between two silent audio tracks and check
that the origin served segments for both tracks. They check the playback clock
when speed changes are available and verify rejection otherwise.

The last command inserts a test-only WebSocket forwarder to select the
bridge-provided `relayUrl` on LOAD. The DASH origin checks which route carried
segment bytes. This isolates the relay from the player's error classification.
Both paths must survive the same pause, seek and immediate resume sequence.

### Live receivers without bundled providers

Build the example as above. The `live` command starts a loopback receiver with
an empty provider catalog, downloads the selected receiver from the Cast
registry and runs its JavaScript. No test origin, bundled app, or direct URL
fallback participates. The receiver can access the LAN. Use public inputs on a
trusted network. The browser or Kodi still owns playback.

With just an app ID the test checks launch. For seekable public media over
16 seconds long, add a content ID. The sender sends a standard autoplay LOAD
with that ID and a buffered stream type. It checks the ID in media status,
an advancing playback clock, a second sender joining the session, pause, seek
to 15 seconds, resume, another clock check and stop. An expired programme or a
geographic restriction can cause a previously successful test to fail.

```sh
chrome='/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'
uv run --locked sender.py live 95370A1C ep3Xn43 --chrome "$chrome"
uv run --locked sender.py live 95370A1C ep3Xn43 --kodi /Applications/Kodi.app
uv run --locked sender.py live E1DE188D --chrome "$chrome"
```

For services that send commands outside the standard media namespace, pass
a PyChromecast `quick_play` controller. These examples play the public YouTube
clip *Me at the zoo* without a signed-in account. The controller handles the
sender's pairing and selection messages. The downloaded TV app resolves the
video and calls `play()` on its own media element.

```sh
uv run --locked sender.py live 233637DE jNQXAC9IVRw --controller youtube --expect-duration 19 --expect-title "Me at the zoo" --chrome "$chrome"
uv run --locked sender.py live 233637DE jNQXAC9IVRw --controller youtube --expect-duration 19 --expect-title "Me at the zoo" --kodi /Applications/Kodi.app
```

In controller mode the harness verifies that the launched app and transport
stay active. The receiver can use a different content ID from the sender.
`--expect-duration` waits up to 60 seconds for playback within one second of
the specified duration before testing controls. This also lets a shorter
initial item finish. Use `--expect-title` to check the exact title in Cast media status,
including metadata sent after playback starts.

### Decoded resolution and Widevine

Run these opt-in network checks from `tools/sender` after building the fixture.
Use installed Chrome with working Widevine or macOS Kodi with inputstream.adaptive
and a previously installed Widevine CDM. Chrome runs headless. Kodi opens a
window using a disposable portable profile. Both profiles start muted.
No sign-in or device certificate is required.

```sh
chrome='/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'
uv run --locked sender.py live 233637DE qkO2BJFYqvE --controller youtube \
  --chrome "$chrome" --screen 3840x2160 --min-video-size 3840x2160
uv run --locked widevine.py --chrome "$chrome"
uv run --locked widevine.py --kodi /Applications/Kodi.app
```

The [silent fireplace](https://www.youtube.com/watch?v=qkO2BJFYqvE) uses
the downloaded receiver. `--screen` verifies the virtual display size.
`--min-video-size` checks the video element's intrinsic dimensions and
requires five seconds of media progress and at least 24 new non-dropped
frames at a stable size before the control checks. Add `--sustain-seconds 60`
to exercise buffer eviction and then seek back to 15 seconds. The check
requires both wall time and media time to advance and fails on HTTP errors
for receiver-hosted MP4 and WebM segments through the post-seek check.
These options do not select a rendition. Ad insertion, bandwidth and codec support can change the outcome.
A recovered Shaka error is reported separately from the playback result.

`widevine.py` runs a loopback CAF receiver against Shaka's public Sintel
Widevine demo and [license test endpoints](https://github.com/shaka-project/shaka-player/blob/main/docs/tutorials/license-server-auth.md).
It keeps one AVC representation and omits audio. Direct DASH uses the
upstream media. Generated DASH takes six complete fragments through the
receiver's SourceBuffer. Each scenario requires both license callbacks,
a Cast seek beyond the 12-second clear lead and at least two seconds of
player progress past 16 seconds. Chrome checks MediaKeys and at least 24
new non-dropped frames. Kodi checks active 1024×436 video and reads time
directly from Kodi's player, independently of Cast reports. This does not
count individual frames. The disposable profile uses a temporary copy of
the CDM library, license notice and manifest from Kodi's local `cdm` directory.
CDM update prompts are suppressed only in that profile.

A third run uses the header-protected endpoint without a header and expects
a Cast error and no successful license callback. Chrome also requires Shaka
6007. The test records callback occurrence without logging license data.

Chrome also runs an application-managed EME case. The receiver listens
for `encrypted`, generates a temporary session request and forwards each
CDM message to the public endpoint. Playback starts only after the CDM
reports a usable key. A successful CAF license callback fails this case.
Kodi uses player-managed licensing and skips the direct session test.

To repeat the packaging test offline, add `--save-video /tmp/sintel-test.mp4`
to the Widevine command with an unused path. Then run from the repository root

```sh
SINTEL_VIDEO=/tmp/sintel-test.mp4 cargo test --locked -p vibecast-mse --test widevine -- --ignored
```

### Custom setup messages

To test an app's custom setup sequence, supply one JSON message on stdin and
name the expected reply type. The harness keeps the sender connected for any
subsequent LOAD. It prints no response bodies or activation URLs.

```sh
echo '{"type":"SETUP_INFO","contentRoot":"https://content.viaplay.se","countryCode":"se","receiverLanguageCode":"sv","platform":"web","userId":"fixture"}' |
  uv run --locked sender.py live 6313CF39 --setup urn:x-cast:tv.viaplay.chromecast \
    --expect AUTHORIZATION_REQUIRED --chrome "$chrome"
```

To verify the reported desktop profile locally, run the load scenario with
a directory containing a `config.toml`. The two senders check the local
receiver's model, manufacturer, resolution and device capabilities against
the fields configured in the file. Omitted fields use platform defaults.
The test uses the loopback registry and does not request a stream from a
service.

```sh
VIBECAST_FIXTURE_CONFIG_DIR="$HOME/.vibecast" uv run --locked sender.py test load
```

For a desktop profile comparison, set `VIBECAST_FIXTURE_CONFIG_DIR` to a
directory containing a [config.toml](../../README.md#experimental-web-receivers)
before running `live`. Change only `cast.receiver_resolution` between runs and
keep the player, content and codecs fixed. The fixture always uses an empty
provider catalog for these runs. The command above checks the sign-in prompt.
For account playback use a signed-in Cast sender. The harness has no embedded
service login or saved account.

### Compatibility observed during development

| Receiver input | Host and player | Result |
| --- | --- | --- |
| Viaplay-shaped fixture, bundled provider | macOS and ARM64 Android TV with desktop Chrome | Setup, audio and controls passed |
| Viaplay-shaped fixture, JavaScript only | macOS and ARM64 Android TV with desktop Chrome | DASH recovered automatically from missing CORS permission |
| Same synthetic receiver | macOS with desktop Kodi | Direct WAV, direct DASH and forced relay DASH passed |
| Same synthetic receiver | ARM64 Android TV with desktop Kodi | Forced relay DASH and controls passed |
| Google CastReceiver sample, unchanged | macOS and ARM64 Android TV with desktop Chrome, macOS with Kodi | Local clear audio and controls passed |
| Custom-message fixture | macOS with Chrome | Timer-triggered playback without a media LOAD passed |
| Live SVT Play, public programme ID only | macOS with Chrome and Kodi, ARM64 Android TV with desktop Chrome | Receiver resolved media and both playback clock checks and controls passed |
| Live YouTube, signed out, PyChromecast controller | macOS with Chrome and Kodi, ARM64 Android TV with desktop Chrome | Paired, played a 19-second public clip, joined from another sender, paused, sought, resumed and stopped |
| Signed-out YouTube fireplace | macOS Chrome on a virtual UHD display | Decoded 3840×2160 for five seconds and passed join, pause, seek, resume and stop |
| Sintel Widevine, player-managed | macOS Chrome and Kodi | Direct and generated DASH passed the protected seek and license rejection checks |
| Sintel Widevine, application-managed | macOS Chrome | Generated DASH reached a usable key and decoded protected video after seeking |
| Live Viaplay | macOS and ARM64 Android TV with desktop Chrome | Launched and replied `AUTHORIZATION_REQUIRED` to an unauthenticated setup |
| Viaplay trailer, authenticated test sender | macOS with Chrome | HD and UHD profiles both played clear DASH and passed join, pause, seek, resume and stop |
| Viaplay live World Darts Championship, authenticated test sender | macOS with Chrome Widevine | UHD profile played protected DASH, second sender joined, clock advanced before and after pause/resume, stop passed |
| Live DAZN | macOS with Chrome | Launched and advertised its legacy message bus. No `SessionInitialized` within 25 seconds of a tokenless `InitSession` |

The fixture uses the Viaplay app ID `6313CF39`. The catalog identifies
`2DB7CC49` as YouTube Music. For the authenticated checks a temporary sender
provided account setup and catalogue metadata. The downloaded receiver
resolved the streams and license URL. It selected different HD and 4K device
profiles with HEVC advertised at 1920×1080 and 3840×2160. The live event's
highest advertised track was 720p at 5 Mbps on both profiles. This measures
the manifest ceiling only.

The original service-specific Kodi failure remains unverified. Missing
CORS permission alone did not reproduce it in Kodi.

### Android receiver

Use a single ADB device or select one with `ANDROID_SERIAL`. From the repository
root with the [Android build environment](../../docs/android.md) configured, run

```sh
cargo ndk -t arm64-v8a -P 24 build --release -p vibecast-platform --example sender_fixture
cd tools/sender
chrome='/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'
tv=../../target/aarch64-linux-android/release/examples/sender_fixture
uv run --locked sender.py live 95370A1C ep3Xn43 --android "$tv" --chrome "$chrome"
uv run --locked sender.py test --all --dynamic --android "$tv"
uv run --locked sender.py test mse-window --android "$tv"
uv run --locked sender.py live 233637DE k2tt-oMTAJI --controller youtube \
  --android "$tv" --chrome "$chrome" --screen 3840x2160 \
  --expect-duration 36365 --min-video-size 3840x2026 --sustain-seconds 60
uv run --locked sender.py test viaplay --dynamic --android "$tv" --chrome "$chrome" --cors
uv run --locked sender.py test viaplay --dynamic --android "$tv" --kodi /Applications/Kodi.app --cors --force-relay
```

This pushes the test executable to a temporary directory, forwards local ports
and removes those resources on exit. It leaves installed apps alone. Chrome
or Kodi runs on the development machine. The TV hosts the Rust receiver and proxy.
The bridge uses the same port on both devices because generated media URLs
include the port. The sender uses a separate ephemeral port for Cast.

The harness reports resident memory (VmRSS) and its high-water mark (VmHWM)
in KiB from the temporary receiver process at startup and before shutdown.
Live Chrome runs with a size check also report memory after sustained playback.
The peak includes allocations between samples. These counters cover the whole
native receiver, including QuickJS, network buffers and media. They exclude
the desktop decoder and the Android app UI. A failed playback test can
still print a memory reading. Check for the final PASS line.

### An existing receiver

```sh
uv run --locked sender.py discover
uv run --locked sender.py --device "$UUID" launch default
uv run --locked sender.py --device "$UUID" send urn:x-cast:com.google.cast.media --expect MEDIA_STATUS < load.json
uv run --locked sender.py --host "$HOST" --port "$CAST_PORT" status
uv run --locked sender.py --device "$UUID" pause
uv run --locked sender.py --device "$UUID" seek 15
uv run --locked sender.py --device "$UUID" play
uv run --locked sender.py --device "$UUID" stop
```

Use the advertised Cast port, which differs from the player bridge port. Each
invocation opens its own sender connection. To exercise a stateful protocol,
keep a single connection as in `fixture.py`. Supply JSON through stdin, for
example `{"type":"LOAD","media":{"contentId":"https://example.org/audio.wav","contentType":"audio/wav"}}`
with a reachable URL. Keep private payloads outside the repo.

For an opt-in startup check against Google's catalog, run the following at the
repository root. This downloads and executes remote code under the same runtime
limits as a dynamic session, with no bundled provider, player or credentials.

```sh
VIBECAST_PROBE_APP=6313CF39 cargo test -p vibecast-runtime live_registry_launch -- --ignored --nocapture
```

### Scope and media routing

Keep app IDs, service URLs and custom setup payloads in the test inputs.
When a receiver fails, reproduce the missing browser or Cast behavior with
a small synthetic page and an unrelated ID. Keep service-specific overrides
in the explicit provider catalog. The live harness never consults that catalog.

Each web receiver runs in a separate QuickJS heap. The runtime exposes parts of
CAF and the legacy Cast message bus, including LOAD interception, custom
messages, sender events and player feedback. Codec and resolution queries use
the selected player's capabilities unless overridden. Level-only AVC and HEVC
queries approximate UHD decoder support using the reported dimensions.
The model is available through the registry query and the navigator model hint.
The configured device flags feed both the Cast API and the
`CAST-DEVICE-CAPABILITIES` HTTP header. The document model supports basic
element lookups, templates, session-local storage, URL handling, lifecycle events and
timers. The runtime supplies the Cast SDK surface itself. No page is rendered.

Receivers can play an HTTP(S) URL through an audio or video element. The
registered player provides the clock and playback state. Media element loads
get an opaque Cast ID to keep signed URLs out of that field. Codec probes use
`canPlayType` or the Cast API. The experimental MediaSource path accepts
separate clear H.264 and AAC-LC fragmented MP4 buffers and publishes a
growing DASH presentation. See [runtime limits](../../docs/cast-compatibility.md)
before using it with longer material.

Inline scripts, same-origin modules, dynamically appended same-origin scripts
and relative version landing pages are supported. A remote HTTPS page can also
declare HTTPS classic scripts from a CDN with a JavaScript MIME type. Script
fetches do not follow redirects. Fetch and asynchronous XHR support binary,
text and JSON over GET and POST. Fetch exposes a readable byte stream
once the response headers arrive. Both follow up to 20 redirects with
per-hop CORS checks. XHR delivers incremental text while a long poll stays
open. Cross-origin requests require CORS, including preflight for POST and
explicit `Content-Type` or `X-*` headers. Each receiver has an in-memory cookie jar for
fetch and XHR. Cross-origin credentialed reads require an exact allowed origin
and explicit credential permission. Cookies are discarded on teardown. LAN
access is allowed. Each realm has a 64 MiB heap limit, a 2 MiB JS stack,
up to 192 timers and eight simultaneous HTTP requests from scripts. A launch
or event has eight seconds and 32 requests. Background HTTP requests can
remain open for 65 seconds. Scripts are limited to 4 MiB each, fetch and binary
XHR responses to 16 MiB, text XHR to 2 MiB and POST bodies to 256 KiB.

CAF playback configuration can supply an HTTPS license URL and protection
system to the normal player license route. The proxy runs per-load request
hooks for manifests, segments, sidecar captions and licenses. Response hooks
can edit manifest text or transform segment and license bytes. Binary callbacks
use Uint8Array views with a 16 MiB limit per input and output, subject to the
realm's heap limit. License callbacks require HTTPS and do not follow redirects.
The license tests use synthetic bytes and do not verify protected playback.

The runtime does not supply Shaka-specific request objects. Browser rendering,
persistent account storage and native receiver apps
remain outside the supported subset.

Core routing normalizes recognized DASH and HLS across providers, including
HLS child playlists. Segment hooks and required stream headers select the
relay immediately. Otherwise media stays direct until the browser encounters
a segment network error. The browser tries
the supplied `relayUrl` once for that candidate. Kodi and older players use the
initial route. A generic player error cannot identify a CORS failure. Proxy
targets are registered per load, support byte ranges, and discard sensitive
headers on cross-origin redirects. License handling stays separate.

### Encrypted delivery

Run from the repository root. The first command prepares the [pinned WPT
fixtures](../wpt/README.md) and runs one EME test.

```sh
python3 tools/wpt/mse.py --suite encrypted-media --no-decode media-element-event-handler-attributes.html
cargo build --locked -p vibecast-platform --example sender_fixture
export WPT_ROOT="$PWD/target/wpt/2aa891eb3024f058cba64dd21b947b49320ecafd"
cd tools/sender
uv run --locked sender.py test mse-cenc
uv run --locked sender.py test mse-clearkey
uv run --locked sender.py test mse-cenc-chunks
uv run --locked sender.py test mse-cenc-rotation
```

In `mse-cenc` the simulated player checks both encrypted tracks and posts a synthetic
challenge to the bridge. The receiver hook changes the destination to HTTP.
The proxy must reject the downgrade. After STOP, both the manifest and
license URLs must return HTTP 404. The fixture never reports playback or
supplies a key.

In `mse-clearkey` the downloaded receiver uses the upstream WPT message
handler to answer a temporary Clear Key request. The simulated player
checks the attachment and compares each track with the original fixture
before passing it to FFprobe. This requires the `fd:` protocol and the
`-/decryption_key` file option. The player validates decoded timestamps
and durations, then reports progress. The sender seeks back to two seconds.
The player repositions within decoded frames and the receiver checks
that both keys are still usable before closing the session. The sender
checks the same Cast media session survived and STOP revoked the manifest.
This test uses no external license service, hardware CDM or sound output.

For CBCS and encrypted surround tests, add [Shaka Packager](https://github.com/shaka-project/shaka-packager/releases)
to PATH as `packager` (tested with 3.9.3). Run these commands from the same
directory with `WPT_ROOT` set as above.

```sh
uv run --locked sender.py test mse-cbcs
uv run --locked sender.py test mse-clearkey-ac3
uv run --locked sender.py test mse-clearkey-eac3
```

In `mse-cbcs`, Packager encrypts five seconds of synthetic AVC and AAC
using two fresh keys. The video uses 1:9 pattern encryption. The audio
uses a constant IV, with the first count-only `senc` box replaced by
padding to test delivery without sample records. The simulated player
checks the DASH scheme, encrypted bytes, decrypted packet hashes and
frame timestamps before the seek. This uses a test Clear Key backend.
Real CDM support depends on the selected player's EME profiles.
The fixture compares the CBCS flag in the receiver page request with
`getDeviceCapabilities()`. To check an explicit override, point
`VIBECAST_FIXTURE_CONFIG_DIR` at a directory containing a `config.toml`
with `is_cbcs_supported = false` under `[cast.device_capabilities]` and
rerun `mse-cbcs`. Playback should still pass.

To exercise Chrome's native Clear Key sessions with these synthetic
tracks, set `chrome` to the installed executable and run

```sh
uv run --locked sender.py test mse-cbcs --chrome "$chrome"
uv run --locked sender.py test mse-cenc-chunks --chrome "$chrome"
uv run --locked sender.py test mse-cenc-rotation --chrome "$chrome"
```

The downloaded receiver sends one invalid license update and requires a
TypeError before applying the valid response to the same session. Each
session must deliver a usable key status event. Muted Chrome reports
`webkitAudioDecodedByteCount` and non-dropped video frames at 1.3, 3.3
and 4.4 seconds. Both counters must increase at every checkpoint, including
on the second pass after the sender seeks to 0.5 seconds. The sender checks
the Cast session ID and the receiver checks each session's keys and closure.
This covers real browser decoding. The simulated tests separately check
packet hashes and timestamps. No sound is recorded.

For the surround tests, FFmpeg generates a 48 kHz 5.1 tone.
Packager applies CENC using the public
audio test vector from WPT's `mp4-av-multikey`. The receiver verifies the
single Common PSSH event for audio and the two concatenated video PSSH
boxes. The simulated player checks the negotiated codec, DASH layout,
unchanged encrypted tracks and all 160 decoded audio timestamps before
the same seek and closure checks. Packager is only used by these tests.

In `mse-cenc-chunks` FFmpeg generates five seconds of VP9 and Opus.
The downloaded test receiver creates two fresh test keys, completes a
Clear Key exchange using the WPT handler, then encrypts the packets with
Web Crypto before appending them in batches. The video alternates whole
sample and subsample encryption. FFprobe verifies the decrypted packet
hashes and all 50 video and 250 audio frame timestamps before the seek.
Test keys stay out of command arguments and diagnostics.

In `mse-cenc-rotation` the first temporary session owns an audio and a
video key. The second session owns a different video key. The receiver
switches to the second video key at two seconds and returns to the first
at four seconds. The harness checks the three DASH periods, track offsets,
key IDs, every packet hash and all 300 frame timestamps. FFprobe opens
each period separately. The simulated player seeks back to the second
period within the decoded timeline. The receiver closes the first session,
checks the second session still reports its own usable key and closes it.
This covers rotation on keyframes.

To test key changes inside a fragment, add GPAC's `MP4Box` to PATH
(tested with GPAC 26.07). With the same `WPT_ROOT` as above, run

```sh
uv run --locked sender.py test mse-cenc-groups
```

The [fixture](sample_groups.py) generates five seconds of AVC with two
fresh test keys. [GPAC sample groups](https://wiki.gpac.io/xmlformats/Common-Encryption/)
alternate keys every ten frames. The first Clear Key session also owns
the WPT audio key. The simulated player checks that the encrypted bytes
survive DASH delivery unchanged and inspects all three fragment mappings.
It passes only the generated video and its two installed keys to MP4Box,
then compares FFmpeg frame hashes with the original 120 frames and checks
FFprobe timestamps. A backward seek and independent session closure follow.
MP4Box is only needed for this test. The separate [upstream WPT
fixture](../wpt/README.md) still has a decode discrepancy.

### Generate a reviewable exception

From this directory, choose a new output directory and pass local scripts.

```sh
uv run --locked generate.py FACECAFE /tmp/review-provider receiver.js --flag skip_intro
```

The tool scans literal namespaces, known callbacks and import counts without
executing the input. It writes an SDK module, a review checklist and synthetic
JSON message templates. Boolean flags are opt-in, per-player and default off.
Review inferred namespaces and supply real protocol behavior yourself. The
generated module deliberately rejects loads until implemented. It needs
`vibecast-sdk` and `async-trait`. Follow an existing app crate and register the
reviewed provider in `vibecast-platform` explicitly. Replay edited JSON through
`send` or add a multi-message scenario to `fixture.py`. Computed registrations,
authentication, settings semantics and stream selection need manual review.

### Check queue handoffs with FFmpeg

From `tools/sender`, run either test with FFmpeg on PATH. Add `--dynamic`
to exercise the downloaded receiver.

```sh
uv run --locked sender.py test gap
uv run --locked sender.py test gapless --dynamic
```

The headless player receives a three-item Cast queue over the player bridge.
It decodes the first WAV and both prepared successors (WAV, then FLAC) to
stereo PCM in memory. Every sample must match the generated reference.
Each successor must finish decoding before its scheduled start, and the
receiver must promote the same preload ID and streams after each finish
report. The player keeps one continuous clock across both transitions.

`gap` uses two-second items and `gapless` uses seven-second items. The
reported seconds are preparation margins. These tests never open an audio
device and cannot measure silence introduced by a renderer.

### Measure browser audio transitions

Run `uv run --locked sender.py test gap --chrome "$CHROME"` from this directory.
Add `--dynamic` to run a downloaded receiver. Requires ffmpeg. The test
generates three two-second 48 kHz stereo tones, alternating the active
channel so a Web Audio worklet can measure silence between tracks. The
first transition keeps PCM, the second switches to FLAC. The worklet
observes the scheduled stream feeding the media element or the element
itself for regular file playback. Chrome runs muted. No microphone or
system capture is used. The probe checks the frame count of all three
tracks and reports silence between them.

Use `uv run --locked sender.py test gapless --chrome "$CHROME"` for the
strict seven-second check. Each track must deliver all 336,000 frames
and both transitions must have zero silent frames. Run `test queue`
with `--chrome "$CHROME"` or `--kodi /Applications/Kodi.app` to check
pause, seek and replacement of a prepared song. The replacement has a
different duration so a stale track with updated metadata fails the test.

### Measure queue preloading on an idle device

Run from `tools/sender` with an explicit IPv4 address and Cast port, or use
`--device UUID` for a discovered receiver.

```sh
uv run --locked sender.py --host "$CAST_HOST" --port 8009 probe-preload
```

This opt-in check launches the Default Media Receiver and plays four 24-second
silent WAV files. Each is followed by a paused item with a different preload
hint. Allow inbound HTTP from the device to an ephemeral port. The server
accepts only the selected device and generated paths. The probe quits its
receiver session on exit if the transport still matches.

HTTP lines show seconds since QUEUE_LOAD. Status lines give elapsed seconds,
the player state, current and preloaded item IDs, then media position. Status
is sampled every half second. Compare the next item's GET time with the first
reported preload ID. Neither measures the gap at the audio output.

### Measure Kodi audio transitions

From `tools/sender`, build the test image once and pass the directory containing
the installed Kodi dependencies `script.module.websocket` and
`script.module.inputstreamhelper`. The harness copies those two modules and
the checkout's add-on to a temporary directory. Docker Desktop must be able
to access the fixture's loopback ports via `host.docker.internal`.

```sh
docker build -t vibecast-kodi22 -f Kodi.Dockerfile .
uv run --locked sender.py test gap --kodi-gap "$HOME/Library/Application Support/Kodi/addons"
uv run --locked --extra meter sender.py test mse-audio --kodi-gap "$HOME/Library/Application Support/Kodi/addons"
```

The image checks for Kodi 22 and installs InputStream Adaptive from Debian experimental.
Kodi runs in Xvfb with a private PulseAudio null sink. The meter reads only
that sink's 48 kHz stereo output and discards the recording on exit.
The temporary output lives in container memory. No host audio device is connected.
`mse-audio` correlates the output with seeded noise before and after the
six-second cut. It fails on any net sample shift or a millisecond of silence.
For queue tests, the same three clips and channel boundaries are used as in the Chrome probe.

Use `test gapless` in place of `test gap` for the strict check. It uses
seven-second tracks so Kodi's PAPlayer has time to prepare the next item.
Each transition must preserve the preceding 336,000 signal frames and
contain zero silent frames. The shorter `gap` probe checks for lost
samples and reports silence without imposing a zero-gap requirement.
