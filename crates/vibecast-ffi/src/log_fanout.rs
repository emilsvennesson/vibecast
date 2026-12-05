//! Log fan-out: mirror the platform log stream into a foreign callback.
//!
//! The platform subscriber writes each formatted event both to the platform
//! sink (logcat on Android, stderr elsewhere) and into a bounded queue drained
//! by a dispatcher thread, which forwards complete lines to the registered
//! [`LogSink`]. Queueing — instead of invoking the callback inline from the
//! writer — keeps foreign code out of whatever lock context emitted the event
//! and bounds the cost of a slow consumer: when the queue is full the **oldest**
//! lines are dropped, so a tail-following viewer keeps making progress.
//!
//! The queue, dispatcher, and sink registry are global (a process has one log
//! stream); at most one sink is registered and a later [`set_sink`] replaces
//! the previous one. `set_log_sink` on the handle is the foreign-facing entry
//! point (see [`crate::ReceiverHandle`]).

use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, Once};

use tracing::Level as TracingLevel;
use tracing::Metadata;
use tracing_subscriber::fmt::MakeWriter;

use crate::CallbackError;

/// Severity of a forwarded log line, mirrored to the foreign side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl From<TracingLevel> for LogLevel {
    fn from(level: TracingLevel) -> Self {
        match level {
            TracingLevel::TRACE => Self::Trace,
            TracingLevel::DEBUG => Self::Debug,
            TracingLevel::INFO => Self::Info,
            TracingLevel::WARN => Self::Warn,
            TracingLevel::ERROR => Self::Error,
        }
    }
}

/// Receives mirrored log lines: the same formatted text the platform sink
/// writes (logcat on Android), one call per line. Implemented by the native
/// frontend to feed a log viewer; calls arrive on the fan-out dispatcher
/// thread and must not call back into the receiver.
#[uniffi::export(with_foreign)]
pub trait LogSink: Send + Sync {
    fn on_log(&self, level: LogLevel, message: String) -> Result<(), CallbackError>;
}

/// Queued lines; the oldest are dropped first (see the module docs).
const QUEUE_CAPACITY: usize = 1024;

/// Consecutive callback failures before the sink is considered broken and
/// unregistered. The streak is per-sink: replacing the sink starts a fresh
/// one. The unregister notice is emitted through `tracing` itself — the
/// fan-out drops it like any other line while no sink is registered.
const SINK_FAILURE_LIMIT: u32 = 10;

type Entry = (LogLevel, String);

static QUEUE: Queue = Queue {
    entries: Mutex::new(VecDeque::new()),
    not_empty: Condvar::new(),
};

struct Queue {
    entries: Mutex<VecDeque<Entry>>,
    not_empty: Condvar,
}

static SINK: Mutex<Option<Arc<dyn LogSink>>> = Mutex::new(None);

/// Whether the dispatcher thread is serving the queue. If it could not be
/// spawned (resource exhaustion), mirrored lines are dropped and the platform
/// log remains the only sink — logging must never take the process down.
static DISPATCHER_OK: AtomicBool = AtomicBool::new(false);
static DISPATCHER_SPAWN: Once = Once::new();

/// Register (or, with `None`, unregister) the sink receiving mirrored lines.
pub fn set_sink(sink: Option<Arc<dyn LogSink>>) {
    *SINK.lock().expect("log sink mutex poisoned") = sink;
}

fn push(level: LogLevel, message: String) {
    DISPATCHER_SPAWN.call_once(|| {
        let spawned = std::thread::Builder::new()
            .name("vibecast-log-fanout".to_owned())
            .spawn(dispatch)
            .is_ok();
        DISPATCHER_OK.store(spawned, Ordering::Release);
    });
    if !DISPATCHER_OK.load(Ordering::Acquire) {
        return;
    }
    let mut entries = QUEUE.entries.lock().expect("log queue mutex poisoned");
    if entries.len() >= QUEUE_CAPACITY {
        entries.pop_front();
    }
    entries.push_back((level, message));
    QUEUE.not_empty.notify_one();
}

