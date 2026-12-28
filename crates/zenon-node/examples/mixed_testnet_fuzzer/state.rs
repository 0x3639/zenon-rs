//! The state of nodes that do not run, entry by entry.
//!
//! The RPC answers show what a client can see. The state after the last momentum is more than
//! that: every balance, every mailbox, every contract variable, under its key. Both kinds of nodes
//! write it to a text file (`<height> <hash>`, then `<hex key> <hex value>` in key order), and the
//! files have to be the same.

use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use zenon_common::encoding::hex::encode_hex;
use zenon_common::storage::KvRead;
use zenon_store::{StoreConfig, UnchangedStore};

use crate::cluster::{MixedCluster, NodeImpl};
use crate::shim::{Context, Result};

/// Entries that a difference shows at most.
const SHOWN: usize = 8;

/// A stopped node: its name, its kind and its data directory.
pub type Stopped = (String, NodeImpl, PathBuf);

fn dump_rust(data_dir: &Path, to: &Path) -> Result<()> {
    let store = UnchangedStore::open(&data_dir.join("nom"), StoreConfig::default())?
        .ok_or_else(|| anyhow!("no store in {data_dir:?}"))?;
    let view = store.view()?;
    let at = store.frontier();
    let mut w = BufWriter::new(File::create(to)?);
    writeln!(w, "{} {}", at.height, at.hash)?;
    for entry in view.iter_prefix(&[])? {
        let (key, value) = entry?;
        writeln!(
            w,
            "{} {}",
            encode_hex(key.as_ref()),
            encode_hex(value.as_ref())
        )?;
    }
    w.flush()?;
    Ok(())
}

fn dump_go(statedump: &Path, data_dir: &Path, to: &Path) -> Result<()> {
    let out = Command::new(statedump)
        .arg(data_dir)
        .stdout(Stdio::from(File::create(to)?))
        .stderr(Stdio::piped())
        .output()
        .with_context(|| format!("run {statedump:?}"))?;
    if !out.status.success() {
        bail!(
            "{statedump:?} {data_dir:?}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// What differs between two dumps: the first line, and the entries that only one of them has.
struct Difference {
    entries: usize,
    /// Differing entries in all, and the first of them.
    differing: usize,
    shown: Vec<String>,
}

fn split(line: &str) -> (&str, &str) {
    line.split_once(' ').unwrap_or((line, ""))
}

/// Compares two dumps in one pass; both are in key order.
fn compare_files(a: &Path, b: &Path) -> Result<Difference> {
    let mut left = BufReader::new(File::open(a)?).lines();
    let mut right = BufReader::new(File::open(b)?).lines();
    let (first_a, first_b) = (left.next().transpose()?, right.next().transpose()?);
    if first_a.is_none() || first_a != first_b {
        bail!("{a:?} is at {first_a:?}, {b:?} is at {first_b:?}");
    }
    let mut d = Difference {
        entries: 0,
        differing: 0,
        shown: Vec::new(),
    };
    let (mut x, mut y) = (left.next().transpose()?, right.next().transpose()?);
    loop {
        let order = match (&x, &y) {
            (None, None) => return Ok(d),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (Some(l), Some(r)) => split(l).0.cmp(split(r).0),
        };
        d.entries += 1;
        if order != std::cmp::Ordering::Equal || x != y {
            d.differing += 1;
            if d.shown.len() < SHOWN {
                d.shown.push(match order {
                    std::cmp::Ordering::Less => {
                        format!("only the first has {}", x.as_deref().unwrap_or(""))
                    }
                    std::cmp::Ordering::Greater => {
                        format!("only the second has {}", y.as_deref().unwrap_or(""))
                    }
                    std::cmp::Ordering::Equal => {
                        let (l, r) = (x.as_deref().unwrap_or(""), y.as_deref().unwrap_or(""));
                        format!("{}: {} against {}", split(l).0, split(l).1, split(r).1)
                    }
                });
            }
        }
        if order != std::cmp::Ordering::Greater {
            x = left.next().transpose()?;
        }
        if order != std::cmp::Ordering::Less {
            y = right.next().transpose()?;
        }
    }
}

impl MixedCluster {
    /// Compares the whole state of `nodes`, which do not run and are at the same momentum. The
    /// files stay in the work directory as `state_<label>_<node>.txt` only if they differ.
    pub fn assert_same_state(&mut self, phase: &str, label: &str, nodes: &[Stopped]) -> Result<()> {
        let mut files = Vec::new();
        for (name, kind, data_dir) in nodes {
            let to = self.work_dir.join(format!("state_{label}_{name}.txt"));
            match kind {
                NodeImpl::Go => dump_go(&self.go_statedump, data_dir, &to)?,
                NodeImpl::Rust => dump_rust(data_dir, &to)?,
            }
            files.push(to);
        }
        let mut entries = 0;
        let mut same = true;
        for (i, other) in files.iter().enumerate().skip(1) {
            let d = compare_files(&files[0], other)?;
            entries = d.entries;
            if d.differing > 0 {
                same = false;
                self.record_finding(
                    "CRITICAL",
                    phase,
                    format!(
                        "The state of {} and {} differs ({label})",
                        nodes[0].0, nodes[i].0
                    ),
                    format!(
                        "{} of {} entries: {} (files {:?} and {other:?})",
                        d.differing,
                        d.entries,
                        d.shown.join("; "),
                        files[0]
                    ),
                );
            }
        }
        if same {
            for f in &files {
                let _ = std::fs::remove_file(f);
            }
            println!(
                "  [SAME] State of {} ({label}): {entries} entries, equal byte for byte.",
                nodes
                    .iter()
                    .map(|n| n.0.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        Ok(())
    }
}
