# Cast receiver compatibility audit

A phone can load a URL, edit a queue and switch tracks while the downloaded
receiver still has no JavaScript API for those operations. For wider app
support, the first priorities are to preserve the sender's request, run the
receiver's callbacks and carry its network decisions through to the player.

The original inventory below covers vibecast at `75fb9e3`. It distinguishes the Cast Application
Framework (CAF) visible to downloaded code, the native Cast media protocol
and the selected player's actual playback. It provides a baseline for implementation.
The counts in that inventory are historical.

## Playback verification and open work

The [sender checks](../tools/sender/README.md#decoded-resolution-and-widevine)
use CastV2 and isolated, muted instances of installed Chrome and Kodi on macOS.
The results below include the receiver changes through `27f3693`.

| Area | Observed | Still to verify or implement |
| --- | --- | --- |
| Cast media | A second sender joined the running YouTube session. Pause, seek, resume and stop passed on the 2160p run. | Investigate intermittent startup, second-sender and resume timeouts during live receiver tests. [Status, size and error checks](#remaining-audit-checks) remain open. |
| CAF | The downloaded YouTube receiver paired without sign-in. A local CAF receiver exercised LOAD and both license hooks. | Test more downloaded receivers, including application-managed EME. Recheck the historical API counts and remaining ad tracking macros. |
| MSE and DASH | The [fireplace video](https://www.youtube.com/watch?v=qkO2BJFYqvE) advanced from 640×360 through 2560×1440 to 3840×2160. A repeat from 1920×1080 reached 3840×2160 and added 128 frames over 5.11 seconds at UHD with no additional drops. The [3840×2026 test](https://www.youtube.com/watch?v=k2tt-oMTAJI) sustained that size for 60 seconds through eviction with no dropped frames. | Earlier runs hit HTTP 404 on evicted segments and Shaka 1001 during a switch. After the DASH timeline and prefetch fixes, the desktop retest switched from 854×450 through 1920×1012 to 3840×2026 with no failed segment requests during the 60-second UHD check. Verify longer runs, HDR and 60 fps separately. |
| EME and Widevine | [Direct and generated DASH](../EME.md) decoded encrypted AVC after a seek on Chrome. Kodi reported active 1024×436 video and an advancing player clock beyond 18s on both paths. Both reported a rejected license to the sender. Chrome also passed receiver-managed EME with a temporary session. | Chrome Clear Key passed encrypted AAC and Opus, rejection and recovery, and video key rotation across DASH periods. Check Widevine audio, renewal, rotation and Shield L1. The UHD video above was clear. No protected UHD claim follows from these runs. |

The virtual display size sets the test environment. Video dimensions,
advancing media time and frame counters come from the player element.
They do not measure physical HDMI output. For VP9 without a signaled WebM
level the remuxer estimates the minimum from [picture size limits](https://www.webmproject.org/vp9/levels/).
Bitrate and frame rate can require a higher level.

### Cast application discovery

Some senders browse for an application using a [DNS-SD subtype](https://developers.google.com/cast/docs/reference/ios/interface_g_c_k_discovery_criteria)
before asking for availability over CastV2. On the Shield, the original
Kodi receiver and the official receiver both advertised audio output and
answered APP_AVAILABLE. Only the official receiver answered subtype queries
for Spotify and YouTube.

The platform now answers IPv4 multicast PTR queries for eight-hex-digit
application IDs accepted by the registry. It points each result to the
existing player service, whose regular advertiser supplies TXT, SRV and
address records. Dynamic resolution accepts candidate IDs before consulting
the remote catalog, so discovery alone cannot establish that an app launches.

The macOS CLI with a temporary registered player passed subtype discovery
for Spotify, YouTube and a synthetic ID. The sender then launched the
production Spotify receiver and got a successful getInfo response. Phone
picker visibility, authenticated playback and Android deployment remain
unverified. The receiver can use document WebSockets, application and media
data bindings, a promised media element and a custom player factory.
Vibecast never injects MPL or Shaka into the receiver document, satisfying
[skipPlayersLoad](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.CastReceiverOptions#skipPlayersLoad).
The registered player remains responsible for decoding.

### Pinned Web Platform Tests

The last full [headless runs](../tools/wpt/README.md) are a separate baseline
from the Chrome checks. These are page counts. The full suites were not rerun
for the device pass.

| Suite | Passed | Failed | Incomplete or unable to start |
| --- | ---: | ---: | ---: |
| MSE | 95 | 3 | 0 |
| EME | 58 | 31 | 11 |

MSE gaps are the append event listener wrapper, conflicting core and tentative
expectations for `addSourceBuffer(null)`, and encrypted WebCodecs VP9 with
an eight-byte key ID and no coded dimensions. Clear Key passed 44 of 45 EME
pages with in-fragment key rotation incomplete. The proprietary subset
passed 9 of 50 in the headless runner. The Chrome cases exercise separate
paths and do not change those totals.

## In scope

- Generic audio and video playback through a self-contained receiver, including
  Android TV. No per-service conditions. Keep local network access available.
- Receiver scripts, sender interoperability, device reporting, network access,
  queues, ads, tracks, live media, preloading and handoff between items.
- Media Source Extensions (MSE) and the best stream the service authorizes and
  the player can sustain, including 4K. Verify both the offer and the output.
- Record UI, platform and cloud differences so a missing dependency stays
  visible. Custom app interfaces remain outside the audio and video goal.

## What the public API inventory shows

The [symbol inventory](cast-web-receiver.csv) has one row for each of the
1,460 unique entries in Google's [Web Receiver index](https://developers.google.com/cast/docs/reference/web_receiver/index-all).
Filter by area, kind or review result. A missing method can block an entire app.
Many missing constants can be irrelevant to the same app. These counts cannot
predict a percentage of working apps.

| Public surface | Current behavior | Main consequence |
| --- | --- | --- |
| 132 methods including UI | 100 absent, 7 stubs, 25 callable with partial or unverified semantics | A script can fail during initialization even if its stream would play |
| 48 of those methods on PlayerManager | 32 absent, 2 stubs, 14 callable | Missing media resolution, configurable commands, live time and status operations |
| 25 on CastReceiverContext | 13 absent, 1 stub, 11 callable | Incomplete device queries, sender management and lifecycle |
| 23 receiver options and 19 playback settings | Only playbackConfig, licenseUrl and protectionSystem reach the relevant runtime paths | Scripts can successfully assign hooks that never run |
| 81 player and 10 system event types | 6 partial event paths, 85 without corresponding dispatch | Apps can wait indefinitely for readiness, completion or failure |
| 39 media message types | 20 native requests and 4 native outputs represented, only LOAD intercepted, 15 without standard dispatch | Native controls can bypass app policy |
| 20 command flags | 11 have related Rust constants, the JS Command object is empty | JS bitmask operations can silently produce zero |
| 13 device capability keys | 6 visible in the probe, 7 absent | A receiver may choose a lower rendition before making a media request |

### How to interpret the evidence

I indexed the [Cast guides](https://developers.google.com/cast/docs/overview),
[SDK references](https://developers.google.com/cast/docs/reference) and
[release notes](https://developers.google.com/cast/docs/release-notes).
The automated pass collected 621 page files with 604 distinct bodies including
sender and Android TV material. The comparison covers every indexed Web Receiver
symbol. Other platforms were reviewed for requirements on the receiver.
It does not cover every sender method individually, undocumented Google services,
or private app protocols.

I evaluated [receiver.js](../crates/vibecast-runtime/src/receiver.js) in an
isolated Node VM with a minimal document, media element and sample 2160p
profile. I checked namespace properties, prototypes and objects returned by
the context, player and UI accessors. I compared the result with the Rust
request, status and player paths. The actual runtime uses QuickJS. This
probe checks visibility. The behavior tests below are still needed.

- A key echo means a proxy returns the property name even for invented keys.
  Enumeration, numeric values and feature detection can all differ from CAF.
- A stub is a placeholder or empty return. A callable method still needs
  argument, return, timing, event and error tests.
- A data field is classified by its apparent mapping. Plain objects may carry
  extra data without dedicated support. A native counterpart may lose it later.
- Three index entries had no usable detail page. They are marked index only
  in the CSV. These cover the media time on TimeDriftedEvent and the type
  fields on AllowGroupChangeEvent and GroupCapabilitiesChangeEvent.

## First priority — get an arbitrary load through the receiver

### Preserve the sender's request and the public media identity

[LoadRequestData](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.messages.LoadRequestData)
and [MediaInformation](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.messages.MediaInformation)
are richer than [LoadRequest](../cast/cast-messages/src/media.rs) and
[MediaInfo](../cast/cast-messages/src/common.rs). The
[runtime adapter](../crates/vibecast-runtime/src/lib.rs) reconstructs the
interceptor input. It includes the request ID, media, position, autoplay,
custom data and optional track IDs and rate. This loses information before
the receiver gets a chance to resolve the stream.

- Preserve the original field presence and valid extensions through validation
  and JS dispatch. Include credentials and type, load options, queue data,
  sequence and session context where present. Launch credentials have a
  separate lifetime. Keep request and media custom data distinct.
- Preserve omitted time versus explicit zero, especially on live content.
  Preserve HLS format hints, ad data, user actions, track details and full
  metadata. Verify loads by entity or queue identifier without a direct URL.
- Use [PlayerManager](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.PlayerManager)
  URL resolution and per-load playback configuration. Keep a stable public
  content ID and metadata separate from private playback URLs. Synchronize
  metadata changes with the player, the current queue item and joining senders.
  Never publish signed playback URLs as titles or expose credentials in status.

**Proof** — Send an opaque ID plus synthetic credentials, nested custom data,
a queue and optional fields. Have the receiver refuse playback unless it sees
the expected input. Resolve a temporary URL, change title mid-playback and
verify the correct title on the player and a second sender. Repeat without
a position and with zero. Inspect outputs for disclosure of synthetic secrets.

### Give JS control of messages, events and lifecycle

The [context](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.CastReceiverContext),
[options](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.CastReceiverOptions)
and [events](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.events)
are a shared dependency for custom receivers and Google's default page.

- Dispatch supported inbound and outbound interceptors at the correct point.
  Handle replacement data, asynchronous results, suppression by null, errors,
  and PRELOAD falling back to LOAD. Apply the default action at most once.
  A replaced load, stopped app or disconnected player must invalidate pending
  work before it can affect the next session.
- Implement real enum values, constructors, default fields, type checks and
  supported-command mutation and enforcement. Distinguish functions that
  return a promise from functions that only enqueue a command.
- Separate context and player subscriptions. Support lists, categories,
  removal and correct event payloads and ordering. The current paths cover
  sender connect/disconnect, PLAYING, BUFFERING, TIME_UPDATE and MEDIA_STATUS
  in part. A raw PAUSED state misses PAUSE. IDLE alone cannot signal why media
  finished. Add readiness, loading, seek, track, progress, error, completion
  and shutdown events, plus stats and timed metadata where available.
- Honor namespace registration and removal, sender properties, targeted
  replies and broadcast, idle timeout, visibility, standby, app stop,
  status text, volume and disconnect reasons. Verify legacy
  [receiver v2 migration behavior](https://developers.google.com/cast/docs/migrate_v2/receiver)
  separately from CAF.

### Display state

A player can send a display snapshot over its existing WebSocket at any
time after registration, including before a sender launches an app.

```json
{"type":"display","activeInput":true,"standby":false}
```

Each field is optional. Omission or null means unknown. Send both known
values on every change. The latest snapshot belongs to that connection,
independently of media sessions. Rapid changes can coalesce. Standby makes
the application invisible even if its input is selected. The browser
player reports tab visibility and leaves hardware standby unknown.

The receiver passes the snapshot to READY and reconciles changes that
arrived during startup. The [CAF getters](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.CastReceiverContext#getVisibilityState)
preserve UNKNOWN. [VisibilityChangedEvent](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.system.VisibilityChangedEvent)
and [StandbyChangedEvent](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.system.StandbyChangedEvent)
carry booleans. Receiver documents also get visibilitychange and
webkitvisibilitychange when document.hidden changes. For unknown values
the virtual receiver retains its previous defaults on the Cast wire
(active input and awake), and the document defaults to visible.

Run `uv run --locked sender.py test load --dynamic` in `tools/sender`
to check launch, two senders, duplicate observations and standby changes.

### Application lifecycle and messages

[ReadyEvent.data](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.system.ReadyEvent#data)
carries an ApplicationData snapshot with the launch identity and namespaces
available at READY. Each getApplicationData call after READY returns a new
snapshot, including any listeners registered during startup. Mutations to
the event or its namespace list stay local to the application.

Custom [message types](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.system#MessageType)
are selected per namespace at launch. CAF customNamespaces and explicitly
typed legacy message buses can opt into STRING for verbatim UTF-8 input,
targeted replies and broadcasts. Other namespaces default to JSON. Reserved
Cast channels always use their own protocol. The runtime snapshots the
namespace list after READY. Multiple listeners can share a namespace.

[CastReceiverContext.stop](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.CastReceiverContext#stop)
and the legacy manager's stop request end the application session. Media
STOP only ends playback. Each launch has its own channel, so later status
updates cannot cancel an exit or stop the replacement app. The runtime
enters STOPPING and dispatches legacy onShutdown and CAF SHUTDOWN during
teardown. Handlers have up to one second within the hub's existing callback
drain. A shutdown handler can send a final message. Playback commands
issued during shutdown are discarded. The four documented application close
reason constants are available. The runtime does not report close reason
telemetry. Run `uv run --locked sender.py test custom --dynamic` in
`tools/sender` to exercise this lifecycle with the simulated player.

[setApplicationState](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.CastReceiverContext#setApplicationState)
updates RECEIVER_STATUS for connected and joining senders. CAF and legacy
receivers share the same session-scoped value. READY can publish text before
the session channel is attached. Clearing the text restores the registered
app name. Downloaded receivers use the same URL filter as media titles.
If JSON escaping and the Cast envelope take an update over the frame limit,
the router falls back to the app name for that response. The two-sender
load fixture verifies recovery on the next update.

The [sender object](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.system.Sender)
now reports the user agent supplied by the sender's application CONNECT.
Each virtual connection keeps its own value, independently of the configured
receiver user agent. Both legacy and CAF connection and disconnection events
use the same snapshot. An omitted user agent yields an empty string.
Downloaded receivers can set
[maxInactivity](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.CastReceiverOptions#maxInactivity)
at startup or call setInactivityTimeout later. The default is ten seconds
and the minimum is five. A quiet transport gets a PING halfway through its
interval. Any inbound frame resets the timer, including a PONG. Multiple
sender IDs sharing a socket share its heartbeat. Monitoring ends when its
last app subscription closes or the app stops. A timeout reports
TRANSPORT_TOO_LONG_INACTIVE. The headless load scenario silences a second
sender and confirms the first can still query active playback.

Application idle time follows the [receiver checklist](https://developers.google.com/cast/docs/design_checklist/receiver).
A downloaded receiver exits after five minutes idle from READY or a return
to IDLE, or twenty minutes continuously paused. Playing and buffering clear
the deadline. Repeated state reports and heartbeats leave it unchanged.
Starting with [disableIdleTimeout](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.CastReceiverOptions#disableIdleTimeout)
set to true disables this policy independently of connection monitoring.

The [disconnect reason](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.system#DisconnectReason)
distinguishes an explicit virtual CLOSE, transport EOF, a peer reset and a
protocol framing error. Other I/O failures remain UNKNOWN. Unsupported
connection messages leave the subscription intact. Large message support
remains disabled.
The [load fixture](../tools/sender/load.js) checks two simultaneous senders
and the removal of one before another connects.

**Proof** — A fixture waits for READY, modifies a seek, suppresses another,
rejects a load and customizes outgoing status. Two senders must agree on
state and see the appropriate request IDs. Stop during a delayed callback,
launch another app and verify no late action or duplicate playback occurs.

### Carry callbacks through the shared proxy

The [core proxy](../crates/vibecast-core/src/proxy.rs) and
[stream relay](../crates/vibecast-core/src/relay.rs) already support native
media paths. A downloaded script's functions currently stay inside JS.
Use one per-load association between the runtime and proxy across all players.

| Stage | Required behavior |
| --- | --- |
| Before playback | Run setMediaPlaybackInfoHandler with fresh defaults, await the result and honor cancellation. Resolve the media URL without leaking it to senders. |
| Before a request | Run manifestRequestHandler, segmentRequestHandler, licenseRequestHandler or captionsRequestHandler for the matching resource. Apply URL, headers, binary body, timeout, credentials and available request context. |
| After a response | Run manifestHandler on text and segmentHandler or licenseHandler on bytes. Supply response headers and available context. Await transformations and propagate failures. |
| Delivery | Resolve relative URLs against the final upstream location. Apply shared manifest fixes to the transformed manifest. Relay when callbacks, CORS, cookies, headers or rewriting require it. Preserve direct delivery where safe. |
| Lifetime | Scope callbacks and cookies to the player, app and load. Handle redirects, retries, byte ranges, cancellation, expired URLs, concurrent audio and video, and refreshing live playlists. |

See [PlaybackConfig](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.PlaybackConfig),
[NetworkRequestInfo](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.NetworkRequestInfo)
and [NetworkResponseInfo](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.NetworkResponseInfo).
Google documents asynchronous request hooks for Shaka and excludes the caption
request hook on Shaka. There is no matching caption response hook in this API.
Track player-specific behavior explicitly. Also cover retry limits, startup
bandwidth, buffering, captions, license options and supported Shaka settings.
Allow local sources by default. Keep browser-origin rules for receiver scripts
separate from controlled media delivery to the selected player.

**Proof** — Make a local upstream reject missing edits at each stage. Include
a nested HLS playlist, a DASH timeline, subtitles, a redirected range request,
a synthetic binary challenge and a response containing zero and 0xff bytes.
Test direct and automatic relay paths, a cross-origin redirect, two isolated
players and a cancelled load. Never record authorization values, challenges,
responses or signed URLs in diagnostics.

## Shared media protocol and sender behavior

Compare [Cast media messages](https://developers.google.com/cast/docs/media/messages)
with [CAF messages](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.messages)
and the [native session](../cast/cast-media/src/lib.rs). A CAF type can
describe a response or internal event. Adding every name as a raw inbound
Cast command would produce incorrect behavior.

| Coverage at the audited revision | Message types |
| --- | --- |
| Native playback inputs | GET_STATUS, LOAD, PLAY, PAUSE, SEEK, STOP, SET_VOLUME, SET_PLAYBACK_RATE, EDIT_TRACKS_INFO |
| Native queue inputs | QUEUE_LOAD, QUEUE_INSERT, QUEUE_UPDATE, QUEUE_REMOVE, QUEUE_REORDER, QUEUE_NEXT, QUEUE_PREV, QUEUE_SHUFFLE, QUEUE_GET_ITEM_IDS, QUEUE_GET_ITEMS, QUEUE_GET_ITEM_RANGE |
| Native outputs in the CAF list | MEDIA_STATUS, QUEUE_CHANGE, QUEUE_ITEM_IDS, QUEUE_ITEMS |
| Missing playback and credential handling | LOAD_BY_ENTITY, SET_CREDENTIALS, PLAY_AGAIN, PRELOAD, PRECACHE, EDIT_AUDIO_TRACKS, SKIP_AD |
| Missing interaction and focus handling | CUSTOM_COMMAND, USER_ACTION, DISPLAY_STATUS, FOCUS_STATE |
| Missing transfer and cloud paths | STORE_SESSION, SESSION_STATE, RESUME_SESSION, CLOUD_STATUS |

### Entity playback since the audit

Dynamic receivers advertise `urn:x-cast:com.google.cast.cac` when they
register a media URL resolver or an interceptor for LOAD, LOAD_BY_ENTITY,
SET_CREDENTIALS, USER_ACTION, CUSTOM_COMMAND or DISPLAY_STATUS. The host
handles this JSON channel separately from custom namespaces. A connected
sender can supply [credentials](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.messages.SetCredentialsRequestData)
and request [playback by entity](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.messages.LoadByEntityRequestData).
The receiver gets the request event and its asynchronous interceptor before
the ordinary LOAD event, interceptor and URL resolver. Load options and
shuffle hints reach the receiver. The entity itself never serves as a URL.

The command reply goes only to the requesting sender. SUCCESS acknowledges
submission to the player. Follow MEDIA_STATUS for actual playback. Credentials
are untrusted input scoped to one sender connection. Empty credentials clear
them. The sender fixture tests local Cast messages, including a rejected
update and a second sender. Google Assistant account linking and credential
refresh remain unverified.

When QueueBase initializes a playlist, the native queue selects the initial
item and validates all item IDs before calling the LOAD interceptor. The
current playlist stays active until the replacement resolves. The sender
test checks the start position, rejection of duplicate IDs, item lookup and
a second sender advancing within the same media session. Receiver-created
playlists on this channel start at normal playback speed.

### Receiver interactions since the audit

[User actions](https://developers.google.com/cast/docs/web_receiver/core_features)
can arrive on the media channel or the command channel. Each dispatches
REQUEST_USER_ACTION before the app interceptor. A successful media request
broadcasts a correlated MEDIA_STATUS. The command channel replies to its
sender. The app owns the action and any backend changes. Its
[UserActionState](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.messages.UserActionState)
entries appear on the matching public media item. Requests carrying a stale
media session ID on the media channel are rejected before app dispatch.

[Custom commands](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.messages.CustomCommandRequestData)
carry an opaque string. [Display status](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.messages.DisplayStatusRequestData)
requests reach the app without changing device visibility. Both use the
command channel and require an interceptor to acknowledge the request.
The headless sender tests cover dispatch and responses. Display rendering
and platform focus notifications remain outside this coverage.

### Replay since the audit

The shared media session accepts PLAY_AGAIN with an optional media session
ID. A supplied ID must match. During playback the receiver seeks to the
beginning of the current clip and resumes in the same session. A pending
load, client ad or live range without a seek window prevents this seek.

After natural completion, the receiver retains the final queue item for the
lifetime of the application or until replacement. Replay starts a new media
session, resolves the original descriptor again and preserves the clip bounds.
A stopped or failed item cannot be replayed. The receiver discards the old
player routes and does not retain top-level sender credentials. A source
that requires new authorization may therefore require a fresh LOAD.
Playback created directly by a script without a Cast queue item has no
descriptor to resolve after completion.

### Stream transfer since the audit

A dynamic receiver enables [stream transfer](https://developers.google.com/cast/docs/web_receiver/core_features#stream_transfer)
with the STREAM_TRANSFER command. The initiating sender can request
STORE_SESSION during buffered playback or live playback with a known range.
The host builds a LOAD from the original queue item, content position,
pause state, rate and active tracks. The snapshot includes the current
playlist, repeat mode and selected index.
The receiver can customize it with the SESSION_STATE interceptor. RESUME_SESSION
on the destination runs the resume interceptor and submits the result through
the regular LOAD path with the destination request ID.

For [live streams](https://developers.google.com/cast/docs/web_receiver/live),
the snapshot stores the content position relative to the live edge. The
destination starts at the edge and uses its first playing or paused report
to seek once within its own DVR window. A position that has expired maps
to the earliest available point. A zero offset or a destination without
a seekable range on that report leaves playback at the edge. A subsequent
manual seek or new load supersedes the pending offset. Ordinary LOAD
requests still use nonnegative positions.

Snapshots are private. They can contain sender URLs, custom data and fields
added by the receiver. The default snapshot excludes top-level sender
credentials and resolved player URLs. The initiating Cast connection and
media session must match. Disconnect, replacement and session end invalidate
access. An oversized snapshot gets INVALID_REQUEST instead of a partial
playlist. An app needing authentication can obtain credentials on the
destination or implement its own transfer callbacks.

The [sender tests](../tools/sender/README.md) transfer a three-item playlist
between isolated receivers, using a local script and Google's downloaded
Default Media Receiver page in separate runs. The harness stops the source
and delivers the snapshot. Live windows and decoder clocks are simulated.
Transfers during client ads, cloud orchestration and transfers of script-only
playback without a sender LOAD remain outside this coverage.

### Receiver error reporting

CAF receivers can enumerate the five message error types, twenty reasons,
forty [detailed error codes](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.events#.DetailedErrorCode)
and three severities. The load fixture returns structured ErrorData for LOAD
and SEEK and checks that the original sender request ID wins.

A terminal player failure produces a critical [ErrorEvent](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.events.ErrorEvent)
before MEDIA_FINISHED. The shared clock reports only the idle reason, so the
runtime uses MEDIA_UNKNOWN and keeps player diagnostics private. A throwing
or rejecting player listener produces APP with the local exception and
triggering event type. Other listeners still run. Failures inside ERROR
listeners do not generate recursive events.

### Remaining audit checks

- **Status and errors.** Preserve request correlation, distinguish unsolicited
  updates, validate session IDs and duplicate requests, and test invalid
  player state, unsupported commands and cancellation. LOAD_FAILED and
  INVALID_REQUEST already exist outside the 39 types. Check structured
  ErrorData, severity and [error codes](https://developers.google.com/cast/docs/web_receiver/error_codes).
  Pending loads and asynchronous media interceptors reserve each nonzero
  request ID per connection and sender. The cloud fixture blocks a page fetch
  while testing retries, a second sender with the same ID and reuse after
  cancellation. Vibecast replies privately with `DUPLICATE_REQUESTID` per the
  [media message guide](https://developers.google.com/cast/docs/media/messages).
  CAF uses `DUPLICATE_REQUEST_ID` in JavaScript. The spelling on a physical
  receiver remains unverified.
  The hub checks explicit media session IDs before handing controls to
  the receiver app. During a blocked queue fetch, a second sender used the
  same request ID to send STOP without a session ID and with an old ID.
  It received `INVALID_PARAMS` and `INVALID_MEDIA_SESSION_ID` respectively.
  The original sender received the page and continued playback in the same
  session. LOAD, QUEUE_LOAD and RESUME_SESSION can replace the session.
- **State and size.** Complete media status custom data, video information,
  active/loading/preloaded item IDs, extended status and break status.
  The [router](../cast/cast-receiver/src/router.rs) checks the encoded
  protobuf envelope before and after application callbacks. If a loading
  status exceeds the [frame limit](../cast/cast-proto/src/framing.rs), it
  drops a duplicate `extendedStatus.media` first. The queue fixture checks
  the title, loading state and session ID with a 34 KB UTF-8 title. It also
  checks GET_STATUS omission of oversized items and individual retrieval
  after a multi-item page exceeds the limit.
- **Sender interoperability.** Exercise discovery, launch, join, reconnect,
  two independent request counters, one sender leaving, last-sender policy,
  replacement, suspend/resume and application stop. Check media versus
  device volume. Compare [Android](https://developers.google.com/cast/docs/android_sender/advanced),
  [iOS](https://developers.google.com/cast/docs/ios_sender/advanced) and
  [Web](https://developers.google.com/cast/docs/web_sender/advanced) for
  discovery, active controls, tracks, queues, errors and metadata refresh.
  A direct TLS sender cannot test the phone's Cast dialog or OS controls.

### Device and stream volume

Receiver SET_VOLUME changes the device level and mute flag for one registered
player. MEDIA_STATUS reports a separate stream level, initially 1 and unmuted.
The player bridge receives the product of both levels and the logical OR of
both mute flags. A load with default gain and no mute leaves local player
settings alone. Hardware volume changes are not reported back to the receiver.

The [load fixture](../tools/sender/load.js) checks the initial device level
at READY, the legacy getter and [CAF volume events](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.system.SystemVolumeChangedEvent).
Run `uv run --locked sender.py test load --dynamic` in `tools/sender`
with the simulated player to check partial updates from two senders, duplicate
suppression and delivery to the bridge. The [core tests](../crates/vibecast-core/src/tests.rs)
cover independent mute and gain and rejection of an invalid level.

## Queues, transitions, ads, tracks and live playback

### Receiver-owned queues

The [native queue](../cast/cast-media/src/queue.rs) can edit, page, repeat,
shuffle and advance a list supplied by senders. A
[cloud-backed queue](https://developers.google.com/cast/docs/web_receiver/queueing)
can start with only an identifier. The downloaded receiver obtains items from
its own service as needed. This requires generic callbacks rather than a
catalog integration in vibecast.

- Implement the 10 [QueueBase](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.QueueBase)
  and 9 [QueueManager](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.QueueManager)
  methods. Bind the startup queue, await initialization, fetch around items,
  extend either end on demand and notify edits and current-item changes.
- Preserve container metadata, stable IDs, ordering, initial shuffle and
  unshuffle. Reconcile concurrent edits, sequence numbers and cancellations.
  Map QUEUE_NEXT and QUEUE_PREV to QUEUE_UPDATE interceptors with jumps
  of +1 and -1 as documented in the CAF message reference. Check older
  queue guide names against sender traffic before adding aliases.
- **Proof** — Start with no items and a queue ID. Return pages asynchronously,
  skip across an unloaded boundary, request previous items, shuffle and
  restore, edit from a second sender and discard stale pages after replacement.
  Both senders must converge on order, current item and sequence.

### Preloading and gapless playback

The [QueueItem reference](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.messages.QueueItem#preloadTime)
ties zero or omission to the prior download finishing. The
[core guide](https://developers.google.com/cast/docs/web_receiver/core_features#content_preload)
describes a 20-second default and distinguishes adaptive streams from ordinary files.
The wire model preserves omitted, zero, positive and negative hints.

Measured on the Shield TV Default Media Receiver with
[`probe-preload`](../tools/sender/README.md#measure-queue-preloading-on-an-idle-device).
The sender submitted two 24-second silent WAVs per queue with autoplay disabled
on item two. Times are seconds since QUEUE_LOAD, sampled status every 0.5 seconds.

| Second item preloadTime | First observed preloadedItemId | Second file GET |
| --- | ---: | ---: |
| 10 | 15.50 | 24.57 |
| -1 | absent | 24.25 |
| 0 | 0.77 | 24.15 |
| omitted | 0.72 | 24.24 |

The reference device announced a next item before it requested that file.
Only receiver-side preparation can be inferred from that ID. Repeat with
adaptive manifests to measure segment downloads. The stock receiver exposes
no app callback trace, so test callback order with an instrumented receiver.

Vibecast now resolves one speculative item through the direct receiver or
the downloaded receiver's PRELOAD interceptor, falling back to LOAD when the
interceptor is absent. A successful resolution supplies preloadedItemId and
can transfer into playback without resolving twice. The cloud fixture checks
callback order, metadata isolation, cancellation and fallback on rejection.
For zero or omitted hints, the browser reports the end of its continuous
buffer. The scheduler uses a 20-second window if full buffering is unknown
or has not occurred, including on Kodi. Positive hints use media time and
respect the clip end. A negative hint disables preparation.

The browser advertises preload support. For clear adaptive streams, it uses
[Shaka's preload manager](https://github.com/shaka-project/shaka-player/blob/v4.16.3/docs/tutorials/preload.md)
on the current player. The upcoming stream has separate proxy routes, which
survive promotion and expire on cancellation or teardown. The Chrome queue fixture
verifies early segment access and a single top-level manifest fetch for both
DASH to DASH and DASH to HLS transitions. Protected streams and players
without this capability still use ordinary player loads.

The browser schedules clear, progressive audio on a single Web Audio
clock for eligible autoplay queues. It decodes the current file and one
successor, then adopts the scheduled source on matching preload ID.
Seeking or changing speed reschedules the boundary. An edit cancels the
old successor. The player falls back to streaming when the file size is
unknown or above 32 MiB, duration exceeds ten minutes, audio has more
than two channels, or separate tracks are supplied. Duration and channel
count may only be known after decoding.

The [audio transition probe](../tools/sender/README.md#measure-browser-audio-transitions)
initially measured 16 ms of silence between PCM WAVs and 21.33 ms
between WAV and FLAC in headless Chrome. With scheduled playback both
receiver paths passed both transitions with zero silent frames and
336,000 signal frames per seven-second track at 48 kHz. Two-second
tracks also played continuously in Chrome. This measures the stream
feeding the media element, before device output.

In one run alongside Kodi and Rust tests, Chrome preserved both boundaries
but the meter counted 335,776 of 336,000 frames on the final FLAC track.
Both isolated reruns passed the full frame count. Whether the shortfall was
in playback or capture is unresolved. Keep the final-track assertion enabled.

Kodi uses its native music playlist for unclipped buffered audio when the
playlist is empty. The receiver supplies one upcoming item, then promotes
the same token on the next AV start. The add-on leaves user-edited
playlists alone. [PAPlayer](https://github.com/xbmc/xbmc/blob/Omega/xbmc/cores/paplayer/PAPlayer.cpp)
schedules preparation five seconds before the end. At five seconds or
less we keep separate loads because the short fixture lost 24,000 frames
with playlist playback. Tracks with duplicate URLs also use ordinary loads.

With [the isolated Kodi fixture](../tools/sender/README.md#measure-kodi-audio-transitions)
on Linux Kodi 21.2, both receiver paths passed seven-second WAV to WAV and
WAV to FLAC transitions with all 336,000 frames and zero intervening
silent samples at 48 kHz. The two-second fallback preserved the samples
with 300 ms between items. On Kodi 22 RC2 the seven-second queue passed
on repeat, though one run counted 335,762 frames in the first clip.
The cause of the short count remains unresolved. These measurements
cover only the virtual sink.

### Ad breaks

The runtime combines the receiver's static command mask with the active
break's skip eligibility. This matters when an app starts with basic media
commands and a clip becomes skippable later. The headless
`test controls --live-receiver` scenario exercises Google's downloaded
Default Media Receiver page. It checks rejection before the threshold,
availability during the clip and removal of the flag after the skip.

The shared media protocol now carries breaks, clips and VMAP descriptors.
For **expanded embedded** breaks, the decoder clock includes the ad time.
The host locates the active clip from the break position and clip durations,
reports both elapsed times, and enables SKIP_AD only after the current clip's
threshold. A skip seeks to the end of that clip. The sender controls fixture
checks rejection before eligibility and outside the break, the skip reply,
and resumed playback on Chrome and Kodi.

For **unexpanded embedded** breaks the host freezes content time at the
break position and subtracts the ad intervals from the reported duration.
Physical player clocks still advance. The controls fixture starts at a
mid-roll after a pre-roll, skips between two clips and checks that playback
resumes at the insertion point. It also checks absolute and relative seeks
across the break. Receiver JS can read both clocks and the watched flag.

Downloaded apps can construct breaks and clips, query the
[BreakManager](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.breaks.BreakManager),
add and remove expanded embedded breaks, and receive break and clip boundary
events. The two-sender load fixture inserts a break from JS, seeks into it,
checks the clip clock and removes it. Repeated status queries must not replay
the events.

On a seek across multiple embedded breaks, the host selects the unwatched
break nearest the destination. After its final clip finishes or is skipped,
the host seeks to the original destination. Re-entering a watched break
during normal playback seeks past it. The controls fixture covers the skip
and replay paths with real players. The Cast media tests also exercise
natural completion, a backward seek and replacement of a pending seek.

Downloaded receivers can use `setBreakSeekInterceptor` for embedded breaks.
The ordered list travels separately from sender JSON. The `test ads` fixture
checks explicit replay, skipping every crossed break, playing multiple breaks
and changing the final destination. It uses two senders and has passed on
Chrome and Kodi. The host resolves selected IDs against the current schedule.
The headless fixture also tests promise-based selection from both sender
seeks and PlayerManager.seek. A rejected selection emits
BREAK_SEEK_INTERCEPTOR_ERROR (902) and seeks to the original destination
without selecting a break. A rejected clip callback emits a recoverable
BREAK_CLIP_LOADING_ERROR (901) and continues to the next clip. Returning
null deliberately omits the clip without an error.
Editing individual clip definitions through the seek callback is still pending.

For manual client stitching, vibecast keeps the programme and its proxy
routes while the selected player loads separate HTTP(S) ad files. Clip
reports use a fresh load ID, preserving the sender's media session. The
content clock stays at the insertion point until the programme is reloaded
at its resume position. The `test stitched` sender fixture covers pre-roll,
a seek across a mid-roll, post-roll and two senders. With a real player it
also tries a missing clip followed by a two-second clip that ends naturally.
This approach reloads the main stream and does not guarantee seamless splices.

When a single player update crosses several client-stitched breaks, the
host plays them in programme order, including any crossed by the final
update before a post-roll. Even long ads at nearby positions play serially
because each pauses the programme clock. The simulated sender checks breaks
at 10 and 12 seconds with eight-second clips. A progress report at 15 seconds
plays both and resumes at 15. A [seek](https://developers.google.com/cast/docs/web_receiver/ad_breaks)
to that same point selects only the closest break unless the receiver
overrides the selection.

Downloaded receivers can resolve opaque IDs with an asynchronous
`setBreakClipLoadInterceptor`. The receiver can omit a clip, replace it or
return multiple clips. A rejected callback skips that clip. Resolved media
stays private to playback. The `test stitched --dynamic` fixture checks this
with two senders, including preparation of the next break and the ordering
of clip loading and playback events. It has passed on Chrome and Kodi.

Client-stitched breaks skip watched items by default. Receivers can enable
replay with `setPlayWatchedBreak(true)` and inspect the setting with
`getPlayWatchedBreak()`. An explicit seek can cross a watched break again.
When playback resumes, reports before the requested start position do not
count as another crossing. The dynamic fixture verifies a watched pre-roll,
a backward seek with replay enabled, then a forward seek with replay disabled.

The host loads VMAP at media resolution, giving manually supplied breaks
priority. It resolves VAST when entering a client-stitched break. Both take
inline XML or HTTP(S) ad tags. Supported schedules include start, end,
clock offsets and percentages. For a finite programme, the host expands
[VMAP `repeatAfter`](https://github.com/InteractiveAdvertisingBureau/vmap/blob/master/xsd/vmap.xsd)
intervals before the end of content. If the duration is unknown, the first
positive finite programme duration from the player fixes percentages and
repeats. Ad clip reports cannot set that duration. Each occurrence has
independent watched state and resolves its original ad source on entry.
Explicit breaks take precedence over coincident repeats. The limit is
64 breaks per VMAP schedule. An unbounded live stream still needs explicit
clock positions.

The resolver orders [VAST ad pods](https://iabtechlab.com/wp-content/uploads/2022/09/VAST_4.3.pdf#page=38)
by sequence number across inline ads and wrappers. Standalone ads are
reserved for substitutions when a pod entry fails during resolution or
playback. Each substitute is used at most once. For an empty wrapper
response, the wrapper must opt into substitution with `fallbackOnNoAd`.
Its response can supply a pod with `allowMultipleAds`,
and `followAdditionalWrappers` controls further requests. Each resulting
clip inherits tracking from its own wrapper chain. Each resolution job
allows eight seconds, 64 documents and 64 generated clips. Each chain
allows five wrappers.

Within each ad, [linear creatives](https://iabtechlab.com/wp-content/uploads/2022/09/VAST_4.3.pdf#page=47)
with positive sequence numbers play in numeric order. The resolver selects
the first supported creative at each position and skips unsupported positions.
Without a sequence it selects one playable alternative. Each clip has its own
duration, identifiers and tracking. Sequenced wrapper events apply to the
matching creative. The first creative that actually plays reports the ad
impression once per break playback.

After all candidate renditions fail to open, the receiver reports the failed
creative and asks the worker to resolve an unused standalone ad. A nested
pod tries its own reserves before its parent's. The worker keeps up to
1 MiB of unused standalone XML per resolution job and only fetches reserve
wrappers on demand. A break selection can introduce up to 64 replacement
clips. The substitute takes the failed clip's position with a fresh public
ID. The rest of the pod keeps its order and the Cast session stays active.
With no usable reserve, playback continues with the next clip or programme.

The resolver filters declared codecs and dimensions before ranking candidates
by resolution and bitrate. It uses the same [codec matcher](../crates/vibecast-sdk/src/codec.rs)
as `canDisplayType` and media element probes. Receiver probes include configured
device overrides. Playback selection uses the registered player's capabilities.
Without explicit limits, the policy for outputs below 3840×2160 excludes
AVC level 5.1 and HEVC level 5 or higher even when dimensions are absent.
HEVC Main and Main 10 refinements constrain profile compatibility. Audio
identifiers distinguish AAC-LC, HE-AAC, MPEG-2 AAC, MP3, AC-3 and E-AC-3.
Players may register independent decoder ceilings using the optional
integers in `capabilities`. Use the values encoded in the bitstream.

| Registration field | Example | Level |
| --- | --- | --- |
| `maxAvcLevelIdc` | 41 | 4.1 |
| `maxHevcLevelIdc` | 153 | 5.1 |
| `maxVp9Level` | 41 | 4.1 |
| `maxAv1LevelIdx` | 9 | 4.1 |

See Google's [codec examples](https://developers.google.com/cast/docs/media),
the [VP9 level table](https://www.webmproject.org/vp9/mp4/) and the
[AV1 codec specification](https://aomediacodec.github.io/av1-isobmff/#codecsparam).
VP9 level zero is undefined. AV1 index zero means level 2.0. Vibecast
conservatively rejects AV1 index 31 (maximum parameters) when a lower
decoder ceiling is explicit. With no ceiling, VP9 and AV1 have no
screen-based level restriction. Each explicit AVC or HEVC ceiling
supersedes the corresponding size heuristic. Resolution checks still apply.
Bare codec names carry no level information.

The browser uses [MediaSource.isTypeSupported](https://developer.mozilla.org/en-US/docs/Web/API/MediaSource/isTypeSupported_static)
for AVC High, HEVC Main and Main 10, VP9 profile 0 and AV1 Main. It reports a ceiling only if the
probe accepts lower levels and consistently rejects higher ones. If the
browser accepts every probe, reports inconsistent answers or has different
limits for the two supported HEVC profiles, that ceiling stays unset.
A positive probe does not establish smooth playback or hardware decoding.
The [Kodi add-on](../kodi/service.vibecast/README.md) offers optional
per-codec level settings. It leaves limits unspecified by default because
screen size and the codec of a playing file do not identify decoder limits.

For MP4 MSE, the parser also checks explicit ceilings in the actual `avcC`,
`hvcC`, `vpcC` and `av1C` records, including when a receiver creates a SourceBuffer without
a codec string. The FFmpeg integration test checks the exact boundary,
rejection above it, and decoded frame equality after DASH packaging for
`avc1`, `avc3`, `hvc1`, `hev1`, `vp09` and `av01`. For WebM, the runtime checks
a fully qualified VP9 codec string before passing the codec family to the
WebM reader. It does not derive an undeclared VP9 level from frame data.

If a rendition fails to open, the host tries up to seven alternatives
with fresh load IDs before advancing to the next ad.
If a candidate has a fallback, an end report at zero before half the
declared duration has elapsed is treated as a failed open. This heuristic
depends on accurate duration metadata. The sender sees generated IDs,
titles, durations and skip thresholds.
The generated media URL stays private. The original two-sender `test vast`
fixture passed on Chrome and Kodi. The headless version also checks that
a 20% offset on a 60-second programme plays at 12 seconds and repeats
at 36 seconds, with a different generated clip ID each time.

The host collects impressions and linear tracking URLs from inline ads
and wrappers. Start, quartile, skip, completion and [VAST progress
offsets](https://iabtechlab.com/wp-content/uploads/2022/09/VAST_4.3.pdf#page=70)
fire once per registration per playback. Offsets can use a clock with
fractional seconds or a percentage of the selected creative's duration.
Sparse player reports trigger all crossed thresholds. A skip leaves
future thresholds unreported. Pause and resume repeat on confirmed
transitions between playing and paused. Buffering and duplicate reports
do not count. Player reports cannot distinguish a user pause from an
automatic pause.

Tracking is best effort and runs outside the hub. Downloaded receivers
can inspect creative IDs with `getCreativeInfoByClipId` and rewrite or
suppress requests with an asynchronous `setVastTrackingInterceptor`.
The two-sender fixture checks local HTTP requests for a paused, resumed
and skipped pre-roll and a naturally completed mid-roll. It also checks
that tracking URLs stay out of status.

The host expands [`[ADPLAYHEAD]`](https://iabtechlab.com/wp-content/uploads/2019/04/VAST_4.2_final_23April2019.pdf#page=101)
from the latest confirmed creative position before tracking interception.
Completion uses the creative duration. Ad tag and tracking requests expand
[`[TIMESTAMP]` and `[CACHEBUSTING]`](https://iabtechlab.com/wp-content/uploads/2019/04/VAST_4.2_final_23April2019.pdf#page=86)
at dispatch using UTC and a random eight-digit number.
[`[CONTENTPLAYHEAD]`](https://iabtechlab.com/wp-content/uploads/2019/04/VAST_4.2_final_23April2019.pdf#page=87)
uses the programme start position for the initial VMAP request and the
break's insertion point for VAST tags, wrapper requests and tracking.
A post-roll uses the reported programme end. The simulated sender verifies
that a seek to 47 seconds resolves a replacement wrapper and an error beacon
at the 45-second insertion point. Repeated mid-rolls report their own
programme positions alongside the ad clock.

[VAST error URLs](https://iabtechlab.com/wp-content/uploads/2022/09/VAST_4.3.pdf#page=30)
use the same receiver tracking interceptor and HTTP delivery. The host
expands `[ERRORCODE]` for XML and required field failures (100, 101),
wrapper failures, timeouts and depth limits (300–302), empty responses
(303), unsupported media (403) and terminal player failures (405).
The player bridge cannot reliably distinguish a missing file from a
decoder failure. No player diagnostic is forwarded. The host keeps up to
32 error URLs per chain and queues up to 32 resolution errors per break
resolution. A root error URL applies to an empty response. An inline
error reaches its own URLs and the wrappers that led to it. A successful
rendition retry suppresses a terminal playback error. The simulated
sender tests exercise both empty and failed ads and check programme
resumption, URL privacy and duplicate player reports.

The runtime reports recoverable [CAF errors](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.events#.DetailedErrorCode)
independently of beacon delivery. A VAST request that yields no playable
creative emits BREAK_CLIP_LOADING_ERROR, even without an error URL. An
individual clip that exhausts its renditions emits MEDIA_UNKNOWN before a
reserve ad or programme resumes. These mappings are Vibecast policy.
No error object or player diagnostic crosses into the app. A successful
rendition retry or a wrapper fallback inside a playable VAST response
produces no extra receiver error.

Remaining [ad support](https://developers.google.com/cast/docs/web_receiver/ad_breaks):

- Add more tracking macros.

### Tracks and live media

[Track selection](https://developers.google.com/cast/docs/web_receiver/tracks)
uses the shared [media controls](../cast/cast-media/src/controls.rs).
`EDIT_AUDIO_TRACKS` selects audio by language or ID and preserves captions.
For [`EDIT_TRACKS_INFO`](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.messages.EditTracksInfoRequestData),
language takes precedence over explicit IDs, which take precedence over the
captions toggle. A language or toggle edit preserves audio. Re-enabling
captions restores the previous text track if available, otherwise the first
text track. Selection history resets when a new queue item starts.
Downloaded receivers have the seven audio and eleven text manager methods.
They can inspect available tracks, select a single track of each kind, apply
styles and add HTTP(S) caption files through the active media relay. Updates
target one media session and queue item. Invalid selections reject the batch.

The [Cast audio track API](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.AudioTracksManager)
uses RFC 5646 tags. Vibecast applies the same preference to sender edits,
receiver track managers and forced subtitles. Exact tags match first,
ignoring case. If one tag omits a trailing region (two letters or three
digits), it can match the other, such as `sv` and `sv-SE`. Ties follow
manifest order. This fallback is a Vibecast choice. Explicitly different
regions or scripts stay distinct.

Shaka and Kodi report forced manifest subtitles using the `forced-subtitle`
role. The shared session selects the first matching forced track for the
active audio language when that language is known.
Regular captions take priority. Forced tracks stay out of sender and receiver
selection lists. The simulated `test controls` checks both senders and the
player command sequence through language changes and caption toggles.

The `test tracks` receiver adds a WebVTT track after load. The Chrome probe
checks that the expected cue is active and showing. The Kodi probe checks
the current subtitle and enabled flag through the player's JSON-RPC API.
Both observe a second sender hiding captions. The DASH tests also check that
the origin serves both audio streams. These checks do not compare rendered
pixels or verify style fidelity. Further work includes role selection,
persisted preferences, TTML, Kodi style
support and changes across periods.

- [Live playback](https://developers.google.com/cast/docs/web_receiver/live)
  distinguishes omitted time (join live) from explicit zero on initial LOAD,
  queue jumps and automatic advance. A jump overriding the requested start
  discards the prepared successor and resolves it with the new time.
  `test live` exercises a simulated moving window with two senders, resuming
  at the earliest available point after a pause expires. It checks bounds,
  non-seekable windows, replay after live end, receiver events and absolute
  conversions using a supplied Unix start time. Raw and media ranges coincide
  for streams without offsets.
  The Chrome and Kodi variants advance a 60-second HLS window by eight
  seconds during pause. They verify playback resumes inside the new window
  and seeks to zero clamp to its start. The Kodi test also observes a new
  request for the earliest available segment. The receiver translates seeks
  and reports between presentation seconds and the player's clock.

  Both players also exercise a 36-second local HLS EVENT playlist.
  They check that the default start is in the latter part of the stream
  (players choose their own live delay), explicit zero plays near the start,
  and a paused player can resume and finish after ENDLIST. When the player
  supplies no range, the proxy infers one from complete segments of a direct
  EVENT playlist or a primary variant under one master. The fixture loads
  both forms and offers two video resolutions. Alternate rendition and
  I-frame playlists cannot end the event. For sliding playlists the proxy
  tracks expired segment durations across consecutive snapshots of one
  rendition. A missing interval or a variant switch invalidates this fallback
  until the next load. Sequence numbers alone cannot synchronize two
  renditions ([RFC 8216 section 6.3.2](https://www.rfc-editor.org/rfc/rfc8216#section-6.3.2)).
  Delta updates, mid-event variant switching and arbitrary nonzero initial
  seeks on Kodi sliding streams need further work.
  Kodi position reports near EOF vary, so these checks require the final
  segment request and FINISHED but do not assert frame-accurate playback.
  Chrome can keep an infinite media duration after the playlist becomes
  static. The player infers completion only for a fully buffered, ended event
  stalled within 200 ms of its end for at least two seconds.
  Program metadata, absolute origins derived from manifests and live-to-live
  transitions on physical players need more work.
  Google warns that the Live and Ad Breaks APIs are unsupported together.
  Evaluate that combination separately.

## Media engines and highest sustainable quality

### Distinguish two delivery paths

1. **The app resolves a URL.** Keep progressive media, DASH and HLS on the
   shared playback path. The app can use CAF callbacks even if the player
   uses its own adaptive streaming engine. MSE inside the receiver is
   unnecessary for this path.
2. **The app feeds bytes to a media element.** A script may fetch, choose and
   append segments itself. A playable URL may never exist. Supporting this
   requires both a browser API in JS and a way to deliver the resulting
   streams to the registered player.

[Browser emulation](../crates/vibecast-runtime/src/browser.js) provides a
partial DOM, timers, storage and binary networking. The
[XHR reader](../crates/vibecast-runtime/src/worker/xhr.rs) delivers binary
chunks of at most 64 KiB outside JSON. The queue reuses the network
buffer for chunks up to that size. Larger chunks are copied into separate
parts so a queued tail cannot retain the entire response. QuickJS still
receives its own copy. The ownership test verifies buffer reuse, but no
user-visible performance gain has been measured. Binary responses (including fetch)
are capped at 16 MiB, streaming text XHR at 2 MiB and POST bodies at 256 KiB.
The worker has an 8-second execution budget and a 64 MiB JS heap. Four
seconds at 20 Mb/s is about 10 MB. Concurrent requests and copies share the
heap. Ordinary native stream relay is independent of these limits.

Window and worker scripts can call
[`crypto.getRandomValues`](https://www.w3.org/TR/webcrypto/#Crypto-method-getRandomValues)
on integer typed arrays up to 65,536 bytes. The Rust host uses the
operating system random source through `getrandom` and fills only the
selected byte range.

In secure contexts `crypto.subtle` supports non-extractable raw
[AES-CTR](https://www.w3.org/TR/webcrypto/#aes-ctr) keys with encrypt and
decrypt usages. AWS-LC handles 128-, 192- and 256-bit keys. The caller
supplies a 16-byte counter and a counter length of 1–128 bits. The host
limits each input to 16 MiB and rejects operations that would reuse a
counter block within that input. Scripts remain responsible for choosing
distinct counters across calls. Web Crypto has no access to MediaKeys,
CDM sessions or license responses held by the player. Other algorithms
and key export are unsupported.

`test load` requires single-range binary fetch and XHR before playback.
In windows and dedicated workers, fetch resolves at headers. The bundled
[Web Streams polyfill](../crates/vibecast-runtime/vendor/web-streams-polyfill/README.md)
provides byte readers, BYOB reads, asynchronous iteration and tee for clones.
The transport continues downloading up to the response limit even when
the script pauses reading. Cancelling the last reader aborts the transfer.
A test server sends one byte and waits for the client to close the socket,
covering both reader cancellation and signal abort during a pending read.
Runtime tests also cover a 3 MB binary response, sliced views, Blob uploads,
response consumption, clones, cross-origin range reads and preflight.
Fetch and asynchronous XHR follow HTTP redirects, including relative
locations. Each hop rechecks cookies, CORS and preflight. Cross-origin
chains follow the [Fetch redirect rules](https://fetch.spec.whatwg.org/#http-redirect-fetch)
for request origin and method changes. HTTPS downgrades and embedded
credentials are rejected. The limits are 20 redirects, 65 seconds for
the transfer and 32 requests per initiating event including preflights.
Fetch also supports `redirect: "error"` and opaque manual redirects.
The resulting URL is available as `Response.url` or `XMLHttpRequest.responseURL`.
Script and license downloads retain separate redirect policies.

Each receiver can track 64 pending reads including cache readers. At most
32 can reserve network access and eight can transfer at once. Aborting a
fetch cancels its queued or active XHR. Tests cancel a
burst of twelve requests, complete a second burst, expire a slow XHR,
abort during binary progress and reuse the
same object without completing it with bytes from an earlier request.

Finite audio and video Blobs can play through CAF or a media element.
Each worker owns up to 1,024 object URLs. Revocation prevents new reads.
Loads and preloads retain their bytes independently, with a combined 16 MiB
binary transfer budget per worker turn. The bridge serves an opaque URL
for each load with HEAD and single byte ranges. `test blob` verifies
seeking after revocation on Chrome and Kodi. The simulated player also
checks range responses and route expiration after STOP. This path requires
the entire file in memory and does not provide MediaSource.

The [WPT runner](../tools/wpt/README.md) runs upstream Media Source tests
against the receiver runtime. Run `python3 tools/wpt/mse.py` from the
repository root to see failures and incomplete pages. DASH playback
tests use decoded frame timestamps from FFprobe by default. With FFmpeg
available, the headless test player also supplies decoded pixels and audio
spectra to the WPT frame checks before and after audio reappend. Pass
`--no-decode` for startup checks without FFprobe.

The experimental [MediaSource implementation](../crates/vibecast-runtime/src/mse.js)
accepts clear AVC (`avc1`, `avc3`), single-layer HEVC (`hvc1`, `hev1`),
AV1 (`av01`), VP8, VP9, Opus and AAC-LC fMP4 in separate buffers or one multiplexed
video buffer. The MP4 parser checks the actual sample entry and dimensions
of each video initialization against the configured decoder capabilities.
The DASH codec string comes from that initialization. Players that report `hevc`
can narrow it with `hevc-main` and/or `hevc-main10`. The browser adapter
probes both profiles. With neither refinement, the family token keeps its
previous behavior. With either refinement, CAF, `canPlayType` and MSE use
the profile ID and compatibility flags. The MP4 parser also checks the
bit depth and 4:2:0 chroma format in every HEVC decoder configuration,
including a bare `video/mp4` buffer or a rendition change.

For AV1, DASH includes the profile, level, tier and bit depth from `av1C`.
An `nclx` box supplies the optional color fields in the
[AV1 codec string](https://aomediacodec.github.io/av1-isobmff/#codecsparam).
Without that box the manifest uses the short form and the decoder still
receives the original sequence header. The `av1` capability is a family
flag and does not specify supported bit depths.

Additional player capabilities enable FLAC (`flac`), explicitly
signaled HE-AAC (`heaac`) and MPEG-2 AAC-LC (`aac-mpeg2`) in MP4.
The browser player probes these formats individually.

For clear AC-3 and E-AC-3 in fragmented MP4, the browser independently
probes `ac-3` and `ec-3` and reports `ac3` and `eac3` respectively.
MSE also accepts the aliases `mp4a.A5` and `mp4a.A6`. The initialization
segment must match a supported sample entry even after a codec change.
Generated DASH uses the sample entry name and derives the MPEG speaker
layout from the codec configuration. When no exact layout is known,
including E-AC-3 with dependent substreams, the manifest omits that
descriptor. The decoder still receives the original configuration.

For clear IAMF audio, the player reports complete
[IAMF codec strings](https://aomediacodec.github.io/iamf/#codecsparameter)
in `audioCodecs`, for example `iamf.000.000.opus`. The two profile
numbers and the inner codec must match. Generic Opus support alone does
not enable IAMF. The browser probes matching primary and additional
profiles 000, 001 and 002. The MP4 engine reads the sequence header and
a single codec configuration from `iacb` and preserves the original
descriptor bytes and compressed samples. Rendering and mix selection
belong to the player. The pinned WPT covers stereo Opus. The AAC-LC,
FLAC and PCM identifiers have no playback coverage yet.

Without a codecs parameter, `audio/mp4` uses AAC-LC and
`video/mp4` accepts any supported MP4 video codec with optional AAC
according to player capabilities.
On an AVC/AAC player the latter reserves both track slots. Once the first
initialization establishes a video-only track, `changeType()` can switch
between bare `video/mp4` and `video/webm` on that timeline. Use explicit
codecs when adding separate video and audio buffers.
For [MPEG audio byte streams](https://www.w3.org/TR/mse-byte-stream-format-mpeg-audio/),
`audio/aac` accepts AAC-LC in ADTS with one access unit per frame, sample
rates up to 48 kHz and no codecs parameter. Symphonia maps configuration
indices 1 through 7 to channel counts. Index zero needs an in-band program
configuration and is unsupported. For AAC-LC the
[DASH channel descriptor](https://dashif.org/identifiers/audio_source_metadata/)
uses the configuration index, so 7.1 has value 7 and eight MP4 channels.
The FFmpeg test compares decoded samples for all seven layouts. It does
not measure player downmixing or speaker output. The receiver generates
timestamps in sequence mode, skips ID3 and Icecast metadata and uses the
same fMP4 DASH output. On players advertising MP3, `audio/mpeg` accepts
Layer III with generated timestamps and variable bitrates. Symphonia
identifies packet sizes and sample clocks. DASH carries the compressed
packets in MP4 with `mp4a.6B` or `mp4a.69`. Layer I, Layer II and free-format
bitrates remain unsupported. Xing metadata does not advance the timeline.
Encoder priming and padding remain in the MP3 audio sample count.

Windows and dedicated workers support a subset of the tentative
[MSE for WebCodecs proposal](https://github.com/wolenetz/mse-for-webcodecs/blob/main/explainer.md).
A decoder configuration passed to `addSourceBuffer` or `changeType` selects
`appendEncodedChunks`. Profile 0 VP9 (`vp09.00.LL.08`) and raw 48 kHz
mono or stereo Opus use the same fragmented MP4 and DASH pipeline as
container appends. Supply nonnegative timestamps and positive durations
in microseconds, in decode order without presentation reordering.
The runtime reads VP9 dimensions and checks Opus timing when the headers
are clear. [CENC chunks](../EME.md#encrypted-webcodecs-chunks) with opaque
VP9 headers require coded dimensions in the decoder configuration.
An [Opus decoder description](https://www.w3.org/TR/webcodecs-opus-codec-registration/)
can supply an OpusHead identification header for up to eight channels.
The runtime snapshots the supplied buffer or view when selecting the
configuration. The 48 kHz packet clock includes priming. MP4 applies
pre-skip once and retains the output gain and channel map. The first
packet at time zero must extend past the pre-skip. Encoded chunks carry
no WebM end padding. VP9 descriptions and the general WebCodecs decoder
API are unsupported.

WebM accepts VP8 or VP9 video with Vorbis or Opus. Both WebM and MP4 accept
[Opus channel mapping families 0 and 1](https://www.rfc-editor.org/rfc/rfc7845.html#section-5.1.1).
Family 0 covers mono and stereo. Family 1 supports one to eight output
channels. The WebM remuxer carries the actual stream counts, coupled
stream count and output map into the [MP4 dOps box](https://opus-codec.org/docs/opus_in_isobmff.html).
The player handles decoding and speaker routing. A multiplexed
SourceBuffer requires an explicit codec pair, for example
`video/webm; codecs="vp9,opus"`. Either order works. Following the
[WebM byte stream format](https://www.w3.org/TR/mse-byte-stream-format-webm/#webm-media-segments),
each multiplexed cluster must contain both tracks in timestamp order.
The tracks must use the same time base. Both updates share one timestamp
offset and commit together. Single-track audio uses `audio/webm` or an explicit
audio codec on `video/webm`. The 48 kHz Opus sample
clock accounts for encoder delay and positive final packet discard padding.
A new Opus clip with encoder delay starts a fresh DASH period so that
the decoder can apply its own pre-skip at the clip boundary.
The MPD bounds playback. Decoding the raw MP4 without the presentation
end can expose trailing padding from the last compressed packet.
Use explicit codecs for `isTypeSupported()`. When adding a single-track
buffer or calling `changeType()` on one, the codec can be omitted. The receiver checks each initialization against the
player's supported codecs, including during implicit switches. It uses
[Symphonia](../crates/vibecast-mse/src/webm.rs) to demux clear media.
DASH carries Vorbis in single-track WebM and other codecs in fMP4.
The Vorbis path preserves codec delay and trailing discard padding and
uses Symphonia to measure the final packet overlap. It accepts track IDs
1 through 126 and clusters spanning up to 32767 ticks.
This path requires sized clusters, initialization metadata up to 1 MiB,
increasing timestamps, a time base with numerator one and profile 0 for VP9.
The [MP4 demultiplexer](../crates/vibecast-mse/src/mux.rs)
splits a shared payload into independent DASH tracks. Both single-track
and multiplexed buffers accept [one or more media-data boxes per fragment](https://www.w3.org/TR/mse-byte-stream-format-isobmff/#media-segments).
The first run of each track needs an explicit moof-relative offset. When
a fragment has multiple tracks, each track must set default-base-is-moof.
Runs can arrive out of decode order, but must fit inside individual mdat
payloads without overlapping. The parser waits for all referenced samples
before publishing any track. DASH segments pack the runs in decode order.

Each attached media element owns its presentation. A receiver has one
active playback target and can keep up to 64 sources attached. They share
a quota of 64 SourceBuffer objects. For example, 32 sources with separate
audio and video buffers use all the slots. Removing a buffer frees its
slot immediately. Detach unused sources by clearing the
element's src. Revoking the object URL alone leaves its attachment intact.
A new attachment using a revoked URL or an already attached source
reports `NETWORK_NO_SOURCE` and `MEDIA_ERR_SRC_NOT_SUPPORTED` on the
requesting element. The original element can continue playback.

Each generated DASH source supplies its opaque attachment ID to the hub.
The hub snapshots it for playback and seek callbacks before the receiver
processes them. Seek refills retain the ID across proxy replacement. The
runtime uses that ID to route reports to the original element, including
when another load is pending. A late report from a detached source cannot
advance or finish the replacement. The ID stays internal to the app session.
The player still uses the existing load ID and the sender sees the public
content ID.

`sourceBuffers` lists all attached buffers. In the window, an initialization
segment populates `audioTracks` and `videoTracks` on the source buffer and
the media element. Both lists reference the same track objects. The
`addtrack` and `removetrack` events carry the affected object in
`TrackEvent.track`. Selection changes fire ordinary `change` events.
The runtime uses the MP4 language and prefixes each track ID with its kind because
separate files can reuse IDs. Once all buffers have initialized, the
element enters `HAVE_METADATA` and queues `loadedmetadata`.

[ManagedMediaSource](../crates/vibecast-runtime/src/managed_mse.js) shares
the same parser, DASH presentation and eviction budget. Managed buffers
report added and removed ranges through `bufferedchange` after appends,
removals, eviction and end-of-stream changes. The fetch policy requests
data on attachment, stops with ten continuous seconds ahead and resumes
below five seconds. A sealed presentation with a continuous tail to its
end also stops requesting data. Detachment clears streaming before
`sourceclose`. These thresholds are receiver policy. They do not measure
the downstream player's decoder buffer. Same-window `postMessage` supports
origin checks, asynchronous delivery and ArrayBuffer transfer. It snapshots
plain records, arrays, maps, sets, dates, regular expressions and binary
views. Message ports and full structured cloning of platform objects
remain unsupported. In both windows and dedicated workers, appending a
detached buffer, typed array or DataView runs a zero-byte MSE update.
Following the [Web IDL buffer source rules](https://webidl.spec.whatwg.org/#es-buffer-source-types),
`appendBuffer()` rejects shared and resizable buffers and views over them
before changing the SourceBuffer state. The runtime regression test uses
QuickJS shared buffers directly. The upstream shared-buffer page still
requires WebAssembly.Memory, which this runtime does not implement.

Each document can reuse fresh same-origin script responses across its
window and workers. The private cache holds at most 32 entries and 4 MiB
of URLs and source text. HTTP freshness follows
[http-cache-semantics](https://docs.rs/http-cache-semantics/latest/http_cache_semantics/struct.CachePolicy.html).
Responses with `Vary` or `Set-Cookie` bypass storage. Stale scripts are
downloaded again. Each `importScripts()` call evaluates the source even
on a cache hit.

Binary fetch and XHR share a separate per-document media cache with the
same freshness policy, 32-entry limit and 4 MiB budget. Only complete,
same-origin MP4, WebM, MP3 and AAC responses with a known length up to
512 KiB qualify. The receiver streams the first download immediately and
stores it after successful completion. Concurrent readers of the same URL
can wait up to 250 ms for that entry before checking the cache again.
They recheck cookies and freshness independently. A miss still needs a
network reservation and counts against the request budget. Cancelling one
reader leaves the others running. A test exercises 48 simultaneous reads
of one fresh clip with a single download. A hit returns fresh JS buffers
without charging another network request. Range requests, custom headers,
cookies, redirects and `cache: "no-store"` bypass reuse. A successful POST
invalidates cached media at its URL. Manifest and license proxy requests
stay outside this cache.

Classic same-origin workers have separate QuickJS globals.
They run cooperatively on the receiver thread and share the session's
memory, network and execution limits. The scheduler creates a fresh realm
on demand between JavaScript turns and launches at most one worker per
turn. Pages that never use workers allocate no worker realms.

A document may have up to 32 pending or running workers. Closing or
terminating a worker frees its slot. A separate limit of 64 script starts
bounds the number of realms retained for native callback safety. The shared
64 MiB heap may fill sooner. Cancellation before startup and script fetch
failures do not count as script starts. Once a script runs, its realm is
never reassigned.

Messages sent before startup snapshot data and detach transferred buffers
immediately. The receiver builds the message with the worker's prototypes
when its realm is available. Worker `close()` preserves messages already
posted to the window. Parent `terminate()` cancels pending delivery.

Dedicated and shared workers can start from an HTTP(S) script or a
JavaScript Blob URL created by the window. Revoking the URL after calling
`new Worker(url)` leaves the new worker's script available. Each worker
supports same-origin `importScripts`,
timers, messaging, XHR and fetch. Module and nested workers remain
unsupported.

Shared workers with matching script URLs and names share a realm within
one receiver document. Each connection gets a separate port. Assigning
`onmessage` or calling `start()` releases queued messages. The runtime
does not transfer ports or share workers across receiver sessions.

Secure documents can register classic service workers for messaging.
The runtime checks the script origin, directory scope and JavaScript MIME
type. It dispatches install and activate events, waits for `waitUntil`
promises and keeps the previous worker if installation fails. The
registration ends on unregister or document teardown. Persistent
registrations, network interception, CacheStorage, background events
and broader scopes via Service-Worker-Allowed remain unsupported.

The [MSE transfer rules](https://www.w3.org/TR/media-source-2/#mediasourcehandle)
restrict media handles to the window and dedicated workers in its agent
cluster. Sending a handle to a shared or service worker detaches it at the
sender and delivers `messageerror` to the recipient. Neither worker type
exposes MediaSource or receives a reference to the presentation.

A dedicated worker can construct a MediaSource or ManagedMediaSource,
transfer its handle to the window and append media for a player using
the same DASH presentation as a window-created source. The window sets
`video.srcObject` to the handle. Only one attachment can start. Assignment
permanently prevents further transfers, including after detachment.
Worker-created object URLs cannot attach to a window. The window owns
the media element's audio and video tracks. For a worker-created source,
each track's `sourceBuffer` is null. The window queues selection changes
for the worker in order. Detaching a track cancels pending changes.

Receiver scripts can use [addTextTrack](https://html.spec.whatwg.org/multipage/media.html#dom-media-addtexttrack)
and VTTCue for timed metadata. A script-created track has a null
`sourceBuffer`. Cue lists and enter, exit and change events follow
reported playback positions and seeks. This does not parse in-band
subtitle samples, render WebVTT or detect cues skipped between reports.

A multiplexed MP4 SourceBuffer supports one video track and up to eight
audio tracks within the same 64 MiB presentation budget. Audio-only MP4
with multiple tracks needs a codecs list such as `audio/mp4; codecs="opus,opus"`.
The first audio track starts enabled. Alternatives retain their own
samples, languages and DASH URLs. The MPD includes the language of each
enabled audio track when known. Track IDs preserve selection even if a
repeated initialization segment lists the tracks in a different order.
The [SourceBuffer buffered ranges](https://www.w3.org/TR/media-source-2/#dom-sourcebuffer-buffered)
intersect all of its audio and video tracks. At end of stream, each final
range extends to the highest end time before intersection.

`AudioTrack.enabled` and `VideoTrack.selected` control which tracks appear
in the next DASH manifest. A multiplexed buffer stays in
`activeSourceBuffers` while any track is active. Disabling tracks keeps
their stored samples available for reactivation. Removing a buffer cancels
pending updates, detaches its tracks and releases cached bytes. Changes
cannot recall media already fetched by a player. A player that has stopped
refreshing a static manifest may retain its previous selection.

For an infinite duration, `setLiveSeekableRange()` extends the element's
seekable interval to cover both the requested range and any buffered data.
`clearLiveSeekableRange()` restores the range from zero to the buffered
end, or an empty range if nothing is buffered. This affects the receiver
page's `seekable` property. It does not declare the Cast stream live.

A duration assignment before the last coded frame's start throws
`InvalidStateError`. A duration inside that frame rounds up to its end.
The calculation includes every buffered track, even disabled tracks.
Reducing the duration below the playhead starts a seek to the adjusted end.
A seek to the declared end of an open presentation waits for an append
covering the target or for `endOfStream()` to establish the final position.
This preserves the buffered media when audio and video end at different
times. If only one track starts at the old end, the pending seek can land
on the first common frame up to one second later when that track covers
the whole interval. A seek within one microsecond before a range start can land on
that start. Calling `play()` while waiting for an unbuffered seek to refill
keeps its promise pending until playback resumes. Pausing cancels the
pending request with `AbortError`.

`endOfStream()` updates duration to the highest buffered end. A continuous
tail from the playhead can trigger `canplaythrough`. The readiness check
allows up to one second of initial track skew while preserving the actual
buffered timestamps. When only later fragments are available beyond that
allowance, a pending play request waits for data at the playhead or a
seek into buffered media before opening the player.

Network and decode failures expose `MediaError` on
the affected element. Before metadata, either failure reports an
unsupported source and detaches it. After metadata, the source remains
ended and rejects additional appends. A failed parse also signals
`error` and `updateend` on the affected buffer. Removing or replacing
the source stops its player and resets the element's playback position.
The sender harness exercises recovery by attaching a fresh source to
the same audio element after a network error. A terminal player error on
an MSE load after metadata maps to `MEDIA_ERR_DECODE` because the Cast
playback state supplies no more specific cause. An open source fires
`sourceended` before the element's `error` event. A source already ended
by the app only fires the element error.

The [fragment parser](../crates/vibecast-mse/src/lib.rs) uses
[mp4-atom](https://docs.rs/mp4-atom/0.18.0/mp4_atom/) to read sample
timing, defaults and a media edit with an optional leading empty edit.
A standalone empty edit delays the first sample by its movie-clock
duration. A partial box stays pending
across appends. The receiver serves initialization
files and complete fragments at opaque bridge URLs without transcoding.

A repeated initialization segment must keep the track ID. Bitrate
metadata can change. AVC tracks can change resolution, frame rate,
timescale, edit timing and fragment defaults. AAC-LC tracks can change
sample rate, channel configuration, clock and edit timing. A change in an
ADTS header also starts a new configuration within a single append.
`SourceBuffer.changeType()` accepts supported fMP4 types with the same track layout, resets incomplete input
and requires fresh initialization before media. It preserves the append
window, mode and buffered samples.

The [DASH writer](../crates/vibecast-mse/src/dash.rs) uses
[quick-xml](https://docs.rs/quick-xml/0.43.0/quick_xml/) to publish one MPD
with one representation per track in each period. A change of audio or video
configuration or clock starts a new period at the first retained fragment
using it. Simultaneous changes share one boundary. Segment URLs distinguish
configurations so equal tick counts in different time bases still address
distinct fragments.

While the source is open, the MPD only publishes fragment starts before
the shortest active track's buffered end. Otherwise an audio fragment at
19.99 s could appear in a period that a later video switch closes at
15.015 s. Shaka cached that address and repeatedly requested it after
the switch. Fragments crossing the cutoff stay whole. End of stream
releases any remaining tails.

The bridge sets the optional stream flag `receiverBuffered` when the
receiver maintains a playback window. The embedded Shaka player disables
speculative segment prefetch for these streams and restores the default
for other streams. Normal player buffering continues. In two 55-second
traces, repeated segment requests before seek went from 15 of 38 with
prefetch to 0 of 22 without it. These are individual runs with variable
renditions, not a bandwidth benchmark.

The previous initialization file remains available until its last fragment
is removed. Each SegmentTimeline uses absolute track timestamps and
`presentationTimeOffset` maps them to the period. When an AAC frame
straddles a period boundary, only the period containing the frame's start
publishes it. The next period begins audio at the following sample.
Later periods move AAC encoder priming from the initialization edit list
to the DASH timeline and presentation offset so a fresh decoder does not
discard a second packet. At an audio switch inside a video fragment, both
periods reference that fragment for decoding. The period boundaries select
which frames to present. The headless `mse-rate` scenario checks this at
6.016 seconds with a switch from 48 kHz mono to 32 kHz stereo.
The MPD keeps a whole-second availability origin across updates
so converting between track clocks does not introduce
fractional ticks. At end of stream the MPD becomes static. When the last
samples overlap, the [DASH period](https://dashif.org/Guidelines-TimingModel/)
ends at the earliest track end. All sample starts remain inside the period
and every track covers its end. Sample timestamps are unchanged. The MSE
duration and the final buffered intersection still use the longest track end. Apps that supply a manifest URL continue to
use their original format, including HLS.

The [ISO BMFF parser](../crates/vibecast-mse/src/lib.rs) discards standalone
metadata boxes such as trailing random access indexes (`mfra`) between
segments, following the [byte stream format](https://www.w3.org/TR/mse-byte-stream-format-isobmff/).
For clear video with a single run, an explicit zero duration on the last
sample inherits the preceding duration only when all preceding samples
have the same explicit positive duration. This is a compatibility heuristic.
The receiver rewrites the sample table and preserves the compressed bytes.
Audio, irregular runs and interior zero durations still fail validation.

Some decoders read large unsigned MP4 timescales as negative. For clocks
above 2,147,483,647 Hz, the [DASH clock conversion](../crates/vibecast-mse/src/clock.rs)
uses a common integer divisor of the clock and timing fields. This keeps
the original MSE timeline and compressed samples intact. Each DASH URL
identifies the clock used at publication, so a later append can require
finer timing without invalidating earlier URLs. If no exact reduction
exists, the original clock remains and some decoders may reject it.

The [timing engine](../crates/vibecast-mse/src/timing.rs) tracks each
SourceBuffer's `timestampOffset` and coded frame group. In `sequence` mode
it aligns a new group at the previous group's end or an explicit start.
Both tracks of a multiplexed buffer share one offset. The receiver rewrites
decode timestamps and, when needed to keep decode times nonnegative, signed
composition offsets. Output is rounded to each track's timescale. Reported
ranges coalesce gaps shorter than the previous frame. Overlapping appends
replace complete samples and drop dependent frames until the next sync
sample. When a replacement starts inside the last retained video frame,
the receiver shortens its display duration without changing the compressed
sample. A replacement can also discard B pictures presented before a
removed reference picture. Within that fragment the receiver holds the
last decodable picture through the interval that the discarded pictures
covered continuously. It leaves pre-existing holes and explicit removals
alone. The retained pictures keep their presentation timestamps. A brief
freeze can still be visible at the switch.

A multiplexed replacement validates both tracks before publishing
either edit. When a replacement starts inside a clear AAC-LC frame with
a standard configuration index from 1 through 7, the [non-crossfading splice algorithm](https://www.w3.org/TR/media-source-2/#sourcebuffer-audio-splice-frame-algorithm)
replaces the overlapping frame with silence up to the new timestamp.
The MP4 sample duration sets this boundary. The encoded AAC access unit
still decodes to a full frame, so the exact rendered length depends on
player handling of timestamps. The sender test checks a 5.1 splice across
a new DASH period and verifies silence in all six channels. Protected
tracks reject splices requiring clear silence. Other channel layouts and
arbitrary cuts through reordered video remain unsupported.

[Append windows](https://www.w3.org/TR/media-source-2/#sourcebuffer-coded-frame-processing)
filter incoming frames on both buffer types. The receiver drops frames
crossing either boundary and waits for a sync sample after a drop.
`abort()` restores the default window. Clipping assumes one contiguous
run of retained samples per fragment and clear tracks without sample
group metadata at the cut.

`test mse-av1` and `test mse-hevc` change from AVC to 10-bit AV1
and HEVC Main 10 respectively at six seconds.
FFprobe verifies 144 AVC frames and 180 frames in the second codec including their
dimensions and timestamps. The sender seeks to both sides of the switch.
The Rust test `avc_and_hevc_sample_entries_survive_dash_packaging`
compares FFmpeg frame checksums and timestamps before and after packaging
`avc3`, `hvc1` and `hev1` through both MP4 parser paths.

`test mse-switch` changes AVC from 320×180 at 24 fps to 640×360 at 30 fps
at six seconds. The two periods use different MP4 timescales. The sender
checks both resolutions in Chrome and a disposable Kodi instance. For
MSE playback, the receiver reads `videoWidth` and `videoHeight` from the
sample description at the playhead. For direct video URLs, it reads the
current player's dimensions from `AppContext.video_info`. When dimensions
are known at startup, the runtime queues [resize](https://html.spec.whatwg.org/multipage/media.html#dom-video-videowidth)
before `loadedmetadata`. Repeated observations of the same size do not
fire another event. The headless sender replays the first period as a
direct URL and checks event order and dimension reset on source removal.
The sender checks that buffering a future period
does not resize the video early and that a simulated seek across the cut
in either direction selects the right size. FFmpeg verifies the timestamps
and dimensions of all 324 video frames and checks for missing or
duplicated AAC packets across the two periods. The separate `test mse-audio` probe measures rendered audio
at that boundary in a disposable Kodi 22 container using a private null sink.
On the original constant-24-fps fixture, Kodi 22 RC2 with InputStream
Adaptive 22.3.24 showed zero net sample shift at 48 kHz in one isolated
run. Repeats showed a three-sample shift and an inconclusive signal match. A concurrent run with both desktop players
showed a 2.086 s delay. The cause is unresolved. Packet continuity is
verified, but rendered continuity remains unconfirmed.

`test mse-mux` sends both tracks in one fragmented MP4. Chrome and desktop
Kodi play a 12-second input clipped at 11.5 seconds. The simulated player
checks the 0.5–5.51 second window after shifting separate and multiplexed
tracks back two seconds. The retained video starts at the 2-second keyframe
and audio at approximately 0.517 seconds. FFmpeg may skip one AAC frame at decode because the original
initialization segment still signals encoder delay.

`test mse` generates 12 seconds of video and a test tone, splits the first box
header across appends and checks both track durations after encoder
delay. Before playback, the receiver replaces the second video fragment
with the first one shifted forward two seconds. The simulated player checks
packet hashes and timestamps, then removes and restores that fragment.
Once playback starts, the sender replays the first six seconds of
video at the six-second mark using sequence mode. At the same point,
audio switches to a 160 kbps AAC encode. The simulated player compares the
served initialization and media bytes with the two FFmpeg encodes.
The decoder check counts 288 video frames and at least 562 audio frames.
Chrome and desktop Kodi also exercise natural completion. The current
media data limits are 16 MiB per append, 64 MiB shared
across presentations and 4,096 fragments per track. Explicit detachment
releases a presentation immediately. If an app drops its references without
detaching, QuickJS collection releases the native presentation. Before
rejecting an attachment, buffer allocation or append for lack of space, the runtime checks
for unreachable presentations and retries if it reclaimed any. A revoked
object URL alone leaves a live attachment intact.

MSE appends, encoded chunks, blob loads and media callback responses cross
from QuickJS to Rust as binary views. The [snapshot adapter](../crates/vibecast-runtime/src/worker/snapshot.rs)
copies the exact view once before returning to JS, so later mutations or
detachment cannot change the append. In a local QuickJS heap check with
a 4 MiB view, retaining its Base64 string added 5,592,601 bytes after GC.
Holding the Rust snapshot instead added zero retained JS heap bytes and
4 MiB of Rust payload. This measures neither peak process memory nor
Android TV performance.

With no partial input pending, the parser takes ownership of that snapshot.
Compatible fragmented MP4 can share the same allocation through DASH
reads. The parser drops its handle when the input is exhausted. An MP4 or
WebM header sharing an allocation with media gets its own copy so keeping
the configuration after eviction cannot pin the whole append. Fragments
from one batch can still share storage until the last reference is released.
Clipping, timestamp changes and demultiplexing can require new output.
The WebM remuxer writes video and Opus packet slices into the final MP4
payload without first concatenating the compressed samples.

The runtime samples available physical RAM through `sysinfo` at most once
per five seconds per receiver document during appends. The MSE engine
estimates 30 seconds of media from the last four fragments of each enabled
track, using payload bytes and coded durations. It takes the smaller of
that estimate and one twelfth of available RAM, clamped to 16–64 MiB.
If the platform cannot report RAM, the bitrate estimate still applies.
These are initial tuning values. The lower bound accommodates a single
maximum-size append. The target includes queued bytes and other presentations
in the document, but only the appending presentation can evict data using
its clock. A soft target can be exceeded when only protected media remains.
The 64 MiB quota still applies independently to each receiver document.

A standalone ARM64 probe using the same RAM query on Shield TV reported
757 MiB available of 2,945 MiB total. This checks the OS query via ADB.
The [Android sender harness](../tools/sender/README.md#android-receiver)
then ran the release ARM64 receiver on the Shield with desktop decoding.
The rolling MSE fixture passed with a peak RSS of 104,300 KiB.
One live YouTube run failed after reaching 2560×1350. A repeat sustained
3840×2026 for 60 seconds with zero dropped frames and passed join, pause,
seek back to 15 seconds, resume and stop. Requests for evicted segments
still returned HTTP 404. The receiver measured 11,640 KiB at startup,
147,196 KiB during UHD playback and 71,972 KiB after stop, with a peak
of 183,292 KiB. These readings cover the native process. The Android app
and a local decoder would consume additional memory.

After the DASH timeline and prefetch fixes, the ARM64 receiver on the
Shield reached 3840×2026 but timed out waiting for 60 seconds of sustained
playback. No segment HTTP failure was observed. A repeat with segment
timing diagnostics reached the same size via 854×450 and 2560×1350,
sustained it for 60 seconds with zero dropped frames and passed join,
pause, seek to 15 seconds, resume and stop. The Chrome probe counted
zero failed segment requests through seek. Both runs decoded in desktop
Chrome. The first timeout remains unexplained.

When an append needs more space, the runtime evicts
complete fragments behind playback. Both tracks use the longest target
duration as the preferred safety margin and retain three of each track's
own target durations. If that cannot accommodate the append, keep the
previous complete fragment on each track and back up to its sync point.
The playhead and future media remain protected. This lets a short,
high-bitrate video window advance alongside much longer audio segments.
The runtime estimates fragment headroom from the previous append's net
growth per track. If the reservation fails, it raises `QuotaExceededError`
synchronously and leaves the old window intact. A larger batch than
predicted can still hit the hard fragment limit during parsing.
These limits cover media payloads. Allocator capacity, in-flight responses
and JavaScript copies can require additional memory.

The media provider tracks the intersection of retained audio and video
separately from the decoder buffer and the duration. Buffered presentations
do not advertise a Cast live window. The receiver can set the duration
explicitly. Otherwise the first initialization segment supplies the movie
duration when available. Without either, the Cast duration remains unknown
until the presentation ends. For a finite duration the media element exposes a
seekable range from zero to the duration.

Seeking within any retained range uses a player seek. For a missing range
vibecast retires the old fragment URLs and tells the app the requested time
through the media element's `seeking` event. The app must fetch and append
the missing fragments. The buffer keeps its initialization data and releases
the old media. Once all tracks cover the target, the player opens a fresh MPD
under the same Cast media session.

If the decoder's first playing or paused position differs from the requested
start by more than one second, the receiver retries the seek once. It waits
for a position within that tolerance before firing `seeked`. A newer seek or
STOP supersedes the request. The 30-second timeout covers both appends and
decoder startup.

The runtime supports [range removal](https://www.w3.org/TR/media-source-2/#sourcebuffer-range-removal)
for clear and [supported CENC](../EME.md) fMP4 with contiguous samples in decode order. `SourceBuffer.remove(start, end)`
cuts at sample timestamps and resumes at the next sync sample at or after
the end. The writer rebuilds boundary boxes and copies compressed samples.
The sender verifies a cut from 2.5 to 3 seconds removes 36 video frames
through the next keyframe and 23 AAC frames. Reordered video can lose
additional dependent frames. Protected cuts preserve inline encryption
records and sample group mappings. Other sample-indexed auxiliary boxes
remain unsupported. The runtime schedules buffer mutations on its event
loop so timers and network callbacks can run during long chains of appends.
It queues [SourceBuffer update events](https://www.w3.org/TR/media-source-2/#sourcebuffer-buffer-append)
as separate tasks. QuickJS drains promise reactions after each task, including
nested reactions from event handlers. A batch handles at most 32 media tasks
before yielding to timers, network activity and sender commands.
Removal cannot revoke data already decoded
or cached by a player.

Track and media element `buffered` snapshots can contain multiple ranges.
Appending missing fragments in timestamp order or out of order closes a
gap without replacing later media. When a playing decoder reports buffering
at the end of a range or inside a gap, the media element emits `timeupdate`
and `waiting` once. The receiver can append the missing data to restore
`canplay`. Playback resumes with `playing` on player confirmation. The
sender harness simulates these reports and checks the restored DASH
presentation. Players that skip holes without reporting buffering will
not trigger this sequence.

Replacing a fragment at the same time
updates its bytes at the existing DASH URL. Players may already have cached
the previous bytes. A Cast
seek into a hole requests a fresh presentation as for an evicted range,
discarding the previous media and retaining the track configuration.

Players use presentation seconds by default. A player with a playlist-relative
clock sets `windowRelative: true` in state reports. It then uses raw seconds
for `currentTime`, `bufferedUntil` and incoming seek positions. Explicit
`liveSeekableRange` bounds are always presentation seconds. Upgrade the Kodi
add-on together with the receiver for this change.

The receiver reads the retained range on demand. When no player range is
available, a decoder may still be playing earlier segments. The receiver
compares the clock with the previous position before adopting a newer
playlist origin. It allows one pending refresh. A local rewind during a
refresh can be ambiguous, as can a decoder lagging by several playlists.

`test mse-window` generates 40 seconds at 24 Mb/s and forces three evictions.
The simulated player checks the Cast duration after each one, retirement of old
URLs and byte identity of retained segments. For real players the sender
requires playback to reach 36 seconds, a seek back to 30 seconds, replay
past 37 seconds and natural completion after at least 42 seconds elapsed.
Chrome also reports decoded video frames and audio bytes.

`test mse-seek` repeats the evictions and seeks back to four seconds. The
app supplies media starting at two seconds. The test checks the event
sequence, resumed position, Cast media identity and duration. The simulated
player also checks that a pause survives a superseding seek and that the
previous MPD expires.

Shaka in Chrome and Kodi 22 with InputStream Adaptive 22.3.25 completed
all four DASH workloads on macOS. In earlier comparisons Kodi intermittently
stalled at the end of generated HLS streams, so the receiver now generates
only DASH. The tests cover separate clear AVC and AAC tracks. They do
not measure gapless audio at the output or establish compatibility on
Android TV.

- Check app dependencies on persistent storage, DOM events and workers.
- Continue the [Media Source Extensions specification](https://www.w3.org/TR/media-source-2/)
  work on reordered frames, rendered audio splice timing and error recovery.
  Measure latency,
  sustained sync and memory on Android TV.
- Treat encrypted media separately. A license hook alone does not provide
  a browser key session or a compatible player decryption system. Preserve
  protection metadata and test authorized playback, renewal and failure
  handling on the actual device.

### Device reports and rendition selection

Use the [system reference](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.system),
[media capability tables](https://developers.google.com/cast/docs/media) and
[streaming protocol guide](https://developers.google.com/cast/docs/media/streaming_protocols)
to build a matrix per player. Separate the configured receiver identity
from decoder and display limits.

The optional [videoInfo](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.messages.MediaStatus#videoInfo)
field in a player's `state` message describes the current video. Supply
`loadId`, positive pixel dimensions and the Cast dynamic range, for example
`"videoInfo":{"width":1920,"height":1080,"hdrType":"hdr"}`. Omit the field for
audio or unknown dimensions. Each report replaces the previous observation.
The receiver keeps this information scoped to one physical load and includes
it in status even when a sender skips media metadata. The receiver script
gets a [VideoInformation](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.messages.VideoInformation)
instance before its status interceptor runs.

The browser reads dimensions from the video element and classifies the
active variant as `dv` for Dolby Vision codecs, `hdr` for PQ or HLG, and
`sdr` otherwise. Missing manifest signaling can cause an HDR stream to be
reported as SDR. This describes the source and does not verify HDR output
on the display. Players without video reports omit the field.

A player can include `videoQuality` alongside `loadId` in each state report.
For example, `{"totalVideoFrames":144,"droppedVideoFrames":2}` records
144 frame opportunities including two drops. The deprecated
`corruptedVideoFrames` counter is optional. Send absolute counts for the
physical load, including the final observation at EOF. The hub ignores
quality samples without a load ID, from stale loads or with more dropped
or corrupted frames than the total.

The receiver exposes [VideoPlaybackQuality](https://w3c.github.io/media-playback-quality/)
snapshots on video elements. A repeated player report adds no frames.
A seek refill can start a new physical load on the same element. Detaching
the source resets its counts. The receiver also implements the frame and
dimension fields of [PlayerManager.getStats()](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.stats.Stats).
Frame counters accumulate across the receiver session. Width and height
describe the current video. As in [Shaka](https://github.com/shaka-project/shaka-player/blob/v4.16.3/lib/player.js),
`decodedFrames` uses the browser's total video frames. A player without
counters leaves the corresponding CAF fields undefined. The element
returns zero until it observes data. The [CAF playback statistics](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.stats.Stats)
use elapsed seconds for playing, paused and buffering states. `playTime`
includes pauses and `absolutePlayTime` counts only playing. Seeking changes
the maximum percentage reached for the current item without adding watch
time. Completion stays unknown until a finite positive duration is supplied.
Session totals survive item changes and the 256-entry state history limit.

Players can include a `metrics` snapshot with a load ID on a state report.
The browser adapter forwards measured bandwidth and stream bitrate in bits
per second, load and live latency, manifest, license and DRM timings and
maximum segment duration in seconds, plus stall and gap counts. It omits
unavailable measurements. Reports without a snapshot keep the previous
values for that load. Only the active load contributes these fields to
`getStats()`. They stay out of public media status unless the receiver app
shares them.

The browser sends the latest 128 [track choices](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.stats.TrackChoice)
on initial load and when the history changes. Manual variant and subtitle
selection and automatic adaptation trigger updates even while paused.
An omitted `switchHistory` keeps the last choices for that load. An empty
array clears them. The receiver enforces the same limit for other players.
Each `getStats()` call returns an independent copy.

The [device profile](../crates/vibecast-platform/src/config.rs) supplies
the model and brand. After readiness, [device information](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.system#DeviceInformationObj)
uses hyphenated fields, including `model-name` and `device-id`. The ID is
the installation-scoped player UUID without hyphens. The default environment
is `home`, OS strings are empty and `metadata-from-firmware` is false.
Capability names use underscores. Audio assistant, Bluetooth and Cast Lite
flags are optional. Registration and CBCS stay unknown. A device without a
display does not necessarily run Cast Lite.

Receiver windows and workers can query [MediaCapabilities.decodingInfo](../crates/vibecast-runtime/src/media_capabilities.js)
for individual audio and video tracks. The same app selects HD SDR, UHD SDR
and UHD HDR10 in the runtime test. Encrypted queries require a window.
Encoding and WebRTC remain unsupported.

The browser probes clear MP4 playback through MSE at 1080p and 2160p,
at 30 and 60 fps, within the reported output size. It checks AVC, HEVC
Main and Main 10, VP9 and AV1. The optional `videoDecoding` registration
list carries the browser's [decoding predictions](https://www.w3.org/TR/media-capabilities/#dom-mediacapabilities-decodinginfo)
for each codec string, resolution, frame rate and bitrate. For example,
a player can report a supported configuration that it expects to drop
frames on.

```json
{"codec":"avc1.640033","width":3840,"height":2160,"framerate":30,"bitrate":20000000,"supported":true,"smooth":false,"powerEfficient":false}
```

[`canDisplayType`](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.CastReceiverContext#canDisplayType)
checks each entry in a quoted or unquoted codec list against the selected
player. A mixed audio and video probe requires support for both tracks.
WebM probes exclude MP4-only codecs such as AVC and AAC.

The video check uses support at the matching codec, size and nominal
rate, including the 1000/1001 broadcast equivalent. It has no bitrate
argument. `decodingInfo` also matches bitrate and uses the reported
smoothness and efficiency for clear SDR MSE. File, encrypted, HDR and
unmatched queries retain the general codec and output limits. In those
cases smoothness is estimated from the frame rate list and efficiency
defaults to false. These predictions cannot establish actual device power
use, sustained network throughput or frame drops during playback.

[Browser registration](../crates/vibecast-bridge/assets/player.js) estimates
output pixels from screen dimensions and the device pixel ratio. Browser
zoom can affect this estimate. The player checks the video plane with
[`video-dynamic-range`](https://www.w3.org/TR/mediaqueries-5/#video-dynamic-range)
and falls back to `dynamic-range` when the video query is unavailable.
On a high-range output it probes HDR10 and HLG separately using ten-bit
HEVC, VP9 and AV1 at 1080p30. Each combination requires both MSE support
and a positive browser decoding query that reads the transfer function.
All video probes share a 750 ms deadline. Failed or pending queries
are omitted, and the browser reports SDR if no HDR combination succeeds.

Players can restrict individual `hdrFormats` using `hdrVideoCodecs`, for
example `{"hdr10":["hvc1","hev1"],"hlg":["vp09"]}`. The runtime applies
these per-format lists to explicit HDR decoding queries in windows and
workers. A missing list retains the older format-only behavior. These
probes do not verify active output mode, Dolby Vision, HDR10+ or the
maximum sustainable frame rate. The general browser frame rate list
remains 24, 25, 30, 50 and 60 fps.

- Align discovery, user agent, screen, device information, canDisplayType,
  canPlayType and MSE type checks. Check codec profile, level, bit depth,
  frame rate, HDR format, multichannel audio, DRM and HDCP as a combination.
- Check DASH periods, BaseURL inheritance, segment templates, lists and
  timelines, encryption and refresh. Check HLS master and child playlists,
  alternate audio, subtitles, keys, maps, ranges, discontinuities and live
  refresh. [Manifest handling](../crates/vibecast-player-api/src/manifest.rs)
  explicitly handles DASH and HLS. Smooth Streaming support is unverified.
  Compare supported options with Google's [Shaka migration guide](https://developers.google.com/cast/docs/web_receiver/shaka_migration)
  and release notes. Do not assume a Shaka setting also applies to Kodi.
- **Proof** — Use the same receiver and content with 1080p SDR, 2160p SDR
  and 2160p HDR profiles. Record sanitized capability decisions, renditions
  offered, variant and bytes actually requested, decoded size and frame
  rate, output mode, stalls, dropped frames and audio sync. Throttle and
  recover. Changing a model string cannot guarantee higher bitrate, rights
  to a UHD rendition, sufficient bandwidth or hardware support.

## Platform boundaries and verification order

The [Android TV Receiver](https://developers.google.com/cast/docs/android_tv_receiver)
guides describe Cast Connect. Vibecast's Android frontend hosts the Rust
receiver through FFI. Android device discovery, system media controls,
background lifecycle and player reports need their own device tests. Treat
cloud delivery, Assistant, account linking, device groups, synchronized
playback and platform registration as external integrations until verified.
Public APIs alone cannot guarantee them.

Custom rendering, touch controls, browse screens, secondary images and sender
UI styling are outside the current playback goal. Still check for startup
dependencies on UI constructors and calls. Review the
[design checklist](https://developers.google.com/cast/docs/design_checklist)
for sender-visible playback state, idle behavior, audio-only displays and
session exit.

Use the [sender harness](../tools/sender/README.md) and
[Google's testing guidance](https://developers.google.com/cast/docs/testing).
The following are proposed gates. This audit collected static evidence and
a JS surface probe. It did not rerun playback tests.

| Order | Run | Evidence required to close the gap |
| --- | --- | --- |
| 1 | Existing default, queue, controls and custom scenarios with bundled providers disabled where applicable | Baseline CastV2 behavior and a second sender joining. The simulated player proves control flow only. |
| 2 | Synthetic receiver requiring all load fields, callbacks and event ordering | Input fidelity, transformed status, accurate errors and cancellation, no leaked data |
| 3 | Synthetic HTTP service requiring the network edits above, with Chrome/Shaka and Kodi | Upstream checks pass, media decodes, seek works and the playback clock advances after seek |
| 4 | Google's live Default Media Receiver page and unmodified custom receiver apps | Record launch, callback, network, player and sender outcomes separately. A page running on vibecast still uses vibecast's CAF implementation. |
| 5 | Physical reference receiver and Android, iOS and Web senders | Compare ambiguous preload defaults, error reasons, message translation, discovery, joins, controls and transfers |
| 6 | Queue paging, preload, ad, track and live fixtures on each player | Two-sender agreement, measured transitions, correct timelines, playback survives edits and failures |
| 7 | Binary MSE fixture and quality matrix on capable devices including Android TV | Bounded memory, correct decoded output, sustained A/V sync and clean recovery on bandwidth changes |

For real-app cases, record the receiver revision, sender, player and profile.
Use only sanitized event names, timings, status and media properties. Turn
each new failure into a generic fixture. Keep app identifiers and service
expectations in tests, outside the shared runtime.

## Encrypted playback after the existing receiver and MSE work

Follow the [EME implementation and verification order](../EME.md#implementation-and-verification-order)
after the preceding work. Start with encrypted fragment preservation, then
verify direct and generated DASH against an authorized test stream. Build
the independent EME state machine and JavaScript bindings before testing
application-managed license exchanges and adding direct session control.
Finish with real receiver compatibility checks on each player.

Keep FFprobe and FFmpeg in the test harness for clear media. Encrypted
playback verification requires a player with a CDM. Record license delivery,
CDM acceptance and decoded playback separately.