/// Forward queued lines to the registered sink until it fails too often.
/// The queue lock is never held across the (potentially slow) callback.
fn dispatch() {
    let mut failures = 0u32;
    // Identity of the sink the streak counts against; a replaced sink starts
    // fresh instead of inheriting the previous one's failures.
    let mut streaked: Option<Arc<dyn LogSink>> = None;
    let mut entries = QUEUE.entries.lock().expect("log queue mutex poisoned");
    loop {
        while entries.is_empty() {
            entries = QUEUE
                .not_empty
                .wait(entries)
                .expect("log queue mutex poisoned");
        }
        let Some((level, message)) = entries.pop_front() else {
            continue;
        };
        drop(entries);

        let sink = SINK.lock().expect("log sink mutex poisoned").clone();
        let Some(sink) = sink else {
            streaked = None;
            failures = 0;
            entries = QUEUE.entries.lock().expect("log queue mutex poisoned");
            continue;
        };
        if streaked.as_ref().is_none_or(|s| !Arc::ptr_eq(s, &sink)) {
            streaked = Some(sink.clone());
            failures = 0;
        }
        match sink.on_log(level, message) {
            Ok(()) => failures = 0,
            Err(_) => {
                failures += 1;
                if failures >= SINK_FAILURE_LIMIT {
                    failures = 0;
                    streaked = None;
                    // Unregister only the sink that failed: a replacement
                    // registered while this callback was in flight survives.
                    let mut registered = SINK.lock().expect("log sink mutex poisoned");
                    if registered.as_ref().is_some_and(|s| Arc::ptr_eq(s, &sink)) {
                        *registered = None;
                        tracing::warn!("log sink unregistered after repeated callback failures");
                    }
                }
            }
        }
        entries = QUEUE.entries.lock().expect("log queue mutex poisoned");
    }
}

/// [`MakeWriter`] wrapper teeing each event's formatted bytes to the fan-out
/// queue in addition to the inner (platform) writer. On Android, wrap the
/// `tracing_logcat::LogcatMakeWriter` with this to mirror the logcat stream;
/// elsewhere wrap `std::io::stderr`.
pub struct FanoutMakeWriter<W>(pub W);

impl<'a, W: MakeWriter<'a>> MakeWriter<'a> for FanoutMakeWriter<W> {
    type Writer = TeeWriter<W::Writer>;

    fn make_writer(&'a self) -> Self::Writer {
        // Level unknown (no metadata); mirrors the inner default.
        TeeWriter {
            inner: self.0.make_writer(),
            level: LogLevel::Info,
            buffer: Vec::new(),
        }
    }

    fn make_writer_for(&'a self, meta: &Metadata<'_>) -> Self::Writer {
        TeeWriter {
            inner: self.0.make_writer_for(meta),
            level: LogLevel::from(*meta.level()),
            buffer: Vec::new(),
        }
    }
}

/// Per-event writer: forwards to the inner writer while accumulating the
/// formatted bytes; on drop — one event is exactly one writer — queues the
/// complete line for the sink.
pub struct TeeWriter<W> {
    inner: W,
    level: LogLevel,
    buffer: Vec<u8>,
}

