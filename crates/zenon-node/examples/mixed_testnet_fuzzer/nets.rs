//! Networks beside the six validators, made from copies of their chains.
//!
//! A side node gets the chain of a stopped validator and only the peers that it is told, so a net
//! of side nodes knows nothing of any other node. Three of them continue the same chain with the
//! same six producer keys on Go nodes, on Rust nodes and on a mix; pairs of them show that a node
//! can take a chain from only the other kind.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::json;
use zenon_common::encoding::hex::encode_hex;
use zenon_p2p::modern::backend::peer_id_from_ecdsa;

use crate::cluster::{
    deterministic_secp_key, enode_pubkey_hex, MixedCluster, NodeImpl, KEYFILE_PASSWORD,
};
use crate::rpc_client::RpcClient;
use crate::shim::{Context, Result};

/// The databases of a chain, as directories below the data directory.
const CHAIN_DIRS: [&str; 3] = ["nom", "consensus", "cache"];

/// How a node of the harness is configured.
pub struct NodeConfig<'a> {
    pub name: &'a str,
    pub data_dir: &'a Path,
    pub genesis: &'a Path,
    pub ports: [u16; 3],
    pub seeders: &'a [String],
    pub bootstrap: &'a [String],
    pub min_connected: usize,
    /// `""` leaves the choice to the node.
    pub backend: &'a str,
    /// Address (also the name of the key file) of the producer.
    pub producer: Option<&'a str>,
    pub log_level: &'a str,
}

impl NodeConfig<'_> {
    /// Writes `config.json` into the data directory.
    pub fn write(&self) -> Result<()> {
        let [p2p, http, ws] = self.ports;
        let mut cfg = json!({
            "DataPath": self.data_dir.to_string_lossy(),
            "WalletPath": self.data_dir.join("wallet").to_string_lossy(),
            "GenesisFile": self.genesis.to_string_lossy(),
            "Name": self.name,
            "LogLevel": self.log_level,
            "RPC": {
                "EnableHTTP": true,
                "EnableWS": true,
                "HTTPHost": "127.0.0.1",
                "HTTPPort": http,
                "WSHost": "127.0.0.1",
                "WSPort": ws,
                "Endpoints": [],
                "HTTPCors": ["*"],
                "HTTPVirtualHosts": ["*"],
                "WSOrigins": ["*"]
            },
            "Net": {
                "ListenHost": "127.0.0.1",
                "ListenPort": p2p,
                "MinPeers": 0,
                "MinConnectedPeers": self.min_connected,
                "MaxPeers": 60,
                "MaxPendingPeers": 20,
                "Seeders": self.seeders,
                "BootstrapPeers": self.bootstrap,
                "NATPortMap": false
            }
        });
        if !self.backend.is_empty() {
            cfg["Net"]["P2PBackend"] = json!(self.backend);
        }
        if let Some(address) = self.producer {
            cfg["Producer"] = json!({
                "Address": address,
                "Index": 0,
                "KeyFilePath": address,
                "Password": KEYFILE_PASSWORD
            });
        }
        fs::write(
            self.data_dir.join("config.json"),
            serde_json::to_string_pretty(&cfg)?,
        )?;
        Ok(())
    }
}

/// Starts `binary` on the configuration in `data_dir`, with its output appended to `log`.
pub fn spawn_node(binary: &Path, data_dir: &Path, log: &Path) -> Result<Child> {
    let out = File::options()
        .create(true)
        .append(true)
        .open(log)
        .with_context(|| format!("open log {log:?}"))?;
    let err = out.try_clone()?;
    Command::new(binary)
        .arg("--data")
        .arg(data_dir)
        .arg("--config")
        .arg(data_dir.join("config.json"))
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err))
        .spawn()
        .with_context(|| format!("spawn {binary:?} on {data_dir:?}"))
}

/// Asks the processes to end, all at once, and waits. A process that is still there after 20 s is
/// killed and named in the result.
pub fn end_all(mut children: Vec<(String, Child)>) -> Vec<String> {
    children.retain_mut(|(_, c)| !matches!(c.try_wait(), Ok(Some(_))));
    for (_, c) in &children {
        let _ = Command::new("kill")
            .args(["-TERM", &c.id().to_string()])
            .status();
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut late = Vec::new();
    for (name, mut c) in children {
        while !matches!(c.try_wait(), Ok(Some(_))) {
            if Instant::now() > deadline {
                let _ = c.kill();
                let _ = c.wait();
                late.push(name);
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    late
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from).with_context(|| format!("read {from:?}"))? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target).with_context(|| format!("copy {:?}", entry.path()))?;
        }
    }
    Ok(())
}

/// Copies the chain of a node that does not run into another data directory.
pub fn copy_chain(from: &Path, to: &Path) -> Result<()> {
    for dir in CHAIN_DIRS {
        if from.join(dir).exists() {
            copy_dir(&from.join(dir), &to.join(dir))?;
        }
    }
    Ok(())
}

/// A node that belongs to one phase. It is killed when it goes out of scope.
pub struct SideNode {
    pub name: String,
    pub kind: NodeImpl,
    pub data_dir: PathBuf,
    pub log: PathBuf,
    pub ports: [u16; 3],
    pub enode: String,
    pub multiaddr: String,
    pub producer: Option<String>,
    pub rpc: RpcClient,
    binary: PathBuf,
    genesis: PathBuf,
    child: Option<Child>,
}

