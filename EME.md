# Encrypted Media Extensions in Vibecast

**Status** — The [CENC tests](crates/vibecast-mse/tests/cenc.rs) cover step 1
for separate and multiplexed AAC and AVC from WPT through generated DASH.
Step 3 includes initialization data events, configuration selection and
player-backed MediaKeys and MediaKeySession operations. Step 4 has
headless coverage using a simulated player and a loopback license service.
Step 2 passes on desktop Chrome with Shaka and macOS Kodi with inputstream.adaptive for Widevine AVC video.
The browser adapter implements temporary sessions for generated DASH.
The headless WPT player decodes public Clear Key fixtures with FFprobe.

The [Widevine sender check](tools/sender/README.md#decoded-resolution-and-widevine)
uses a fresh player profile per case. The public Sintel 1024×436 stream
uses two sample descriptions, one clear and one encrypted. Vibecast keeps
both in the initialization segment and validates the description selected by
each fragment against the track default. Direct and generated DASH reached
the license request and response hooks, attached MediaKeys, sought to 16s
and presented frames beyond 18s in Chrome. Clear samples end at 12s. A request to the
header-protected endpoint without its required header produced Shaka 6007
and Cast ERROR.

Kodi 22.0 beta 1 on macOS with inputstream.adaptive 22.3.25 and Widevine
4.10.3050.0 also passed both paths and reported Cast ERROR on rejection.
The disposable add-on observer sampled the active stream and Kodi's player
clock past 18s after the seek. Kodi does not provide Chrome's frame counters
in this test. Both paths exercise player-managed licensing.

A separate Chrome run checks application-managed Widevine with generated
DASH. The browser probes AVC Main Level 3.1 (`avc1.4d401f`) alongside its
other supported MP4 types. The receiver attaches MediaKeys, listens for the
encrypted event and obtains a license through its own temporary session.
The CDM required two message exchanges in testing. Resolving the first
`update()` did not imply a usable key. The test waits for a usable status
and checks decoded frames after seeking into protected video. Shield L1,
protected UHD, Widevine audio and renewal still need device checks.

Step 5 also passes with Chrome's native Clear Key implementation for
synthetic CBCS AVC/AAC and CENC VP9/Opus. The receiver checks that an
invalid update rejects with TypeError, recovers on the same session and
observes usable keys through `keystatuseschange`. The rotation fixture
opens two temporary sessions on the same MediaKeys and switches video keys
at 2 and 4 seconds. Chrome's decoded audio byte and video frame counters
increased across both changes and again after seeking back to 0.5 seconds.
The receiver closed each session and checked that closing the first left
the second usable. This verifies key changes across DASH periods, leaving
intra-fragment rotation and renewal open for browser testing.

## Current MP4 coverage

The [MSE engine](crates/vibecast-mse/src/cenc.rs) retains original `enca`
and `encv` initialization bytes and intact fragments for the
[`cenc` and `cbcs` schemes](https://www.w3.org/TR/eme-stream-mp4/#stream-format).
DASH identifies each track's default KID and includes the original movie
PSSH boxes under their system UUIDs. The parser accepts inline version 0
`senc` records or auxiliary records addressed by `saiz` and `saio` within
the same track fragment. It checks record boundaries, 8- or 16-byte IVs,
sample counts and subsample sizes. When both forms are present their
offsets and sizes must agree. Inline records can be edited with either, both or
neither auxiliary table present. Edits preserve the original choice of
tables. Auxiliary-only fragments pass through intact. When a cut or track
split requires new offsets, Vibecast copies the validated records into
a new `senc` box and updates `saio`. That box has one subsample flag for
the entire track fragment, so edits reject a mix of IV-only records and
records with subsample counts in the same track. The tests verify 8-byte
IVs, subsample mappings, distinct audio and video KIDs and rejection of
corrupt metadata. See the [test command](tools/wpt/README.md).

For CBCS, version 1 `tenc` carries a pattern and either a 16-byte IV
per sample or a 16-byte constant IV. The manifest signals `cbcs` while
the EME initialization data type remains `cenc`. Full-sample audio with
a constant IV may omit auxiliary records when there is no key override.
The sender harness verifies AVC with a 1:9 pattern and full-sample AAC
with and without a count-only `senc`. WebCodecs chunk input still uses
`cenc` only.

For supported single-track fragments, removal and append windows keep each
sample with its IV, subsample record and `seig` group mapping. Timestamp
offsets and cuts rebuild media and auxiliary offsets. A cut that would lose
fragment-local PSSH data or require clear AAC silence fails without
replacing the buffered media.

The multiplexed path validates each track against the original movie
fragment before splitting. It retains the protected track and movie PSSH
boxes, filters track defaults and recalculates both offsets in each output.
Tests combine two WPT tracks with separate media data boxes and reappend
both generated streams independently. Invalid offsets on either track
prevent publication of the entire fragment.

The [headless sender test](tools/sender/README.md#encrypted-delivery)
exercises a directly attached MediaSource with a receiver-wide CAF
`playbackConfig`. Generated DASH loads carry the configured license route
and hooks through the player bridge. The test compares encrypted bytes
and verifies rejection of an insecure license URL from the request hook.
It cannot verify CDM behavior or successful license installation.

Other encryption schemes and CDM playback of rotating streams remain unverified.

## Encrypted WebM input

The [WebM adapter](crates/vibecast-mse/src/webm/encryption.rs) accepts
separate or multiplexed VP9 and Opus with [WebM AES-CTR encryption](https://www.webmproject.org/docs/webm-encryption/).
VP9 requires partitioned blocks with a clear frame header. Opus uses
full-sample encryption. The MSE append dispatches the original
[WebM initialization data](https://www.w3.org/TR/eme-initdata-webm/) as
one `webm` event per protected track in header order. WebM track numbers
associate each 16-byte key ID with its samples, even if the blocks arrive
in a different order. The DASH output carries the same
ciphertext, IVs and clear/encrypted byte ranges in CENC MP4. Only the
test player receives the synthetic key.

Encrypted Opus hides its packet duration. The adapter uses the block
duration or the next timestamp in the cluster and rounds to the Opus
2.5 ms grid. The last packet of each cluster needs a duration. The adapter
preserves pre-skip and explicit discard padding. A packager that drops
discard padding can leave an ambiguous partial final packet.
Clear lead blocks on an encrypted track remain unsupported. This does not establish
encrypted WebM file playback or add WebM to a player's EME profiles.

## Encrypted WebCodecs chunks

Window and dedicated worker scripts can select `encryptionScheme: "cenc"`
on a VP9 or Opus decoder configuration. Each encoded chunk supplies its
own `decryptConfig` with a 16-byte MP4 key ID, an 8- or 16-byte IV and an
optional subsample layout. Pairs must cover the whole packet and fit a
one-byte `saiz` record size. An omitted or empty layout means the entire
packet is encrypted. VP9 key frames need either a clear frame header or
explicit `codedWidth` and `codedHeight`. A delta frame with a different
key ID or IV size uses a fragment-local `seig` sample group. Each fragment
compares both fields to the track defaults, even across append calls.
Returning to both defaults needs no override. A change on a key frame
starts a new DASH period.

The [packager](crates/vibecast-mse/src/cenc/chunks.rs) preserves the
ciphertext, writes the protected sample entry and adds `senc`, `saiz` and
`saio` to each fragment. The script must arrange its own EME session.
The packager receives no content keys and synthesizes no PSSH.
The [sender test](tools/sender/README.md) exercises the path with
synthetic VP9 and Opus, a temporary Clear Key session and decoded
timestamps checked against both source clocks.

## Initialization data events

The MP4 parser collects [consecutive PSSH boxes](https://www.w3.org/TR/eme-stream-mp4/)
in input order before splitting tracks. A repeated initialization causes a
new event. An incomplete box waits for more bytes. Each append accepts up
to 128 groups and 1 MiB of initialization data, with at most 32 PSSH boxes
per movie or fragment.

The runtime dispatches a trusted [encrypted event](https://www.w3.org/TR/encrypted-media-2/#initdata-encountered)
on the attached element with `initDataType` set to `cenc` and a separate
ArrayBuffer for each group. This path handles script-supplied MSE data.
The sender checks the event bytes before opening the player. The
[WPT runner](tools/wpt/README.md) also checks handler attributes and
rejection of malformed encrypted sample entries. Event handler support
alone does not establish that playback is waiting for a key.

## Key system negotiation

The [Window binding](crates/vibecast-runtime/src/eme.js) exposes
`navigator.requestMediaKeySystemAccess` to HTTPS and HTTP loopback
documents. The [independent configuration selector](crates/vibecast-eme/src/lib.rs)
matches candidates in order against individual profiles. Each profile must
describe capabilities that work together, including codec, encryption
scheme, robustness, session types and permitted storage. For the first
satisfiable candidate, vibecast compares the valid profiles in
[EME configuration order](https://www.w3.org/TR/encrypted-media-2/#get-supported-configuration-and-consent).
It considers initialization data types, then video, then audio. At the
first difference it prefers the profile retaining the earlier requested
entry. Registration order breaks ties. This lets a receiver request a
specific robustness level followed by a default fallback without losing
the preferred level to a player that lists its default profile first.

The selector uses
the [WHATWG MIME parser](https://github.com/servo/rust-url/tree/main/data-url)
and preserves the caller's original content type in `getConfiguration()`.
For `avc1` and `avc3`, the selector compares the
[six hexadecimal digits](https://www.rfc-editor.org/rfc/rfc6381#section-3.3)
independently of letter case. Sample entry names remain case-sensitive.
Only single-codec capability entries are currently supported.

The receiver window also exposes [decodingInfo()](https://www.w3.org/TR/media-capabilities/#dom-mediacapabilities-decodinginfo)
for file and Media Source queries. The [binding](crates/vibecast-runtime/src/media_capabilities.js)
checks the selected player's codec, dimensions, frame rate and HDR output.
An encrypted query submits both tracks together to the same EME selector.
An unsupported combination returns `supported: false` and null access.
The sender fixture uses the returned access object to create the keys for
its playback session. A denied document receives `SecurityError`. Workers
can query clear playback with the same decoder and display limits. An
encrypted query in a worker rejects with `InvalidStateError`.

Players that advertise only license forwarding reject direct access with
`NotSupportedError`. The [test player](crates/vibecast-runtime/src/worker/wpt/eme.rs)
accepts temporary Clear Key sessions for AVC and AAC. The upstream page
answers a `keyids` or Common PSSH request with a public fixture license.
Before decoding each representation, the test player checks the element,
its current MediaKeys attachment and the DASH key ID. If the key is missing
it reports `waitingforkey` and gives the page a chance to supply it.
Only decoded frame timestamps advance playback. The [headless tests](tools/wpt/README.md)
cover initial key acquisition, source replacement, distinct audio and video
keys and sequential key changes across DASH periods. The two-video WPT
opens two independent MediaKeys sessions in one document. FFprobe decodes
the two presentations in turn. The test verifies that each video advances
on its own timeline with its own attachment. During a key stall
the receiver signals the drop in readiness and holds the last decoded
position. The browser adapter sends the current key status map before
acknowledging a successful update, even if the native change event is delayed.

The CENC tests verify byte preservation for rotation within a fragment.
Vibecast checks [sample group overrides](https://www.w3.org/TR/eme-stream-mp4/#stream-format)
against the track and fragment description tables. Mapping runs cannot
extend beyond the sample count. A shortened mapping leaves the remaining
samples under the default, including after a cut. The parser and editor
use the IV size of each run to locate its records. A metadata test mixes
8-byte and 16-byte IVs in one fragment, cuts inside the second run and
reappends the result for both inline and auxiliary-only records.
[Decoding the rotating fixture](tools/wpt/README.md) remains incomplete.

The [sender tests](tools/sender/README.md#encrypted-delivery) also pair
the pinned encrypted AVC track with synthetic CENC AC-3 and E-AC-3 audio.
They use a temporary Clear Key session and verify all 160 six-channel
frames, DASH codec and speaker layout, seek and closure.
Hardware output protection remains unverified.

## Encrypted media permissions and sandboxed document origins

On each top-level load or navigation the runtime parses the final response's
`Permissions-Policy` header with [sfv](https://docs.rs/sfv/0.15.0/sfv/).
The `encrypted-media` feature defaults to `self`. Supported entries include
`*`, `self`, HTTP(S) schemes and quoted HTTP(S) origins with optional
subdomain and port wildcards. With `encrypted-media=()` or an allowlist
excluding the document, key system requests reject with `SecurityError`
before reaching the player.

The [Permissions Policy query methods](https://w3c.github.io/webappsec-permissions-policy/#policy)
expose a snapshot of the allowed origins for this feature. Disabled documents
and opaque sandboxed frames report an empty list. Modifying the query objects cannot
grant access. Report-only policies and violation reporting are unsupported.

The [frame loader](crates/vibecast-runtime/src/worker/frame.rs) runs
`srcdoc` and HTTP(S) documents on insertion and on [iframe navigation](https://html.spec.whatwg.org/multipage/iframe-embed-object.html#the-iframe-element).
A connected frame retains its window proxy across navigations. Changes to
`src` take effect only when `srcdoc` is absent. Removing `srcdoc` selects
the current URL or a blank document. Each navigation retires the previous
heap, drops its queued messages and checks the new document's sandbox and
encrypted-media permissions. Blank documents require no child heap.
Each scripted frame has a separate QuickJS heap. Its storage, scripts,
global objects and [timers](crates/vibecast-runtime/src/timers.js) are private.
The host wakes a frame at its earliest timer deadline. Navigation or removal
cancels its timeouts and intervals. A [sandboxed frame](https://html.spec.whatwg.org/multipage/iframe-embed-object.html#attr-iframe-sandbox)
requires `allow-scripts` to execute JavaScript. Without `allow-same-origin`
its origin is opaque and it cannot access storage or encrypted media.

[Permissions inheritance](https://www.w3.org/TR/permissions-policy-1/#algo-define-inherited-policy)
uses the parent response, the iframe's `allow` attribute and the child
response. Same-origin documents inherit access by default. Cross-origin
documents need an explicit container grant such as `allow="encrypted-media"`.
A grant cannot override a restrictive response header. The container
reports the inherited permission. The child document also applies its own
header before negotiating a configuration. A denied request in a secure
context rejects with `SecurityError`.

Permitted frames can use the [same configuration selection](crates/vibecast-runtime/src/eme-access.js)
as the receiver to check the selected player's profiles. Each permitted
document opens its own player connection on the first `createMediaKeys()`.
The host supplies the document origin and routes replies to its heap.
Navigation and removal release that document's sessions. Late replies
cannot reach the replacement document, even when request IDs repeat.
Only the top-level receiver controls the playback surface. Attaching keys
to a child media element rejects with `NotSupportedError`.

Remote frames require HTML. Cross-origin loads require HTTPS or trustworthy
loopback. The loader accepts inline classic scripts and same-origin external
JavaScript with a JavaScript MIME type in remote documents. It rejects redirects,
documents carrying X-Frame-Options or Content-Security-Policy headers and
external scripts with integrity requirements. It shares the receiver's request
budget and deadline. Four scripted frames may be active, each with a 4 MiB
heap. Individual documents, scripts and message batches are limited to
256 KiB. Frames exchange JSON messages with origin checks. Removal discards
pending messages and the heap. Reconnecting creates a fresh window proxy.
Nested frames, shared DOM access and transferable objects across heaps
remain unsupported. The EME sender fixture navigates a single frame between
two loopback origins to check that an iframe grant cannot override the
parent's same-origin response policy.

## Direct MediaKeys transport

A player opts in with 1–32 joint profiles in `capabilities.emeProfiles`
during registration. See the [wire types](crates/vibecast-eme/src/backend.rs)
and [simulated player](tools/sender/eme.py). Each `eme` frame carries the
document origin, a socket-local `documentId`, a document-local `requestId`
and an operation. The player returns `emeReply` with the same `documentId`
and a `reply` containing `requestId` and `result`.

| Operation | Successful result |
| --- | --- |
| `createMediaKeys` | `done` after creating keys for the selected configuration |
| `setMediaKeys` | `done` after attaching or detaching on the indicated element |
| `setServerCertificate` | `certificate` with the CDM's boolean result |
| `getStatusForPolicy` | `policy` with the CDM's key status |
| `generateRequest` | `session` with the CDM-assigned session ID |
| `load` | `loaded` with a boolean indicating whether the persistent session exists |
| `update`, `remove`, `close` | `done` after the matching operation succeeds |

MSE and EME share [BufferSource validation](crates/vibecast-runtime/src/media_idl.js).
The [sender regression](tools/sender/eme.js) checks that shared and resizable
buffers, including typed arrays and DataViews, fail conversion before
a session changes state. The bindings read the native buffer and view
accessors even if a script shadows `buffer` or `resizable`. A valid request can then use the same session.

The [session binding](crates/vibecast-runtime/src/eme-session.js) assigns
each session a document-local numeric `handle`. Players must check the
negotiated session types and isolate persistent data by origin. Send the
creation or load reply before events for the handle. Unsolicited events
use `requestId` zero and result type `event`. Session events carry a `handle` and an event name.

- `message` carries a `messageType` and base64 `message`. The receiver
  application chooses its license endpoint and calls `update` with the response.
- `statuses` replaces the status map with `entries` of base64 key IDs and
  status strings. Only the player reports whether keys are usable.
- `expiration` supplies milliseconds since the Unix epoch or null for unknown.
- `waitingForKey` targets `elementId` and `keysId` instead of a session handle.
  The native decoder reports whether current data is available. The runtime
  updates the active element's ready state and fires a trusted
  [waitingforkey event](https://www.w3.org/TR/encrypted-media-2/#wait-for-key)
  only for a matching attachment.
- `closed` supplies the CDM closure reason. This clears statuses, resolves
  `closed` and cancels outstanding updates. Late replies and events for
  retired handles are ignored. A hardware context reset or an internal
  error [closes all sessions on that MediaKeys instance](https://www.w3.org/TR/encrypted-media-2/#cdm-unavailable),
  including idle sessions and pending loads. A hardware reset permits new
  sessions on the same instance. An internal error prevents reuse. Other
  MediaKeys instances stay active.

Failures carry an enumerated error name. Failed attachment leaves the
previous mapping intact. The runtime allows 32 outstanding requests per
document with a five-second timeout. The browser adapter limits each
document to 32 MediaKeys instances, including pending creations. Rejected
requests free their slots. Players must release all document
handles on `emeRelease` or socket loss. A document can request keys before
Cast launch completes, so replies travel independently of playback reports.

Run `uv run --locked sender.py test eme` from `tools/sender` to check
startup, concurrent session requests before playback, license rejection
after HTTP success, renewal, key status rotation, persistent load, cancellation,
reset isolation, recovery, stale completions, attachment rollback and
release over the player WebSocket. This control test uses no media.

A generated DASH stream with an acknowledged MediaKeys attachment carries
`stream.eme` with `documentId`, `elementId` and `keysId`. The runtime supplies
the document ID from the player connection. A player must match all three
before playback. Direct control takes precedence over CAF license defaults
on this element. Run `test mse-eme` alongside `test mse-cenc` to check both
paths with the same encrypted samples.

The [`mse-clearkey` sender test](tools/sender/README.md#encrypted-delivery)
also completes application-managed license acquisition before the first
media load. The test player checks both delivered tracks against WPT,
decodes them with FFprobe and reports the decoded position. A Cast seek
moves back within those frames before session closure and STOP. This
exercises the receiver, bridge and player WebSocket without a device CDM.

The `mse-cenc-rotation` scenario exercises two simultaneous temporary
sessions on the same MediaKeys. The generated VP9 track changes its default
key at two seconds and changes back at four seconds. The Opus key stays
constant. The simulated player verifies all 50 video and 250 audio packets
and decoded timestamps across the three DASH periods. After seeking back
to two seconds, closing the first session leaves the second usable. This
test opens a decoder per period.

The `mse-cenc-groups` scenario rotates keys inside each fragment of a
single AVC representation. The same two-session exchange supplies the
simulated player with both video keys. GPAC handles the sample groups in
the test player. All 120 decoded frames match the synthetic clear source.
The separate [WPT fixture](tools/wpt/README.md) remains incomplete.

## Decision

Implement the [W3C EME API](https://www.w3.org/TR/encrypted-media-2/) for
downloaded receiver applications. Let each registered player advertise the
DRM operations it can perform. Start with stock Kodi and InputStream Adaptive
using Vibecast's license proxy. Use direct session control where available,
starting with the browser player.

Keep application and player names out of the receiver's DRM decisions.
The player's content decryption module (CDM) owns the keys and decrypts
media on the playback device. Vibecast never needs the content keys.

## Responsibilities

| Component | Responsibility |
| --- | --- |
| `vibecast-mse` | Preserve encrypted samples, timing, key IDs, initialization data and encryption metadata through buffering and DASH generation. |
| [`vibecast-eme`](crates/vibecast-eme/src/lib.rs) | Select the first supported configuration using the player's joint capabilities. Define typed player commands and replies. The JavaScript binding owns per-document session state. |
| `vibecast-runtime` | Expose EME objects to receiver JavaScript and connect media elements to the selected backend. |
| Player API and bridge | Advertise capabilities, route license exchanges and carry optional session commands and events. |
| Player adapters | Translate the generic protocol to local playback and CDM interfaces. |

## Two complementary capabilities

### License exchange

The player initiates license acquisition. The proxy carries opaque challenge
and response bytes. This path can support both ordinary license URLs with
CAF request and response hooks, and some application-managed EME exchanges.

1. The receiver supplies encrypted DASH and a session-scoped license URL.
2. The player opens the stream and its CDM generates a challenge.
3. The proxy associates the request with the current playback generation,
   stream and, when available, CDM session ID and initialization data.
4. For a configured license URL, forward the request using the existing
   hooks. For application-managed EME, deliver a `message` event to the
   matching session and hold the HTTP request open asynchronously.
5. The application obtains a license and calls `session.update(response)`.
   Return those bytes to the waiting player. The player submits them to its CDM.

Keep the JavaScript event loop available while the request is pending.
Bound waits and cancel outstanding exchanges on stop, replacement or
disconnect. Reject ambiguous or stale responses. A Cast session ID alone
cannot identify a CDM session. Never log challenges, licenses or credentials.

**The proxy cannot confirm license installation.** HTTP delivery alone
cannot justify resolving `update()` as successful, marking keys usable or
inventing an expiration time. If the backend lacks a required operation,
reject the unsupported configuration or operation explicitly. Treat
proxy-only compatibility as partial EME.

### Direct session control

Use the player WebSocket for explicit session operations and authoritative
CDM results. A player can also use the HTTP proxy for license transport.

- Negotiate key systems, codecs, encryption schemes, robustness, session
  types, persistent state and output-policy support per player.
- Support media-key attachment, server certificates, session creation,
  request generation, updates and closure. Support loading and removing
  persistent licenses only when the backend allows them.
- Correlate commands and acknowledgments with the actual playback session.
  Forward CDM messages, key status changes, expiration, errors and closure.

### Browser adapter

The browser registration lists only key systems that pass
[Shaka’s DRM probe](https://github.com/shaka-project/shaka-player/blob/v4.16.3/lib/drm/drm_engine.js#L1622-L1866).
If the probe fails, the list is empty. Direct session support is reported
separately in `emeProfiles`. Shaka discovery and the subsequent native CDM
queries share a five-second startup deadline. If Shaka stalls, the player
registers with clear playback only. If a later CDM query stalls, the
player keeps the completed profiles. This deadline does not apply to
session creation or license requests.

The [adapter](crates/vibecast-bridge/assets/eme.js) probes key systems
reported by Shaka using the browser's own EME API in a secure context.
The probe offers `cenc`, `cbcs` and `cbcs-1-9` as distinct
[encryption schemes](https://www.w3.org/TR/encrypted-media-2/#dom-mediakeysystemmediacapability-encryptionscheme).
Only the returned schemes are advertised, so support for the specific 1:9
pattern alone does not grant arbitrary CBCS patterns. The probe offers
a bounded set of AVC, HEVC, VP9, AV1, AAC and Opus
MP4 codec strings. It also checks AC-3 and E-AC-3 separately. For HD and
UHD it includes eight- and ten-bit VP9 and AV1 candidates. The [sender test](tools/sender/eme.js) checks that a
player with both clear HDR decoders can restrict encrypted HDR to VP9.
The browser filters candidates through `MediaSource.isTypeSupported`
before requesting access. It tries combined audio and video first, then
audio-only and video-only configurations. When the browser selects audio
alone, the adapter probes the remaining video candidate separately under
the same registration deadline. Two independent grants allow either track
on its own and never imply joint support. If no candidate survives, direct
session support stays empty. Headless adapter tests exercise the registration
logic with simulated MediaSource and CDM responses. They do not verify
encrypted HEVC or AV1 decoding on a device.
Only the codecs returned together by the browser are advertised.

The receiver sets the [Cast CBCS flag](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.system#DeviceCapabilities)
in both the initial HTTP request and the receiver API when a temporary EME
profile offers `cbcs` for a supported MP4 video codec. With
`display_supported = false` it checks audio instead. Otherwise the flag
stays absent unless explicitly configured. The `is_cbcs_supported` override
affects reporting only. EME still negotiates each profile independently.

For Widevine the adapter also probes the
[software and hardware robustness levels](https://shaka-project.github.io/shaka-player/docs/api/tutorial-drm-config.html)
separately. The hardware probe includes software audio, allowing a browser
to grant secure video alongside a different audio level. Each profile comes
from one native configuration. The selector never borrows a track from
another profile. These probes do not set a device security level or promise
a particular resolution.

Native negotiation can [filter out capabilities](https://www.w3.org/TR/encrypted-media-2/#get-supported-capabilities-for-audio-video-type).
When creating MediaKeys the adapter checks that all previously selected
initialization data types, codecs, schemes and robustness values are still
present. If the native configuration has narrowed, creation rejects with
`NotSupportedError` and releases the reservation.

The adapter requests temporary sessions
without persistent state or distinctive identifiers. Downloaded receivers
share the browser player's web origin, so the adapter declines persistent
licenses even when the underlying CDM supports them.

Receivers may attach MediaKeys before or after calling `play()`. If a
selected track has protected samples and there is no CAF license URL, a
player with direct EME waits for attachment before its first DASH load.
The media element fires `waitingforkey` once during that wait. Clear samples
with PSSH metadata alone can still play. The `test mse-eme-late` scenario
attaches in that event handler and checks the first load.

The adapter
supports one attached media element at a time. It checks the stream binding
against the native video element before and after Shaka loads. For that
stream only, the DASH preprocessor leaves license acquisition to the receiver
by excluding ContentProtection nodes from Shaka's parser tree. The served
MPD and encrypted samples retain their protection data. The receiver already
gets its initialization data from the corresponding MSE append. The browser
adapter consumes the duplicate encrypted event on the bound element to
avoid [Shaka's missing DRM information error](https://github.com/shaka-project/shaka-player/blob/v4.16.3/lib/drm/drm_engine.js#L555-L580).
An ordinary load restores the default parser.

Run `node --test crates/vibecast-bridge/tests/eme.test.mjs` with Node 24.
The headless tests use the shipped player code with simulated DOM, Shaka,
socket and EME APIs. They check registration, native API call ordering,
element identity, stale handles, rejected updates and teardown. A separate headless check used
[Shaka 4.16.3 TXml](https://github.com/shaka-project/shaka-player/blob/v4.16.3/lib/util/tXml.js)
on the generated two-track MPD. The preprocessed tree retained both segment
templates. The original MPD retained all six protection entries. Full Shaka
loading, CDM ownership during reload and successful decoding still require
an authorized playback test. The browser integration is experimental.

## Expected player differences

| Workflow | Stock Kodi with license proxy | Browser with direct EME, experimental |
| --- | --- | --- |
| License requested while opening encrypted media | Good initial candidate | Supported if the browser grants access |
| License required before the app supplies media | Can stall because the player needs media to initiate DRM | Can request a license from supplied initialization data |
| App waits for `keystatuseschange` | No authoritative callback through HTTP | Forward native events |
| Renewal and key rotation | Depends on player-generated requests and session correlation | Forward native messages and status changes |
| Persistent licenses | No general playback-session lifecycle control through the proxy | Disabled for shared-origin safety |

The proxy does not impose a resolution limit. Widevine L1, secure decoding,
HDCP, codec support, entitlement and service policy still govern quality.
Verify the actual security level before advertising it. Android alone is
insufficient evidence of L1.

Keep Kodi-specific configuration in the add-on. The
[InputStream Adaptive DRM interface](https://github.com/xbmc/inputstream.adaptive/wiki/Integration-DRM)
can include challenge, session ID, key ID and PSSH in license requests on
supported versions. Its documentation warns that Android pre-initialization
may use a different session from playback. Kodi's
[Python CryptoSession](https://github.com/xbmc/xbmc/blob/b7a559e81ab7413eeb7700d22404976273296be5/xbmc/platform/android/media/drm/MediaDrmCryptoSession.cpp#L80-L112)
also creates its own session. Neither establishes control over the active
decoder's session.

## Implementation and verification order

1. Preserve protection signaling and sample encryption metadata in the MSE
   path. Verify PSSH, key IDs, subsample mappings and offsets after splitting
   or trimming fragments. Reject transformations that cannot preserve them.
2. Use an authorized Widevine test stream to compare direct DASH and
   generated DASH through the existing proxy on Shaka and Kodi on the Shield.
   Verify decoded playback, seeking and license rejection.
3. Build the independent EME state machine and JavaScript bindings. Run the
   applicable [EME Web Platform Tests](https://github.com/web-platform-tests/wpt/tree/master/encrypted-media)
   and report passing, failing and incomplete cases separately.
4. Exercise application-managed license exchange with the sender harness.
   Cover concurrent sessions, renewal, rotation, cancellation, stale replies
   and an app that requests a license before supplying media.
5. Add direct session control to the browser adapter. Verify that rejected
   licenses reject the matching promise and that key status events come
   from the CDM used by the decoder.
6. Measure real receiver compatibility on each player. Consider an upstream
   InputStream Adaptive extension or a native player only for demonstrated
   gaps that require control of the playback session.