impl<W: io::Write> io::Write for TeeWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.buffer.extend_from_slice(buf);
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<W> Drop for TeeWriter<W> {
    fn drop(&mut self) {
        if !self.buffer.is_empty() {
            let line = String::from_utf8_lossy(&self.buffer);
            push(self.level, line.trim().to_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    /// Tests share the global sink registry and dispatcher; serialize them so
    /// they also pass under plain `cargo test` (nextest runs each in its own
    /// process anyway).
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    /// Poll until `predicate` holds, panicking after `timeout`.
    fn eventually<T>(timeout: Duration, mut predicate: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(value) = predicate() {
                return value;
            }
            assert!(
                Instant::now() < deadline,
                "condition not reached within {timeout:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Sink forwarding each line into a channel, mirroring the frontend's
    /// ring-buffer append.
    struct ChannelSink {
        tx: Mutex<mpsc::Sender<Entry>>,
    }

    impl LogSink for ChannelSink {
        fn on_log(&self, level: LogLevel, message: String) -> Result<(), CallbackError> {
            self.tx
                .lock()
                .expect("test sink lock poisoned")
                .send((level, message))
                .expect("test channel closed");
            Ok(())
        }
    }

    /// Sink that always fails, counting its calls.
    struct FailingSink {
        calls: AtomicU32,
    }

    impl LogSink for FailingSink {
        fn on_log(&self, _level: LogLevel, _message: String) -> Result<(), CallbackError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(CallbackError::Failed {
                reason: "test sink always fails".to_owned(),
            })
        }
    }

    /// Sink that blocks inside every callback until released, recording what
    /// it received; used to hold the dispatcher still while filling the queue.
    struct GatedSink {
        resume: Mutex<bool>,
        resume_cv: Condvar,
        received: Mutex<Vec<String>>,
    }

    impl LogSink for GatedSink {
        fn on_log(&self, _level: LogLevel, message: String) -> Result<(), CallbackError> {
            self.received
                .lock()
                .expect("test received lock poisoned")
                .push(message);
            let mut resume = self.resume.lock().expect("test gate lock poisoned");
            while !*resume {
                resume = self
                    .resume_cv
                    .wait(resume)
                    .expect("test gate lock poisoned");
            }
            Ok(())
        }
    }

    /// A writer capturing the bytes the inner (platform-side) writer got.
    #[derive(Clone, Default)]
    struct SharedBuf(Arc<Mutex<Vec<u8>>>);

    impl io::Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().expect("test buf lock poisoned").extend(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[derive(Clone, Default)]
    struct SharedBufMakeWriter(SharedBuf);

    impl<'a> MakeWriter<'a> for SharedBufMakeWriter {
        type Writer = SharedBuf;

        fn make_writer(&'a self) -> Self::Writer {
            self.0.clone()
        }

        fn make_writer_for(&'a self, _meta: &Metadata<'_>) -> Self::Writer {
            self.0.clone()
        }
    }

    /// Build a scoped fmt subscriber with the same shape `init_logging`
    /// installs, teed into both `inner` and the fan-out queue.
    fn teed_subscriber(inner: SharedBufMakeWriter) -> tracing::Dispatch {
        let subscriber = tracing_subscriber::fmt()
            .event_format(
                tracing_subscriber::fmt::format::Format::default()
                    .with_level(true)
                    .without_time(),
            )
            .with_writer(FanoutMakeWriter(inner))
            .with_ansi(false)
            .finish();
        tracing::Dispatch::new(subscriber)
    }

    /// Register a [ChannelSink] and return its receiving end.
    fn channel_sink() -> mpsc::Receiver<Entry> {
        let (tx, rx) = mpsc::channel();
        set_sink(Some(Arc::new(ChannelSink { tx: Mutex::new(tx) })));
        rx
    }

    /// Emit one event through the teed subscriber (the real plumbing under
    /// test: fmt layer -> TeeWriter -> queue -> dispatcher -> sink).
    fn emit(dispatch: &tracing::Dispatch, message: &str) {
        tracing::dispatcher::with_default(dispatch, || {
            tracing::event!(TracingLevel::INFO, "{message}");
        });
    }

    fn inner_bytes(inner: &SharedBufMakeWriter) -> String {
        let bytes = inner.0 .0.lock().expect("test buf lock poisoned").clone();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn received_lines(sink: &GatedSink) -> Vec<String> {
        sink.received
            .lock()
            .expect("test received lock poisoned")
            .clone()
    }

    /// Sink that always fails, counting its calls, but blocks inside the
    /// Nth callback until released — used to hold the dispatcher mid-failure
    /// while a replacement sink is registered.
    struct GatedFailingSink {
        calls: AtomicU32,
        gate_at: u32,
        resume: Mutex<bool>,
        resume_cv: Condvar,
    }

    impl GatedFailingSink {
        fn new(gate_at: u32) -> Self {
            Self {
                calls: AtomicU32::new(0),
                gate_at,
                resume: Mutex::new(false),
                resume_cv: Condvar::new(),
            }
        }

        fn release(&self) {
            *self.resume.lock().expect("test gate lock poisoned") = true;
            self.resume_cv.notify_all();
        }
    }

    impl LogSink for GatedFailingSink {
        fn on_log(&self, _level: LogLevel, _message: String) -> Result<(), CallbackError> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if call == self.gate_at {
                let mut resume = self.resume.lock().expect("test gate lock poisoned");
                while !*resume {
                    resume = self
                        .resume_cv
                        .wait(resume)
                        .expect("test gate lock poisoned");
                }
            }
            Err(CallbackError::Failed {
                reason: "test sink always fails".to_owned(),
            })
        }
    }

    #[test]
    fn tee_forwards_line_to_sink_and_inner_writer() {
        let _guard = TEST_LOCK.lock().expect("test lock poisoned");
        let inner = SharedBufMakeWriter::default();
        let rx = channel_sink();

        let dispatch = teed_subscriber(inner.clone());
        tracing::dispatcher::with_default(&dispatch, || {
            tracing::event!(TracingLevel::WARN, "hello fan-out");
        });

        let (level, line) = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("line forwarded to sink");
        assert_eq!(level, LogLevel::Warn);
        // The same formatted line the platform sink gets: level + message,
        // no trailing newline.
        assert!(line.contains("WARN"), "line: {line:?}");
        assert!(line.contains("hello fan-out"), "line: {line:?}");
        assert!(!line.ends_with('\n'), "line: {line:?}");
        assert_eq!(
            line.as_str(),
            inner_bytes(&inner).trim(),
            "tee forwarded the same bytes to the inner writer"
        );
        set_sink(None);
    }

    #[test]
    fn multi_write_events_arrive_as_one_line() {
        let _guard = TEST_LOCK.lock().expect("test lock poisoned");
        let inner = SharedBufMakeWriter::default();
        let rx = channel_sink();

        // The fmt layer writes an event in several write() calls (level,
        // then context, then message); the sink must see one joined line.
        let dispatch = teed_subscriber(inner.clone());
        tracing::dispatcher::with_default(&dispatch, || {
            tracing::event!(TracingLevel::ERROR, "multi-write");
        });

        let (level, line) = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("line forwarded to sink");
        assert_eq!(level, LogLevel::Error);
        assert!(line.ends_with("multi-write"), "line: {line:?}");
        assert_eq!(
            inner_bytes(&inner).lines().count(),
            1,
            "one event is one line for the inner writer too"
        );
        set_sink(None);
    }

    #[test]
    fn failing_sink_is_unregistered_after_limit() {
        let _guard = TEST_LOCK.lock().expect("test lock poisoned");
        let inner = SharedBufMakeWriter::default();
        let failing = Arc::new(FailingSink {
            calls: AtomicU32::new(0),
        });
        set_sink(Some(failing.clone()));

        let dispatch = teed_subscriber(inner.clone());
        for _ in 0..SINK_FAILURE_LIMIT {
            emit(&dispatch, "sink will fail");
        }

        // Wait until the dispatcher has drained the failing lines and
        // unregistered the sink.
        eventually(Duration::from_secs(10), || {
            (failing.calls.load(Ordering::SeqCst) >= SINK_FAILURE_LIMIT).then_some(())
        });

        // Subsequent lines reach a freshly registered sink; the dispatcher's
        // own "unregistered" notice may arrive first, so skip until ours.
        let rx = channel_sink();
        emit(&dispatch, "after disable");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let (level, line) = rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("line forwarded to replacement sink");
            if line.contains("after disable") {
                assert_eq!(level, LogLevel::Info);
                break;
            }
        }
        assert_eq!(
            failing.calls.load(Ordering::SeqCst),
            SINK_FAILURE_LIMIT,
            "failing sink unregistered, no further calls"
        );
        set_sink(None);
    }

    #[test]
    fn replacement_sink_inherits_no_failure_streak() {
        let _guard = TEST_LOCK.lock().expect("test lock poisoned");
        let inner = SharedBufMakeWriter::default();
        let dispatch = teed_subscriber(inner.clone());

        // One sink fails below the limit, then is replaced: the replacement
        // must get its own full streak, not the previous one's.
        let first = Arc::new(FailingSink {
            calls: AtomicU32::new(0),
        });
        set_sink(Some(first.clone()));
        for _ in 0..SINK_FAILURE_LIMIT - 1 {
            emit(&dispatch, "first sink fails");
        }
        eventually(Duration::from_secs(10), || {
            (first.calls.load(Ordering::SeqCst) >= SINK_FAILURE_LIMIT - 1).then_some(())
        });

        let second = Arc::new(FailingSink {
            calls: AtomicU32::new(0),
        });
        set_sink(Some(second.clone()));
        emit(&dispatch, "second sink fails once");
        eventually(Duration::from_secs(10), || {
            (second.calls.load(Ordering::SeqCst) >= 1).then_some(())
        });
        emit(&dispatch, "second sink fails again");
        eventually(Duration::from_secs(10), || {
            (second.calls.load(Ordering::SeqCst) >= 2).then_some(())
        });

        // The first sink stayed registered the whole time (never hit the
        // limit) and was never called after being replaced.
        assert_eq!(
            first.calls.load(Ordering::SeqCst),
            SINK_FAILURE_LIMIT - 1,
            "first sink was replaced, not unregistered"
        );
        set_sink(None);
    }

    #[test]
    fn backpressure_drops_oldest_not_newest() {
        let _guard = TEST_LOCK.lock().expect("test lock poisoned");
        let inner = SharedBufMakeWriter::default();
        let gated = Arc::new(GatedSink {
            resume: Mutex::new(false),
            resume_cv: Condvar::new(),
            received: Mutex::new(Vec::new()),
        });
        set_sink(Some(gated.clone()));

        let dispatch = teed_subscriber(inner.clone());
        emit(&dispatch, "gated line");
        // The dispatcher is now parked inside the first callback, holding no
        // queue lock, so the burst below fills the queue undisturbed.
        eventually(Duration::from_secs(10), || {
            (!received_lines(&gated).is_empty()).then_some(())
        });

        // Overfill the queue: the oldest burst lines are dropped, the newest
        // are kept.
        for i in 0..QUEUE_CAPACITY + 20 {
            emit(&dispatch, &format!("burst-{i}"));
        }

        *gated.resume.lock().expect("test gate lock poisoned") = true;
        gated.resume_cv.notify_all();

        // The newest burst line arrives; the oldest burst lines were dropped
        // in favor of it.
        eventually(Duration::from_secs(30), || {
            received_lines(&gated)
                .iter()
                .any(|l| l.contains("burst-1043"))
                .then_some(())
        });
        let lines = received_lines(&gated);
        assert!(
            lines.iter().any(|l| l.contains("gated line")),
            "the line processed before the burst was kept"
        );
        assert!(
            !lines.iter().any(|l| l.contains("burst-0")),
            "the oldest burst line was dropped, not the newest"
        );
        set_sink(None);
    }

    #[test]
    fn late_disable_does_not_evict_replacement_sink() {
        let _guard = TEST_LOCK.lock().expect("test lock poisoned");
        let inner = SharedBufMakeWriter::default();
        let dispatch = teed_subscriber(inner.clone());

        // A sink fails its way to the limit, but blocks inside the decisive
        // callback. While the dispatcher is parked there, a replacement is
        // registered. Releasing the callback must unregister only the failing
        // sink — the replacement survives the late disable.
        let gated = Arc::new(GatedFailingSink::new(SINK_FAILURE_LIMIT));
        set_sink(Some(gated.clone()));
        for _ in 0..SINK_FAILURE_LIMIT {
            emit(&dispatch, "gated sink fails");
        }
        eventually(Duration::from_secs(10), || {
            (gated.calls.load(Ordering::SeqCst) >= SINK_FAILURE_LIMIT).then_some(())
        });

        // The dispatcher is now parked inside the decisive failing callback;
        // swap in a healthy sink under its feet.
        let rx = channel_sink();
        gated.release();

        // The replacement still receives everything, including any lines the
        // dispatcher emits around its (now identity-mismatched) disable.
        emit(&dispatch, "survivor");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let (_, line) = rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("replacement sink survived the late disable");
            if line.contains("survivor") {
                break;
            }
        }
        assert_eq!(
            gated.calls.load(Ordering::SeqCst),
            SINK_FAILURE_LIMIT,
            "failing sink unregistered, no further calls"
        );
        set_sink(None);
    }
}
