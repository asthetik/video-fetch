//! Trace capture for tests that assert log lines.
//!
//! A thread-local subscriber sees events emitted on its own thread, but
//! `tracing-core` caches each macro callsite's interest at its first
//! registration. While at most one dispatcher is live it asks only the
//! registering thread, so a parallel test thread without a subscriber caches
//! `never` for the callsite until the next dispatcher registration rebuilds
//! it, and a capture on another thread silently misses that event. A
//! process-wide TRACE subscriber installed before `main` keeps every
//! registration resolving to a live writer, so `never` is never cached.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use tracing::dispatcher::DefaultGuard;
use tracing_subscriber::fmt::MakeWriter;

/// Byte sink a thread-local test tracing subscriber writes into.
#[derive(Clone, Default)]
pub(crate) struct CaptureWriter(Arc<Mutex<Vec<u8>>>);

impl Write for CaptureWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for CaptureWriter {
    type Writer = CaptureWriter;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

fn trace_subscriber<W>(writer: W) -> impl tracing::subscriber::Subscriber + Send + Sync + 'static
where
    W: for<'a> MakeWriter<'a> + Send + Sync + 'static,
{
    tracing_subscriber::fmt()
        .with_writer(writer)
        .with_ansi(false)
        .without_time()
        .with_max_level(tracing::Level::TRACE)
        .finish()
}

/// Process-wide sink the global subscriber writes into while a capture is
/// armed; events outside an armed capture are dropped.
struct GlobalSink {
    buffer: Mutex<Vec<u8>>,
    armed: AtomicBool,
}

#[derive(Clone)]
struct GlobalWriter(Arc<GlobalSink>);

impl Write for GlobalWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.0.armed.load(Ordering::SeqCst) {
            self.0.buffer.lock().unwrap().extend_from_slice(bytes);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for GlobalWriter {
    type Writer = GlobalWriter;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

static GLOBAL: OnceLock<Arc<GlobalSink>> = OnceLock::new();

// Runs before `main` and before the test harness starts any thread, so the
// global default subscriber exists before a test can register a callsite.
ctor::declarative::ctor! {
    #[ctor(unsafe)]
    fn install_global_trace() {
        let sink = Arc::new(GlobalSink {
            buffer: Mutex::new(Vec::new()),
            armed: AtomicBool::new(false),
        });
        let _ = GLOBAL.set(Arc::clone(&sink));
        let subscriber = trace_subscriber(GlobalWriter(sink));
        let _ = tracing::subscriber::set_global_default(subscriber);
    }
}

/// Capture tracing output emitted on any thread while `f` runs. Parallel
/// tests may write into the same buffer during the window, so assertions
/// filter by a marker unique to the driving test.
pub(crate) fn capture_global(f: impl FnOnce()) -> String {
    let sink = GLOBAL
        .get()
        .expect("the process-start constructor installs the global trace sink");
    sink.buffer.lock().unwrap().clear();
    sink.armed.store(true, Ordering::SeqCst);
    struct Disarm(Arc<GlobalSink>);
    impl Drop for Disarm {
        fn drop(&mut self) {
            self.0.armed.store(false, Ordering::SeqCst);
        }
    }
    let disarm = Disarm(Arc::clone(sink));
    f();
    drop(disarm);
    String::from_utf8(sink.buffer.lock().unwrap().clone()).unwrap()
}

/// TRACE capture installed as the current thread's subscriber.
pub(crate) struct ThreadLogCapture {
    writer: CaptureWriter,
    _guard: DefaultGuard,
}

impl ThreadLogCapture {
    pub(crate) fn new() -> Self {
        let writer = CaptureWriter::default();
        let subscriber = trace_subscriber(writer.clone());
        let guard = tracing::subscriber::set_default(subscriber);
        Self {
            writer,
            _guard: guard,
        }
    }

    /// Everything captured on this thread so far.
    pub(crate) fn logs(&self) -> String {
        String::from_utf8(self.writer.0.lock().unwrap().clone()).unwrap()
    }
}
