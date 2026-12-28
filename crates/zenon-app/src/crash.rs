#![forbid(unsafe_code)]

//! What a panic does that nobody recovers ([`zenon_common::panics`]). In go-zenon-v1 it ends the
//! process on the spot, with exit code 2. A node that runs is stopped here, like after any other
//! failure with which it can't go on, so that the host of `libznn` goes on and what is staged gets
//! on disk. Where there is no node to stop, `znnd` ends on the spot too.

use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use zenon_common::logs;
use zenon_common::sync::{Condvar, Mutex};
use zenon_node::node::Node;
use zenon_node::zenon::FatalState;

/// How long the stop of a node may take that cannot go on. What it waits for may have panicked. The
/// RPC servers alone have 5 s for their clients.
pub(crate) const STOP_LIMIT: Duration = Duration::from_secs(30);

/// How long the end of the process waits for the line of a panic, which says where it was.
const LINE_LIMIT: Duration = Duration::from_secs(2);

/// The panics that nobody recovered, and the node that has to stop for them.
#[derive(Default)]
pub(crate) struct Crash {
    seen: Mutex<Seen>,
    /// The line of the first one is written.
    written: Condvar,
    /// Held by the thread that ends the process.
    ending: Mutex<()>,
}

#[derive(Default)]
struct Seen {
    first: Option<String>,
    is_written: bool,
    /// Not the node itself: the thread that panics must not be the last one to hold it.
    node: Option<Arc<FatalState>>,
    /// Somebody stops that node when it halts.
    is_run: bool,
}

/// Whoever runs the node is there as long as this is ([`Crash::watch_while`]).
pub(crate) struct Watching<'a>(&'a Crash);

impl Drop for Watching<'_> {
    fn drop(&mut self) {
        self.0.seen.lock().is_run = false;
    }
}

/// What is left to do for a panic.
#[derive(Debug, PartialEq, Eq)]
enum Told {
    /// It was the first one, and halts a node.
    Halts,
    /// It was the first one, and there is no node to stop.
    NoNode,
    Again,
}

impl Told {
    /// Only [`Crash`] knows. The last words name the first one, so its line is the one that has to
    /// explain it.
    fn is_first(&self) -> bool {
        *self != Self::Again
    }
}

impl Crash {
    /// The last words of the process if there was a panic. They name the first failure, which may be
    /// another one. The node can stop faster than a thread that panics writes its line, so they wait
    /// for that.
    fn last_words(&self) -> Option<String> {
        let start = Instant::now();
        let mut seen = self.seen.lock();
        let first = seen.first.clone()?;
        while !seen.is_written && start.elapsed() < LINE_LIMIT {
            let left = LINE_LIMIT.saturating_sub(start.elapsed());
            self.written.wait_for(&mut seen, left);
        }
        let node = seen.node.as_ref().and_then(|node| node.error());
        Some(last_words(&node.unwrap_or(first)))
    }

    /// Forgets the panics so far, which were for a node that is gone.
    pub(crate) fn forget(&self) {
        *self.seen.lock() = Seen::default();
    }

    /// Halts `node` at the next panic, or now if there was one already.
    pub(crate) fn watch(&self, node: &Node) {
        let node = node.fatal_state();
        let mut seen = self.seen.lock();
        if let (Some(node), Some(first)) = (&node, &seen.first) {
            node.panicked(first);
        }
        seen.node = node;
        seen.is_run = true;
    }

    /// Like [`Self::watch`]. When the answer goes, nobody is left to stop `node`. A failure of it
    /// stays the first one, if it was.
    #[must_use]
    pub(crate) fn watch_while(&self, node: &Node) -> Watching<'_> {
        self.watch(node);
        Watching(self)
    }

    /// Takes note of the panic `why`, and halts the node first of all.
    fn tell(&self, why: &str) -> Told {
        let mut seen = self.seen.lock();
        if let Some(node) = &seen.node {
            node.panicked(why);
        }
        if seen.first.is_some() {
            return Told::Again;
        }
        seen.first = Some(why.to_owned());
        if seen.node.is_some() && seen.is_run {
            Told::Halts
        } else {
            Told::NoNode
        }
    }

    /// Takes note that the line of the first panic is written.
    fn line_is_written(&self) {
        self.seen.lock().is_written = true;
        self.written.notify_all();
    }

    /// Lets every panic halt the node that runs, and nothing else: the process belongs to a host.
    pub(crate) fn halt_node(self: &Arc<Self>) {
        let crash = Arc::clone(self);
        logs::log_panics(move |why, write| {
            write(crash.tell(why).is_first());
        });
    }

    /// Lets every panic end the process with exit code 2. That is up to whoever stops the node, if
    /// one runs ([`Self::end_if_panicked`]), but no later than after `limit`.
    pub(crate) fn end_process(self: &Arc<Self>, limit: Duration) {
        let crash = Arc::clone(self);
        logs::log_panics(move |why, write| crash.end_for(why, limit, write));
    }

    /// Lets the panic `why` do so, on its own thread. `write` writes its line.
    pub(crate) fn end_for(self: &Arc<Self>, why: &str, limit: Duration, write: &dyn Fn(bool)) {
        let told = self.tell(why);
        write(told.is_first());
        if told.is_first() {
            self.line_is_written();
        }
        // Nobody is left to stop the node.
        if thread::current().name() == Some("main") || told == Told::NoNode {
            self.end_if_panicked();
        }
        if told == Told::Halts {
            let crash = Arc::clone(self);
            let limit = move || {
                thread::sleep(limit);
                crash.end_if_panicked();
            };
            let started = thread::Builder::new().name("crash".into()).spawn(limit);
            if started.is_err() {
                self.end_if_panicked();
            }
        }
    }

    /// Ends the process if there was a panic. Only one thread says the last words. Any other one
    /// waits here for the end.
    pub(crate) fn end_if_panicked(&self) {
        let _ending = self.ending.lock();
        if let Some(last_words) = self.last_words() {
            exit(&last_words);
        }
    }
}

