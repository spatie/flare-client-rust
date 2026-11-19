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

use std::iter;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};
use std::time::{Duration, Instant};

use flareapp_otlp::Span;

pub(crate) use self::batcher::Log;
use self::batcher::{Batchable, Batcher, Trace};
use self::exporter::Exporter;
pub(crate) use self::retry::RetryPolicy;
use crate::config::Config;
use crate::debug::flare_debug;
use crate::report::Report;
use crate::resource;
use crate::transport::Transport;

/// How long the worker thread waits for a message when it has nothing else to do.
const IDLE_WAIT: Duration = Duration::from_secs(3600);

/// Adds a record to `batcher`, and prints a warning when that dropped the oldest one.
fn enqueue<T: Batchable>(batcher: &mut Batcher<T>, record: T, now: Instant, debug: bool) {
    if !batcher.push(record, now) {
        flare_debug!(
            debug,
            WARN,
            "{:?} buffer full, dropped the oldest record",
            T::SIGNAL
        );
    }
}

/// A message from the application to the worker thread.
pub(crate) enum Message {
    /// A log record to send.
    Log(Log),
    /// All finished spans of one trace.
    Trace(Vec<Span>),
    /// An error report to send. The worker resolves its stack trace first.
    Report(Box<Report>),
    /// Adds the framework to the resource: its name, and its version when known.
    Framework(String, Option<String>),
    /// Asks the worker to send everything that was queued before it now. The
    /// worker sends `true` on `done` when that is sent, and `false` when the rest
    /// can only be retried after `deadline`. It gives up when `deadline` has passed.
    Flush(FlushWaiter),
    /// Stops the worker thread. Records that still wait are dropped.
    Shutdown,
}

/// A caller of `flush` that waits for the worker thread to send everything.
pub(crate) struct FlushWaiter {
    pub(crate) done: SyncSender<bool>,
    pub(crate) deadline: Instant,
}

/// The state of the worker thread: one batcher for each kind of record, and the
/// callers that wait for a flush.
pub(crate) struct Worker {
    exporter: Exporter,
    logs: Batcher<Log>,
    traces: Batcher<Trace>,
    reports: Batcher<Report>,
    flush_waiters: Vec<FlushWaiter>,
    /// How many messages the queue holds.
    queue_capacity: usize,
    /// The folder to read the git commit from, once the worker thread runs.
    git_folder: Option<PathBuf>,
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
            queue_capacity: config.queue_capacity,
            git_folder: resource::git::source_folder(config),
            debug: config.debug,
        }
    }

    /// Takes messages from the queue and sends batches when they are due.
    ///
    /// Runs until it gets [`Message::Shutdown`], or until the client is dropped.
    pub(crate) fn run(mut self, messages: &Receiver<Message>) {
        if let Some(folder) = self.git_folder.take() {
            self.exporter
                .set_resource_attributes(resource::git::attributes(&folder));
        }

        loop {
            let wait = self.next_wake().map_or(IDLE_WAIT, |wake_at| {
                wake_at.saturating_duration_since(Instant::now())
            });
            let first = match messages.recv_timeout(wait) {
                Ok(message) => Some(message),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };

            // Also take the other messages that wait, so an error report isn't stuck
            // behind a long line of logs. At most one full queue, so an app that
            // keeps logging can't stop the worker from sending.
            let now = Instant::now();
            let waiting = iter::from_fn(|| messages.try_recv().ok()).take(self.queue_capacity);
            for message in first.into_iter().chain(waiting) {
                if !self.handle(message, now) {
                    return;
                }
            }

            // Reports first: after a panic, the process may end soon.
            self.exporter.send_due(&mut self.reports, now);
            self.exporter.send_due(&mut self.logs, now);
            self.exporter.send_due(&mut self.traces, now);
            self.answer_flush_waiters(now);
        }
    }

    /// Handles one message. Returns `false` when the worker thread must stop.
    fn handle(&mut self, message: Message, now: Instant) -> bool {
        match message {
            Message::Log(record) => enqueue(&mut self.logs, record, now, self.debug),
            Message::Trace(spans) => enqueue(&mut self.traces, Trace(spans), now, self.debug),
            Message::Report(mut report) => {
                report.resolve_frames();
                enqueue(&mut self.reports, *report, now, self.debug);
            }
            Message::Framework(name, version) => self.exporter.set_framework(name, version),
            Message::Flush(waiter) => {
                self.logs.flush();
                self.traces.flush();
                self.reports.flush();
                self.flush_waiters.push(waiter);
            }
            Message::Shutdown => return false,
        }

        true
    }

    /// Returns the next time the worker thread has something to do: send a batch,
    /// or give up on a flush. `None` means it only has to wait for the next message.
    fn next_wake(&self) -> Option<Instant> {
        [
            self.logs.next_send_at(),
            self.traces.next_send_at(),
            self.reports.next_send_at(),
            self.flush_waiters
                .iter()
                .map(|waiter| waiter.deadline)
                .min(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Tells the flush callers when their records are sent, or when nothing more
    /// can be sent before their deadline. Callers whose deadline has passed are
    /// forgotten.
    fn answer_flush_waiters(&mut self, now: Instant) {
        let sent_all =
            self.logs.is_flushed() && self.traces.is_flushed() && self.reports.is_flushed();
        let (logs, traces, reports) = (&self.logs, &self.traces, &self.reports);

        self.flush_waiters.retain(|waiter| {
            let deadline = waiter.deadline;
            let done = logs.is_flush_done_by(deadline)
                && traces.is_flush_done_by(deadline)
                && reports.is_flush_done_by(deadline);

            if done {
                // The caller may have stopped waiting already. That is fine.
                let _ = waiter.done.try_send(sent_all);
                return false;
            }

            deadline > now
        });
    }
}
