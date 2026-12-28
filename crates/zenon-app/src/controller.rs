#![forbid(unsafe_code)]

//! The node that a host process runs through [`crate::libznn`] (go-zenon-v1
//! `cmd/libznn/controller.go`). Nothing here ends the host process or reads its arguments.

use std::fmt;
use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex as AsyncMutex;
use tokio::task::JoinHandle;
use zenon_common::go_fmt::go_trim_space;
use zenon_common::logs;
use zenon_common::sync::Mutex;
use zenon_node::node::{Config, Node};

use crate::config::{config_from_json, load_config};
use crate::flags::parse_root_flags;

/// What [`Controller::stop`] prints when a node was running.
const STOPPED: &str = "znnd successfully stopped\n";

/// Runs at most one node at a time.
pub struct Controller {
    /// Locked while a node starts or stops, so that the next call finds it running or gone.
    active: AsyncMutex<Option<Active>>,
    stdout: Mutex<Box<dyn Write + Send>>,
    stderr: Mutex<Box<dyn Write + Send>>,
}

struct Active {
    node: Arc<Node>,
    /// Runs [`Controller::stop_on_fatal`].
    watcher: JoinHandle<()>,
}

impl Controller {
    /// A controller without a node that prints to `stdout` and `stderr`.
    pub fn new(
        stdout: impl Write + Send + 'static,
        stderr: impl Write + Send + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            active: AsyncMutex::new(None),
            stdout: Mutex::new(Box::new(stdout)),
            stderr: Mutex::new(Box::new(stderr)),
        })
    }

    /// Prints one line of the library.
    pub(crate) fn say(&self, line: fmt::Arguments<'_>) {
        // A host without a stderr has nowhere to be told.
        let _ = writeln!(self.stderr.lock(), "libznn: {line}");
    }

    /// Waits until everything is written, but not forever if nobody reads it: the host may end next.
    pub(crate) fn flush(&self) {
        let _ = self.stderr.lock().flush();
    }

    /// Says why no node runs. The answer to the host is `1`.
    fn refuse(&self, why: fmt::Arguments<'_>) -> i32 {
        self.say(why);
        self.flush();
        1
    }

    /// Says why `node` could not go on, whenever that was, if it was so.
    fn say_if_fatal(&self, node: &Node) {
        if node.halted().is_cancelled() {
            let err = node.fatal_error().unwrap_or_default();
            self.say(format_args!(
                "fatal runtime node error; stopping node: {err}"
            ));
        }
    }

    /// Starts a node with the configuration in the default data directory (`RunDefault`). Returns
    /// `0`, or `1` when it did not start or another one is running.
    pub async fn run_default(self: &Arc<Self>) -> i32 {
        let no_flags = parse_root_flags::<_, String>([]).expect("nothing to parse");
        match load_config(&no_flags) {
            Ok(cfg) => self.start(cfg).await,
            Err(err) => self.refuse(format_args!("load default config: {err}")),
        }
    }

    /// Starts a node with the configuration `json`, in which everything missing has its default
    /// (`RunWithConfigJSON`). Returns the same as [`Self::run_default`].
    pub async fn run_with_config_json(self: &Arc<Self>, json: &[u8]) -> i32 {
        if go_trim_space(json).is_empty() {
            return 1;
        }
        match config_from_json(json) {
            Ok(cfg) => self.start(cfg).await,
            Err(err) => self.refuse(format_args!("invalid config JSON: {err}")),
        }
    }

    async fn start(self: &Arc<Self>, cfg: Config) -> i32 {
        let mut active = self.active.lock().await;
        if active.is_some() {
            return 1;
        }
        logs::init_logging(&cfg.log_level);
        match Node::new(cfg) {
            Ok(node) => self.start_node(&mut active, node).await,
            Err(err) => self.refuse(format_args!("node start failed: {err}")),
        }
    }

    async fn start_node(self: &Arc<Self>, active: &mut Option<Active>, node: Arc<Node>) -> i32 {
        if let Err(err) = node.start().await {
            let _ = node.stop().await;
            self.say_if_fatal(&node);
            return self.refuse(format_args!("node start failed: {err}"));
        }
        let watcher = tokio::spawn(Arc::clone(self).stop_on_fatal(Arc::clone(&node)));
        *active = Some(Active { node, watcher });
        0
    }

    /// Stops `node` once it cannot go on, and makes room for another one.
    async fn stop_on_fatal(self: Arc<Self>, node: Arc<Node>) {
        node.halted().cancelled().await;
        let mut active = self.active.lock().await;
        // Whoever stopped it before may have started the next one.
        if !matches!(&*active, Some(active) if Arc::ptr_eq(&active.node, &node)) {
            return;
        }
        *active = None;
        self.say_if_fatal(&node);
        if let Err(err) = node.stop().await {
            self.say(format_args!("node stop error after fatal error: {err}"));
        }
        until_released(node).await;
        self.flush();
    }

    /// Stops the node and returns when it is gone (`Stop`). Without a node it does nothing.
    pub async fn stop(&self) {
        let mut active = self.active.lock().await;
        let Some(Active { node, watcher }) = active.take() else {
            return;
        };
        watcher.abort();
        let _ = watcher.await;
        let stopped = node.stop().await;
        self.say_if_fatal(&node);
        if let Err(err) = stopped {
            self.say(format_args!("node stop error: {err}"));
        }
        until_released(node).await;
        self.flush();
        let mut stdout = self.stdout.lock();
        let _ = stdout.write_all(STOPPED.as_bytes());
        let _ = stdout.flush();
    }

    #[cfg(test)]
    async fn active_node(&self) -> Option<Arc<Node>> {
        let active = self.active.lock().await;
        active.as_ref().map(|active| Arc::clone(&active.node))
    }
}

