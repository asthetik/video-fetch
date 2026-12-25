//! Trace capture for tests that assert log lines, robust under the parallel
//! test suite.
//!
//! A thread-local subscriber sees events emitted on its own thread, but
//! `tracing-core` resolves each macro callsite's interest once: while it
//! knows of at most one live dispatcher, it asks only the thread that first
//! hits the callsite, so a parallel test thread without a subscriber caches
//! `never` for the whole process and the capture silently misses that call.
//! [`ThreadLogCapture`] keeps a second live trace dispatcher registered, and
//! [`leak_live_trace_dispatch`] keeps one registered for the rest of a
//! process-wide capture run, so callsite interest comes from live writers
//! instead of a bare thread.
use std::io::Write;
use std::sync::{Arc, Mutex};

use tracing::dispatcher::{DefaultGuard, Dispatch};
use tracing_subscriber::fmt::MakeWriter;

/// Byte sink a test tracing subscriber writes into.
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

fn trace_subscriber(
    writer: CaptureWriter,
) -> impl tracing::subscriber::Subscriber + Send + Sync + 'static {
    tracing_subscriber::fmt()
        .with_writer(writer)
        .with_ansi(false)
        .without_time()
        .with_max_level(tracing::Level::TRACE)
        .finish()
}

/// TRACE capture installed as the current thread's subscriber.
pub(crate) struct ThreadLogCapture {
    writer: CaptureWriter,
    _guard: DefaultGuard,
    /// Second live dispatcher: with two registered trace writers a
    /// callsite's first registration on any thread resolves to their
    /// combined interest (enabled) instead of the registering thread's
    /// own dispatcher.
    _second: Dispatch,
}

impl ThreadLogCapture {
    pub(crate) fn new() -> Self {
        let writer = CaptureWriter::default();
        let dispatch = Dispatch::new(trace_subscriber(writer.clone()));
        let second = Dispatch::new(trace_subscriber(CaptureWriter::default()));
        let guard = tracing::dispatcher::set_default(&dispatch);
        Self {
            writer,
            _guard: guard,
            _second: second,
        }
    }

    /// Everything captured on this thread so far.
    pub(crate) fn logs(&self) -> String {
        String::from_utf8(self.writer.0.lock().unwrap().clone()).unwrap()
    }
}

/// Register a TRACE dispatcher kept alive for the rest of the test
/// process. Process-wide capture helpers call this so callsite interest
/// always resolves against a live writer, even when no thread-local
/// dispatcher exists and the scoped list has drained.
pub(crate) fn leak_live_trace_dispatch() {
    std::mem::forget(Dispatch::new(trace_subscriber(CaptureWriter::default())));
}