/// The last words about a failure with which the node cannot go on.
pub(crate) fn last_words(why: &str) -> String {
    format!("fatal runtime error: {why}\n")
}

fn exit(last_words: &str) -> ! {
    logs::flush_logging(last_words);
    std::process::exit(2)
}

#[cfg(test)]
mod tests {
    use zenon_common::fs_lock::ScratchDir;

    use super::*;
    use crate::config::config_from_json;
    use crate::controller::tests::quiet_config;

    /// Whether that is a panic or another failure, and whether there is a node already.
    #[test]
    fn the_first_failure_is_the_cause() {
        let dir = ScratchDir::new("zenon-app-crash").unwrap();
        let config = config_from_json(&quiet_config(&dir)).unwrap();
        let crash = Crash::default();
        crash.line_is_written();
        assert_eq!(crash.last_words(), None);
        assert_eq!(crash.tell("a panic"), Told::NoNode);
        assert_eq!(crash.tell("another one"), Told::Again);
        let node = Node::new(config.clone()).unwrap();
        crash.watch(&node);
        assert!(node.halted().is_cancelled());
        assert_eq!(node.fatal_error().as_deref(), Some("a panic"));
        assert_eq!(crash.last_words(), Some(last_words("a panic")));
        drop(node);

        crash.forget();
        crash.line_is_written();
        let node = Node::new(config).unwrap();
        crash.watch(&node);
        assert!(!node.halted().is_cancelled());
        node.fatal_state().unwrap().panicked("no panic");
        assert_eq!(crash.last_words(), None);
        assert_eq!(crash.tell("a panic of the stop"), Told::Halts);
        assert_eq!(crash.last_words(), Some(last_words("no panic")));
        assert_eq!(node.fatal_error().as_deref(), Some("no panic"));
    }

    /// A panic can come when the node has stopped, for whatever reason.
    #[test]
    fn nobody_stops_a_node_that_is_over() {
        let dir = ScratchDir::new("zenon-app-crash").unwrap();
        let config = config_from_json(&quiet_config(&dir)).unwrap();
        for failure in [None, Some("no panic")] {
            let crash = Crash::default();
            crash.line_is_written();
            let node = Node::new(config.clone()).unwrap();
            let watching = crash.watch_while(&node);
            if let Some(failure) = failure {
                node.fatal_state().unwrap().panicked(failure);
            }
            drop(watching);
            drop(node);
            assert_eq!(crash.last_words(), None);
            assert_eq!(crash.tell("a panic"), Told::NoNode);
            assert_eq!(crash.tell("another one"), Told::Again);
            let first = failure.unwrap_or("a panic");
            assert_eq!(crash.last_words(), Some(last_words(first)));
        }
    }

    /// A node can stop faster than the thread that panicked writes where that was.
    #[test]
    fn the_last_words_wait_for_the_line_of_the_panic() {
        let crash = Crash::default();
        crash.tell("a panic");
        thread::scope(|all| {
            let last = all.spawn(|| crash.last_words());
            thread::sleep(Duration::from_millis(20));
            assert!(!last.is_finished());
            crash.line_is_written();
            assert_eq!(last.join().unwrap(), Some(last_words("a panic")));
        });

        // But not for ever.
        let crash = Crash::default();
        crash.tell("a panic");
        let start = Instant::now();
        assert_eq!(crash.last_words(), Some(last_words("a panic")));
        assert!(start.elapsed() >= LINE_LIMIT);
    }
}
