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

    /// Starts a node with the configuration in the default data directory (`RunDefault`). Returns
    /// `0`, or `1` when it did not start or another one is running.
    pub async fn run_default(self: &Arc<Self>) -> i32 {
        let no_flags = parse_root_flags::<_, String>([]).expect("nothing to parse");
        match load_config(&no_flags) {
            Ok(cfg) => self.start(cfg).await,
            Err(err) => {
                self.say(format_args!("load default config: {err}"));
                1
            }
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
            Err(err) => {
                self.say(format_args!("invalid config JSON: {err}"));
                1
            }
        }
    }

    async fn start(self: &Arc<Self>, cfg: Config) -> i32 {
        let mut active = self.active.lock().await;
        if active.is_some() {
            return 1;
        }
        logs::init_logging(&cfg.log_level);
        let started = async {
            let node = Node::new(cfg)?;
            if let Err(err) = node.start().await {
                let _ = node.stop().await;
                return Err(err);
            }
            Ok(node)
        };
        let node = match started.await {
            Ok(node) => node,
            Err(err) => {
                self.say(format_args!("node start failed: {err}"));
                return 1;
            }
        };
        let watcher = tokio::spawn(Arc::clone(self).stop_on_fatal(Arc::clone(&node)));
        *active = Some(Active { node, watcher });
        0
    }

    /// Stops `node` once it cannot go on, and makes room for another one.
    async fn stop_on_fatal(self: Arc<Self>, node: Arc<Node>) {
        let Some(halted) = node.zenon().ok().and_then(|zenon| zenon.halted()) else {
            return;
        };
        halted.cancelled().await;
        let mut active = self.active.lock().await;
        *active = None;
        self.say(format_args!(
            "fatal runtime node error; stopping node: {}",
            node.fatal_error().unwrap_or_default()
        ));
        if let Err(err) = node.stop().await {
            self.say(format_args!("node stop error after fatal error: {err}"));
        }
        until_released(node).await;
    }

    /// Stops the node and returns when it is gone (`Stop`). Without a node it does nothing.
    pub async fn stop(&self) {
        let mut active = self.active.lock().await;
        let Some(Active { node, watcher }) = active.take() else {
            return;
        };
        watcher.abort();
        let _ = watcher.await;
        if let Err(err) = node.stop().await {
            self.say(format_args!("node stop error: {err}"));
        }
        until_released(node).await;
        logs::flush_logging("");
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
    use std::io;

    use serde_json::{json, Value};
    use zenon_common::fs_lock::ScratchDir;

    use super::*;

    /// What a controller printed.
    #[derive(Clone, Default)]
    struct Printed(Arc<Mutex<Vec<u8>>>);

    impl Printed {
        fn take(&self) -> String {
            String::from_utf8(std::mem::take(&mut self.0.lock())).unwrap()
        }
    }

    impl Write for Printed {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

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
        node.zenon().unwrap().halted().unwrap().cancel();
        drop(node);

        let gone = async {
            while controller.active_node().await.is_some() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(60), gone)
            .await
            .expect("the slot of the stopped node is free");
        assert_eq!(
            stderr.take(),
            "libznn: fatal runtime node error; stopping node: \n"
        );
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
}
