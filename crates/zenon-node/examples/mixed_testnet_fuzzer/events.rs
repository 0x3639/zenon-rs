//! Whole-text comparison of what the nodes push over WebSocket.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use zenon_common::types::Address;
use zenon_node::rpc::transport::ws::{self, Message};

use crate::cluster::MixedCluster;
use crate::compare::{first_difference, quiet_frontier};
use crate::rpc_client::RpcClient;
use crate::shim::Result;

/// Largest WebSocket message that the recorder takes.
const MAX_MESSAGE: usize = 64 * 1024 * 1024;

/// The texts of one stream, in the order in which they came.
type Texts = BTreeMap<String, Vec<String>>;

/// Subscribes to every stream of some nodes and keeps every text they push.
pub struct Recorder {
    rpcs: Vec<RpcClient>,
    stop: watch::Sender<bool>,
    tasks: Vec<JoinHandle<Result<Texts>>>,
}

/// Subscribes to `streams` at `url` and records until `stop` says so. It answers the pings of the
/// node, which ends the connection of a client that it does not hear. Each node invents its own
/// subscription ids, so the text holds the name of the stream instead.
async fn record(
    url: String,
    streams: Vec<Vec<String>>,
    mut stop: watch::Receiver<bool>,
    ready: tokio::sync::oneshot::Sender<()>,
) -> Result<Texts> {
    let mut conn = ws::connect(&url, &[], MAX_MESSAGE)
        .await
        .map_err(|e| anyhow!("connect to {url}: {e}"))?;
    let mut ids: Vec<(String, String)> = Vec::new();
    let mut texts = Texts::new();
    for (i, params) in streams.iter().enumerate() {
        let request =
            json!({ "jsonrpc": "2.0", "id": i, "method": "ledger.subscribe", "params": params });
        conn.send(Message::Text(request.to_string().into_bytes()))
            .await?;
        let label = params.join(" ");
        let id = loop {
            match timeout(Duration::from_secs(10), conn.recv()).await {
                Ok(Some(Ok(Message::Text(t)))) => {
                    let text = String::from_utf8_lossy(&t).into_owned();
                    let v: Value = serde_json::from_str(&text)?;
                    if v.get("id").and_then(Value::as_u64) != Some(i as u64) {
                        // A push of a stream that was subscribed to before.
                        keep(&mut texts, &ids, &text);
                        continue;
                    }
                    match v.get("result").and_then(Value::as_str) {
                        Some(id) => break id.to_owned(),
                        None => bail!("{url} refuses the subscription {label}: {text}"),
                    }
                }
                Ok(Some(Ok(Message::Ping(p)))) => conn.send(Message::Pong(p)).await?,
                Ok(Some(Ok(_))) => {}
                other => bail!("{url} does not answer the subscription {label}: {other:?}"),
            }
        };
        ids.push((id, label.clone()));
        texts.entry(label).or_default();
    }
    let _ = ready.send(());
    loop {
        // A read that is given up can lose a part of a message, so only the end does that.
        let message = tokio::select! {
            _ = stop.changed() => return Ok(texts),
            message = conn.recv() => message,
        };
        match message {
            Some(Ok(Message::Text(t))) => keep(&mut texts, &ids, &String::from_utf8_lossy(&t)),
            Some(Ok(Message::Ping(p))) => conn.send(Message::Pong(p)).await?,
            Some(Ok(Message::Close(why))) => bail!("{url} ends the connection: {why:?}"),
            Some(Ok(_)) => {}
            Some(Err(e)) => bail!("{url}: {e}"),
            None => bail!("{url} closed the connection"),
        }
    }
}

fn keep(texts: &mut Texts, ids: &[(String, String)], text: &str) {
    match ids.iter().find(|(id, _)| text.contains(id.as_str())) {
        Some((id, label)) => texts
            .entry(label.clone())
            .or_default()
            .push(text.replace(id.as_str(), label)),
        None => texts
            .entry("without a subscription".to_owned())
            .or_default()
            .push(text.to_owned()),
    }
}

impl Recorder {
    /// Starts at a moment when all `rpcs` have the same frontier, with the streams of all momentums
    /// and all account blocks, and both address streams for each of `addresses`.
    pub async fn start(rpcs: Vec<RpcClient>, addresses: &[Address]) -> Result<Self> {
        let mut streams = vec![
            vec!["momentums".to_owned()],
            vec!["allAccountBlocks".to_owned()],
        ];
        for a in addresses {
            streams.push(vec!["accountBlocksByAddress".to_owned(), a.to_string()]);
            streams.push(vec![
                "unreceivedAccountBlocksByAddress".to_owned(),
                a.to_string(),
            ]);
        }
        quiet_frontier(&rpcs, Duration::from_secs(60)).await?;
        let (stop, stopped) = watch::channel(false);
        let mut tasks = Vec::new();
        let mut waits = Vec::new();
        for r in &rpcs {
            let (tx, rx) = tokio::sync::oneshot::channel();
            waits.push(rx);
            tasks.push(tokio::spawn(record(
                r.ws_url.clone(),
                streams.clone(),
                stopped.clone(),
                tx,
            )));
        }
        for w in waits {
            let _ = w.await; // a recorder that failed says so in `finish`
        }
        Ok(Self { rpcs, stop, tasks })
    }
}

impl MixedCluster {
    /// Ends the recording at a quiet moment. Every node has to have pushed the same texts in the
    /// same order on every stream.
    pub async fn assert_same_events(&mut self, phase: &str, recorder: Recorder) -> Result<()> {
        quiet_frontier(&recorder.rpcs, Duration::from_secs(60)).await?;
        tokio::time::sleep(Duration::from_millis(700)).await;
        let _ = recorder.stop.send(true);
        let mut all = Vec::new();
        for (r, t) in recorder.rpcs.iter().zip(recorder.tasks) {
            all.push((r.name.clone(), t.await??));
        }
        let (first_name, first) = &all[0];
        let count: usize = first.values().map(Vec::len).sum();
        if first
            .iter()
            .any(|(label, t)| t.is_empty() && !label.contains("ByAddress"))
        {
            bail!("{phase}: {first_name} pushed nothing on a stream: {first:?}");
        }
        let mut wrong = Vec::new();
        for (name, texts) in &all[1..] {
            for label in first
                .keys()
                .chain(texts.keys().filter(|k| !first.contains_key(*k)))
            {
                let none = Vec::new();
                let (a, b) = (
                    first.get(label).unwrap_or(&none),
                    texts.get(label).unwrap_or(&none),
                );
                if a == b {
                    continue;
                }
                let at = a
                    .iter()
                    .zip(b)
                    .position(|(x, y)| x != y)
                    .unwrap_or(a.len().min(b.len()));
                let empty = String::new();
                wrong.push(format!(
                    "{label}: {first_name} pushed {} texts, {name} {}; text {at} differs {}",
                    a.len(),
                    b.len(),
                    first_difference(a.get(at).unwrap_or(&empty), b.get(at).unwrap_or(&empty))
                ));
            }
        }
        println!(
            "  [SAME] {count} WebSocket texts on {} streams of {} nodes: {} streams differ.",
            first.len(),
            all.len(),
            wrong.len()
        );
        for w in wrong {
            self.record_finding("CRITICAL", phase, "The nodes push different texts", w);
        }
        Ok(())
    }
}