/// Waits until nothing holds the stopped `node` any more: only then the next one finds the data
/// directory unlocked.
async fn until_released(node: Arc<Node>) {
    let held = Arc::downgrade(&node);
    drop(node);
    while held.strong_count() > 0 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;
    use std::io;

    use serde_json::{json, Value};
    use zenon_chain::{Chain, ChainError, Genesis};
    use zenon_common::fs_lock::ScratchDir;
    use zenon_common::logs::{with_logger, ChannelLogger, Level, LogRecord, LogSink};
    use zenon_common::time::RealClock;
    use zenon_common::types::HashHeight;
    use zenon_nom::MomentumTransaction;

    use super::*;

    /// What a controller printed. Only what is flushed is sure to be there when the host ends.
    #[derive(Clone, Default)]
    struct Printed {
        written: Vec<u8>,
        flushed: Arc<Mutex<Vec<u8>>>,
    }

    impl Printed {
        fn take(&self) -> String {
            String::from_utf8(std::mem::take(&mut self.flushed.lock())).unwrap()
        }
    }

    impl Write for Printed {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.written.write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flushed.lock().append(&mut self.written);
            Ok(())
        }
    }

    const FATAL: &str = "libznn: fatal runtime node error; stopping node: \n";

    fn controller() -> (Arc<Controller>, Printed, Printed) {
        let (stdout, stderr) = (Printed::default(), Printed::default());
        let controller = Controller::new(stdout.clone(), stderr.clone());
        (controller, stdout, stderr)
    }

    /// A node of a small network that talks to nobody.
    pub(crate) fn quiet_config(dir: &ScratchDir) -> Vec<u8> {
        let genesis = include_str!("../../zenon-genesis/tests/fixtures/devnet_genesis.json");
        std::fs::write(dir.path().join("genesis.json"), genesis).unwrap();
        let config = json!({
            "GenesisFile": dir.path().join("genesis.json"),
            "DataPath": dir.path().join("d"),
            "RPC": {"EnableHTTP": false, "EnableWS": false},
            "Net": {"ListenHost": "127.0.0.1", "ListenPort": 0, "Seeders": [], "PeerstoreDir": ""},
        });
        config.to_string().into_bytes()
    }

    /// A momentum on top of the frontier of `chain`.
    fn next_momentum(chain: &Chain) -> MomentumTransaction {
        let store = chain.get_frontier_momentum_store().unwrap();
        let frontier = store.get_frontier_momentum().unwrap().unwrap();
        let mut next = chain.get_genesis_transaction();
        next.changes = Some(Default::default());
        next.momentum.content = Default::default();
        next.momentum.previous_hash = frontier.hash;
        next.momentum.height = frontier.height + 1;
        next.momentum.timestamp_unix = frontier.timestamp_unix + 10;
        next.momentum.hash = next.momentum.compute_hash();
        next
    }

    /// Puts a momentum into the chain of `node` that is not on disk yet.
    pub(crate) fn add_momentum(node: &Node) -> HashHeight {
        let chain = node.zenon().unwrap().chain();
        let next = next_momentum(&chain);
        let added = next.momentum.identifier();
        let insert = chain.acquire_insert("an import");
        chain.add_momentum_transaction(&insert, next).unwrap();
        added
    }

    /// Moves the directory away into which the node in `dir` writes, or back.
    pub(crate) fn lose_disk(dir: &ScratchDir, lost: bool) {
        let nom = dir.path().join("d/nom");
        let (here, away) = (nom.join("write_once"), nom.join("away"));
        let (from, to) = if lost { (here, away) } else { (away, here) };
        std::fs::rename(from, to).unwrap();
    }

    /// Whether a node ends for a write that failed, and says why it did.
    pub(crate) fn is_failed_write(why: &str) -> bool {
        // Windows has another error for a missing file than for a missing directory.
        let missing = std::fs::File::open("no such directory/file").unwrap_err();
        why.starts_with(
            "the chain could not be stored, can't continue: \
             chain: canonical state uncertain after failed rollback\n",
        ) && why.contains(&missing.to_string())
    }

    /// How a pillar comes to lose its chain.
    #[derive(Clone, Copy, Debug)]
    pub(crate) enum Loss {
        /// Its own momentum is in the chain, but not the last one of its cache.
        NotCached,
        /// An import before its momentum left the chain in an unknown state.
        FailedImport,
    }

    /// Lets the pillar of `node` make two momentums, the first of which is lost with the chain.
    /// Returns why the node cannot go on, as its only line of level `crit` says it.
    pub(crate) fn lose_chain(node: &Node, how: Loss) -> String {
        #[derive(Default)]
        struct Crit(Mutex<Vec<LogRecord>>);
        impl LogSink for Crit {
            fn on_record(&self, record: &LogRecord) {
                self.0.lock().push(record.clone());
            }
        }

        let zenon = node.zenon().unwrap();
        let chain = zenon.chain();
        let own = next_momentum(&chain);
        let crit = Arc::new(Crit::default());
        let sink = Arc::clone(&crit) as Arc<dyn LogSink>;
        with_logger(
            ChannelLogger::with_sink(Level::Crit, Arc::new(RealClock), sink),
            || {
                if let Loss::FailedImport = how {
                    let cause = ChainError::Other("half a rollback".into());
                    chain.halt(&chain.acquire_insert("an import"), &cause);
                }
                for _ in 0..2 {
                    // The cache of the chain has another momentum than this one, so it is not stored.
                    zenon
                        .broadcaster()
                        .create_momentum(&|_| Some((own.clone(), Default::default())));
                }
            },
        );
        let crit = crit.0.lock();
        assert_eq!(crit.len(), 1, "{how:?}: {crit:?}");
        let fields: HashMap<_, _> = crit[0].fields.iter().cloned().collect();
        format!("{}: {}", fields["fatal"], fields["reason"])
    }

    async fn until_no_node_runs(controller: &Controller) {
        let gone = async {
            while controller.active_node().await.is_some() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(60), gone)
            .await
            .expect("the slot of the stopped node is free");
    }

    /// `tools/go-v1-cli` recorded what go-zenon-v1 answers and prints for configurations that start
    /// no node.
    #[tokio::test]
    async fn refused_configurations_are_answered_like_in_go_v1() {
        let recorded: Value =
            serde_json::from_str(include_str!("../tests/fixtures/go_v1_libznn.json")).unwrap();
        assert_eq!(recorded["stopped"], STOPPED);
        let cases = recorded["run_node_with_config"].as_array().unwrap();
        assert!(cases.len() > 5);
        for case in cases {
            let dir = ScratchDir::new("zenon-app-libznn").unwrap();
            std::fs::write(dir.path().join("file"), "").unwrap();
            // Windows paths need their backslashes doubled in JSON.
            let path = json!(dir.path()).to_string();
            let config = case["config"].as_str().unwrap();
            let config = config.replace("<D>", path.trim_matches('"'));
            let (controller, stdout, stderr) = controller();
            let code = controller.run_with_config_json(config.as_bytes()).await;
            assert_eq!(code, case["code"], "{config}");
            let want = case["stderr"].as_str().unwrap();
            let want = want.replace("<D>", &dir.path().to_string_lossy());
            if cfg!(unix) {
                assert_eq!(stderr.take(), want, "{config}");
            }
            assert!(controller.active_node().await.is_none(), "{config}");
            controller.stop().await;
            assert_eq!(stdout.take(), "", "{config}");
        }
    }

    /// `TestControllerRejectsEmptyBadJSONAndDoubleStart` and
    /// `TestControllerConcurrentStopAndRestartSerialization`.
    #[tokio::test]
    async fn one_node_runs_at_a_time() {
        let dir = ScratchDir::new("zenon-app-libznn").unwrap();
        let config = quiet_config(&dir);
        let (controller, stdout, stderr) = controller();

        assert_eq!(
            controller.run_with_config_json(&config).await,
            0,
            "{}",
            stderr.take()
        );
        let first = Arc::as_ptr(&controller.active_node().await.expect("a node"));
        assert_eq!(controller.run_with_config_json(&config).await, 1);
        let still = Arc::as_ptr(&controller.active_node().await.expect("a node"));
        assert_eq!(first, still);

        // The second call waits for the first, finds nothing to stop, and the new node finds the
        // data directory free.
        tokio::join!(controller.stop(), controller.stop());
        assert_eq!(stdout.take(), STOPPED);
        assert_eq!(
            controller.run_with_config_json(&config).await,
            0,
            "{}",
            stderr.take()
        );
        controller.stop().await;
        assert!(controller.active_node().await.is_none());
        assert_eq!(stdout.take(), STOPPED);
        assert_eq!(stderr.take(), "");
    }

    /// `TestControllerStopsServingOnFatalError`.
    #[tokio::test]
    async fn a_node_that_had_to_stop_makes_room_for_another() {
        let dir = ScratchDir::new("zenon-app-libznn").unwrap();
        let config = quiet_config(&dir);
        let (controller, stdout, stderr) = controller();
        assert_eq!(
            controller.run_with_config_json(&config).await,
            0,
            "{}",
            stderr.take()
        );
        let node = controller.active_node().await.expect("a node");
        node.halted().cancel();
        drop(node);

        until_no_node_runs(&controller).await;
        assert_eq!(stderr.take(), FATAL);
        controller.stop().await;
        assert_eq!(stdout.take(), "", "it was not stopped by the host");

        assert_eq!(
            controller.run_with_config_json(&config).await,
            0,
            "{}",
            stderr.take()
        );
        controller.stop().await;
        assert_eq!(stdout.take(), STOPPED);
    }

    /// Also when the node is starting or stopping anyway, the host learns that it could not go on.
    #[tokio::test]
    async fn a_failure_is_reported_whenever_it_comes() {
        let dir = ScratchDir::new("zenon-app-libznn").unwrap();
        let (controller, stdout, stderr) = controller();
        let mut config = config_from_json(&quiet_config(&dir)).unwrap();
        assert_eq!(controller.start(config.clone()).await, 0);
        let node = Arc::downgrade(&controller.active_node().await.unwrap());
        let halted = node.upgrade().unwrap().halted();
        let failure = async {
            // The watcher is gone, and `stop`, whose turn is first, waits for a step of the node.
            while node.strong_count() > 1 {
                tokio::task::yield_now().await;
            }
            halted.cancel();
        };
        tokio::join!(biased; controller.stop(), failure);
        assert_eq!(stdout.take(), STOPPED);
        assert_eq!(stderr.take(), FATAL);

        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        config.net.listen_port = i64::from(taken.local_addr().unwrap().port());
        let node = Node::new(config).unwrap();
        node.halted().cancel();
        assert_eq!(controller.start_node(&mut None, node).await, 1);
        let said = stderr.take();
        let failed = format!("{FATAL}libznn: node start failed: ");
        assert!(said.starts_with(&failed), "{said}");
    }

    /// The node of a pillar that loses its chain stops, or says so if it is being stopped, and the
    /// next one starts.
    #[tokio::test]
    async fn a_pillar_that_loses_its_chain_stops_its_node() {
        let dir = ScratchDir::new("zenon-app-libznn").unwrap();
        let config = quiet_config(&dir);
        let (controller, stdout, stderr) = controller();
        for how in [Loss::NotCached, Loss::FailedImport] {
            let said =
                |why: String| format!("libznn: fatal runtime node error; stopping node: {why}\n");
            let code = controller.run_with_config_json(&config).await;
            assert_eq!(code, 0, "{}", stderr.take());
            let why = lose_chain(&controller.active_node().await.unwrap(), how);
            until_no_node_runs(&controller).await;
            assert_eq!(stderr.take(), said(why));
            assert_eq!(stdout.take(), "", "it was not stopped by the host");

            let code = controller.run_with_config_json(&config).await;
            assert_eq!(code, 0, "{}", stderr.take());
            let node = Arc::downgrade(&controller.active_node().await.unwrap());
            let failure = async {
                // The watcher is gone, and `stop`, whose turn is first, waits for a step of the node.
                while node.strong_count() > 1 {
                    tokio::task::yield_now().await;
                }
                lose_chain(&node.upgrade().unwrap(), how)
            };
            let ((), why) = tokio::join!(biased; controller.stop(), failure);
            assert_eq!(stderr.take(), said(why));
            assert_eq!(stdout.take(), STOPPED);
        }
    }

    /// A momentum that is only written when the host stops the node, and can't be.
    #[tokio::test]
    async fn a_write_that_fails_in_the_stop_is_reported() {
        let dir = ScratchDir::new("zenon-app-libznn").unwrap();
        let config = quiet_config(&dir);
        let (controller, stdout, stderr) = controller();
        for disk_fails in [false, true] {
            let code = controller.run_with_config_json(&config).await;
            assert_eq!(code, 0, "{}", stderr.take());
            add_momentum(&controller.active_node().await.unwrap());
            if disk_fails {
                lose_disk(&dir, true);
            }
            controller.stop().await;
            assert_eq!(stdout.take(), STOPPED);
            let said = stderr.take();
            let mut lines = said.split_inclusive("libznn: ");
            if disk_fails {
                assert_eq!(lines.next(), Some("libznn: "));
                let why = lines.next().unwrap();
                let why = why.strip_prefix("fatal runtime node error; stopping node: ");
                assert!(why.is_some_and(is_failed_write), "{said}");
            } else {
                assert_eq!(said, "");
            }
        }
    }

    /// `stopOnFatal`: the node that failed may be stopped already, and the next one started.
    #[tokio::test]
    async fn a_failure_stops_no_other_node() {
        let (dir, other) = (
            ScratchDir::new("zenon-app-libznn").unwrap(),
            ScratchDir::new("zenon-app-libznn").unwrap(),
        );
        let (controller, stdout, stderr) = controller();
        let config = quiet_config(&dir);
        assert_eq!(controller.run_with_config_json(&config).await, 0);
        let failed = Node::new(config_from_json(&quiet_config(&other)).unwrap()).unwrap();
        failed.halted().cancel();
        Arc::clone(&controller).stop_on_fatal(failed).await;
        assert!(controller.active_node().await.is_some());
        controller.stop().await;
        assert_eq!(stdout.take(), STOPPED);
        assert_eq!(stderr.take(), "");
    }
}
