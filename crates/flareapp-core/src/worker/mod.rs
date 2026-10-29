//! The worker thread: a background thread that collects records, groups them into
//! batches and sends them to Flare.
//!
//! The application puts records on a queue and never waits for the network. The
//! worker thread never sleeps either. When a request has to be tried again later,
//! the worker writes down when that is allowed, and keeps taking new records from
//! the queue in the meantime.
//!
//! - [`batcher`] holds the records that wait, and decides when a batch is due.
//! - [`exporter`] turns a batch into an HTTP request and sends it.
//! - [`retry`] decides what a response means, and when to try again.

mod batcher;
mod exporter;
mod retry;

use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};
use std::time::Instant;

use flareapp_otlp::{LogRecord, Span};

use self::batcher::{Batcher, Trace};
use self::exporter::Exporter;
pub(crate) use self::retry::RetryPolicy;
use crate::config::Config;
use crate::debug::flare_debug;
use crate::report::Report;
use crate::transport::Transport;

/// A message from the application to the worker thread.
pub(crate) enum Message {
    /// A log record to send.
    Log(LogRecord),
    /// All finished spans of one trace.
    Trace(Vec<Span>),
    /// An error report to send. The worker resolves its stack trace first.
    Report(Box<Report>),
    /// Asks the worker to send everything now. The worker sends `()` on `done` when
    /// nothing is left to send, or gives up when `deadline` has passed.
    Flush {
        done: SyncSender<()>,
        deadline: Instant,
    },
    /// Stops the worker thread. Records that still wait are dropped.
    Shutdown,
}

/// A caller of `flush` that waits for the worker thread to send everything.
struct FlushWaiter {
    done: SyncSender<()>,
    deadline: Instant,
}

/// The state of the worker thread: one batcher for each kind of record, and the
/// callers that wait for a flush.
pub(crate) struct Worker {
    exporter: Exporter,
    logs: Batcher<LogRecord>,
    traces: Batcher<Trace>,
    reports: Batcher<Report>,
    flush_waiters: Vec<FlushWaiter>,
    debug: bool,
}

impl Worker {
    pub(crate) fn new(config: &Config, transport: Arc<dyn Transport>, api_key: &str) -> Self {
        Self {
            exporter: Exporter::new(config, transport, api_key),
            logs: Batcher::new(config),
            traces: Batcher::new(config),
            reports: Batcher::new(config),
            flush_waiters: Vec::new(),
            debug: config.debug,
        }
    }

    /// Takes messages from the queue and sends batches when they are due.
    ///
    /// Runs until it gets [`Message::Shutdown`], or until the client is dropped.
    pub(crate) fn run(mut self, messages: &Receiver<Message>) {
        loop {
            let message = match self.next_wake() {
                Some(wake_at) => {
                    match messages.recv_timeout(wake_at.saturating_duration_since(Instant::now())) {
                        Ok(message) => Some(message),
                        Err(RecvTimeoutError::Timeout) => None,
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
                None => match messages.recv() {
                    Ok(message) => Some(message),
                    Err(_) => return,
                },
            };

            let now = Instant::now();
            match message {
                Some(Message::Log(record)) => {
                    if !self.logs.push(record, now) {
                        flare_debug!(self.debug, WARN, "log buffer full, dropped the oldest log");
                    }
                }
                Some(Message::Trace(spans)) => {
                    if !self.traces.push(Trace(spans), now) {
                        flare_debug!(
                            self.debug,
                            WARN,
                            "trace buffer full, dropped the oldest trace"
                        );
                    }
                }
                Some(Message::Report(mut report)) => {
                    report.resolve_frames();
                    if !self.reports.push(*report, now) {
                        flare_debug!(
                            self.debug,
                            WARN,
                            "report buffer full, dropped the oldest report"
                        );
                    }
                }
                Some(Message::Flush { done, deadline }) => {
                    self.flush_waiters.push(FlushWaiter { done, deadline });
                }
                Some(Message::Shutdown) => return,
                None => {}
            }

            let flushing = !self.flush_waiters.is_empty();
            self.exporter.send_due(&mut self.logs, now, flushing);
            self.exporter.send_due(&mut self.traces, now, flushing);
            self.exporter.send_due(&mut self.reports, now, flushing);
            self.answer_flush_waiters(now);
        }
    }

    /// Returns the next time the worker thread has something to do: send a batch,
    /// or give up on a flush. `None` means it only has to wait for the next message.
    fn next_wake(&self) -> Option<Instant> {
        let flushing = !self.flush_waiters.is_empty();

        [
            self.logs.next_send_at(flushing),
            self.traces.next_send_at(flushing),
            self.reports.next_send_at(flushing),
            self.flush_waiters
                .iter()
                .map(|waiter| waiter.deadline)
                .min(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Tells the flush callers when everything is sent. Callers whose deadline has
    /// passed are forgotten.
    fn answer_flush_waiters(&mut self, now: Instant) {
        if self.logs.is_empty() && self.traces.is_empty() && self.reports.is_empty() {
            for waiter in self.flush_waiters.drain(..) {
                // The caller may have stopped waiting already. That is fine.
                let _ = waiter.done.try_send(());
            }
        } else {
            self.flush_waiters.retain(|waiter| waiter.deadline > now);
        }
    }
}