impl Drop for SideNode {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl SideNode {
    /// Writes the configuration for the given peers.
    pub fn configure(&self, peers: &[&SideNode], backend: &str) -> Result<()> {
        let seeders: Vec<String> = peers.iter().map(|p| p.enode.clone()).collect();
        let bootstrap: Vec<String> = peers.iter().map(|p| p.multiaddr.clone()).collect();
        self.configure_with(&seeders, &bootstrap, backend)
    }

    pub fn configure_with(
        &self,
        seeders: &[String],
        bootstrap: &[String],
        backend: &str,
    ) -> Result<()> {
        NodeConfig {
            name: &self.name,
            data_dir: &self.data_dir,
            genesis: &self.genesis,
            ports: self.ports,
            seeders,
            bootstrap,
            min_connected: bootstrap.len().max(seeders.len()).min(3),
            backend,
            producer: self.producer.as_deref(),
            log_level: "info",
        }
        .write()
    }

    /// Lets the node begin with another genesis than the validators have.
    pub fn use_genesis(&mut self, path: &Path) {
        self.genesis = path.to_owned();
    }

    pub fn start(&mut self) -> Result<()> {
        self.child = Some(spawn_node(&self.binary, &self.data_dir, &self.log)?);
        Ok(())
    }

    pub fn is_running(&mut self) -> bool {
        self.child
            .as_mut()
            .is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    }

    /// `znnd rollback --height <target>` on this node, which does not run. Returns what it prints.
    pub fn rollback(&self, target: u64) -> Result<String> {
        roll_back(
            &self.binary,
            &self.data_dir,
            &["--height", &target.to_string()],
        )
    }

    /// The node for [`MixedCluster::assert_same_state`].
    pub fn stopped(&self) -> (String, NodeImpl, PathBuf) {
        (self.name.clone(), self.kind, self.data_dir.clone())
    }
}

/// Ends `nodes` together.
pub fn stop_nodes<'a>(nodes: impl IntoIterator<Item = &'a mut SideNode>) -> Vec<String> {
    end_all(
        nodes
            .into_iter()
            .filter_map(|n| n.child.take().map(|c| (n.name.clone(), c)))
            .collect(),
    )
}

/// Runs `znnd rollback` with `args` and returns its standard output, with the data directory
/// written as `<data>`.
pub fn roll_back(binary: &Path, data_dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new(binary)
        .arg("--data")
        .arg(data_dir)
        .arg("--config")
        .arg(data_dir.join("config.json"))
        .arg("rollback")
        .args(args)
        .output()
        .with_context(|| format!("run {binary:?} rollback"))?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() {
        bail!(
            "{binary:?} rollback {args:?} on {data_dir:?} ended with {}: {text}{}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(text.replace(&*data_dir.to_string_lossy(), "<data>"))
}

impl MixedCluster {
    /// Makes a side node with an empty data directory. `slot` chooses its ports: ten above those
    /// of the slot before, the first after the validators.
    pub fn side_node(
        &self,
        name: &str,
        kind: NodeImpl,
        slot: u16,
        producer: Option<usize>,
    ) -> Result<SideNode> {
        let data_dir = self.work_dir.join(name);
        if data_dir.exists() {
            fs::remove_dir_all(&data_dir)?;
        }
        let wallet = data_dir.join("wallet");
        fs::create_dir_all(&wallet)?;
        let key = deterministic_secp_key(name, 0);
        fs::write(
            data_dir.join("network-private-key"),
            encode_hex(&key.to_bytes()),
        )?;
        let producer = match producer {
            Some(i) => {
                let v = &self.nodes[i];
                fs::copy(
                    v.data_dir.join("wallet").join(&v.producer_keyfile_name),
                    wallet.join(&v.producer_keyfile_name),
                )?;
                Some(v.producer_keyfile_name.clone())
            }
            None => None,
        };
        let p2p = self.base_port + 60 + slot * 10;
        let ports = [p2p, p2p + 1, p2p + 2];
        let peer_id = peer_id_from_ecdsa(&key);
        Ok(SideNode {
            name: name.to_owned(),
            kind,
            log: self.work_dir.join(format!("{name}.log")),
            ports,
            enode: format!("enode://{}@127.0.0.1:{p2p}", enode_pubkey_hex(&key)),
            multiaddr: format!("/ip4/127.0.0.1/tcp/{p2p}/p2p/{peer_id}"),
            producer,
            rpc: RpcClient::new(name, ports[1], ports[2]),
            binary: match kind {
                NodeImpl::Go => self.go_bin.clone(),
                NodeImpl::Rust => self.rs_bin.clone(),
            },
            genesis: self.genesis_path.clone(),
            data_dir,
            child: None,
        })
    }
}

/// The value of `line` (`"consensus:"`) in the output of `znnd rollback`.
pub fn rollback_line(text: &str, line: &str) -> String {
    text.lines()
        .find_map(|l| l.trim().strip_prefix(line))
        .unwrap_or_default()
        .trim()
        .to_owned()
}
