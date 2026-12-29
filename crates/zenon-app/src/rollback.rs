#![forbid(unsafe_code)]

//! `znnd rollback` (go-zenon-v1 `parseRollbackArgs` and `runRollback` in `cmd/znnd/main.go`). The
//! rollback itself is [`zenon_node::node::rollback`].

use std::fmt;
use std::io::Write;
use std::time::{Duration, Instant};

use zenon_common::cancel::CancellationToken;
use zenon_common::go_fmt::go_quote;
use zenon_common::logs;
use zenon_node::node::rollback::{
    rollback, CacheAction, RollbackFailure, RollbackOptions, RollbackResult, RollbackTarget,
    DEFAULT_ROLLBACK_CHUNK_SIZE, MAX_ROLLBACK_CHUNK_SIZE,
};
use zenon_node::node::{default_node_config, Config};

use crate::cli::Answer;
use crate::config::read_config_file;
use crate::flags::{CONFIG_FILE_FLAG, DATA_PATH_FLAG, HELP_FLAG};
use crate::goflag::{FlagKind, FlagSet, FlagSpec, ParsedFlags};

const HEIGHT_FLAG: &str = "height";
const BLOCKS_FLAG: &str = "blocks";
const CHUNK_SIZE_FLAG: &str = "chunk-size";
const DRY_RUN_FLAG: &str = "dry-run";
const REBUILD_CACHE_FLAG: &str = "rebuild-cache";
const COMPACT_FLAG: &str = "compact";

fn flag_set() -> FlagSet {
    use FlagKind::{Bool, String, Uint64};
    FlagSet::new(vec![
        FlagSpec::new(HELP_FLAG, Bool, "false", "show help for rollback and exit")
            .with_aliases(&["h"]),
        FlagSpec::new(
            HEIGHT_FLAG,
            Uint64,
            "0",
            "target canonical momentum height to roll back to (>= 1; mutually exclusive with --blocks)",
        ),
        FlagSpec::new(
            BLOCKS_FLAG,
            Uint64,
            "0",
            "number of momentums to roll back from current frontier (> 0; mutually exclusive with --height)",
        ),
        FlagSpec::new(
            DATA_PATH_FLAG,
            String,
            "",
            "path to node data directory (overrides config.json DataPath)",
        ),
        FlagSpec::new(CONFIG_FILE_FLAG, String, "", "path to config.json"),
        FlagSpec::new(
            CHUNK_SIZE_FLAG,
            Uint64,
            DEFAULT_ROLLBACK_CHUNK_SIZE.to_string(),
            "momentums rolled back per atomic redb batch",
        ),
        FlagSpec::new(
            DRY_RUN_FLAG,
            Bool,
            "false",
            "validate rollback range and print plan without modifying database contents",
        ),
        FlagSpec::new(
            REBUILD_CACHE_FLAG,
            Bool,
            "false",
            "backfill a behind cache or rebuild an absent/non-poppable cache (including rollbacks beyond 100 blocks)",
        ),
        FlagSpec::new(
            COMPACT_FLAG,
            Bool,
            "false",
            "compact redb databases after rollback to reclaim disk space (uninterruptible once started)",
        ),
    ])
}

pub(crate) fn usage() -> String {
    format!(
        "Usage: znnd [--config FILE] [--data DIR] rollback [options]\n\
         \n\
         Roll back the local canonical chain (nom) offline to an earlier momentum height.\n\
         Stop any running znnd daemon for the target data directory first.\n\
         If interrupted, resume with --height <target> (avoid --blocks, which counts from the \
         intermediate frontier).\n\
         \n\
         Options:\n\
         {}",
        flag_set().print_defaults()
    )
}

/// The rollback that a command line asks for.
pub(crate) struct Request {
    config: Config,
    options: RollbackOptions,
}

/// Reads `args`, which come after `rollback`. The flags before it are `global`.
pub(crate) fn parse(global: &ParsedFlags, args: &[String]) -> Result<Request, Answer> {
    let misuse = |err: &dyn fmt::Display| Answer::misuse(format_args!("error: {err}"), &usage());
    let refuse = |reason: fmt::Arguments<'_>| Err(misuse(&reason));
    let flags = flag_set().parse(args.iter().cloned());
    let flags = flags.map_err(|err| misuse(&err))?;
    let first = flags.args().first().map(|arg| go_quote(arg));
    match first {
        Some(arg) if flags.bool(HELP_FLAG) => {
            return refuse(format_args!("unexpected argument {arg} after --help"));
        }
        None if flags.bool(HELP_FLAG) => return Err(Answer::text(usage())),
        Some(arg) => return refuse(format_args!("unexpected positional argument {arg}")),
        None => {}
    }

    let paths = [CONFIG_FILE_FLAG, DATA_PATH_FLAG];
    if let Some(name) = global.set_names().find(|name| !paths.contains(name)) {
        return refuse(format_args!(
            "global flag --{name} is not applicable to rollback"
        ));
    }
    for name in paths {
        if global.is_set(name) && flags.is_set(name) {
            return refuse(format_args!(
                "--{name} specified both before and after rollback"
            ));
        }
    }

    let (height, blocks) = (flags.uint64(HEIGHT_FLAG), flags.uint64(BLOCKS_FLAG));
    let target = match (flags.is_set(HEIGHT_FLAG), flags.is_set(BLOCKS_FLAG)) {
        (false, false) => return refuse(format_args!("either --height or --blocks is required")),
        (true, true) => {
            return refuse(format_args!("--height and --blocks are mutually exclusive"));
        }
        (true, false) if height == 0 => {
            return refuse(format_args!("--height must be >= 1 (height 1 is genesis)"));
        }
        (false, true) if blocks == 0 => return refuse(format_args!("--blocks must be > 0")),
        (true, false) => RollbackTarget::Height(height),
        (false, true) => RollbackTarget::Blocks(blocks),
    };
    let chunk_size = flags.uint64(CHUNK_SIZE_FLAG);
    if chunk_size == 0 {
        return refuse(format_args!("--chunk-size must be > 0"));
    }
    if chunk_size > MAX_ROLLBACK_CHUNK_SIZE {
        return refuse(format_args!(
            "--chunk-size {chunk_size} exceeds maximum {MAX_ROLLBACK_CHUNK_SIZE}"
        ));
    }

    // An empty path must not lead to the default directory: `--data "$UNSET"`.
    let path = |name| {
        let given = [global, &flags].into_iter().find(|set| set.is_set(name));
        let path = given.map(|set| set.string(name));
        match path {
            // Go `strings.TrimSpace`.
            Some(path) if path.trim().is_empty() => {
                Err(misuse(&format_args!("--{name} must not be empty")))
            }
            path => Ok(path),
        }
    };
    let file = path(CONFIG_FILE_FLAG)?.unwrap_or_default();
    let data = path(DATA_PATH_FLAG)?;
    let mut config = default_node_config();
    read_config_file(&file, data.as_deref().unwrap_or_default(), &mut config)
        .map_err(|err| misuse(&err))?;
    if let Some(data) = data {
        config.data_path = data;
        config.normalize();
    }
    let options = RollbackOptions {
        chunk_size,
        dry_run: flags.bool(DRY_RUN_FLAG),
        rebuild_cache: flags.bool(REBUILD_CACHE_FLAG),
        compact: flags.bool(COMPACT_FLAG),
        ..RollbackOptions::new(target)
    };
    Ok(Request { config, options })
}

/// Rolls back until it is done or `shutdown` is requested.
pub(crate) fn run(shutdown: &CancellationToken, request: Request) -> Answer {
    let Request {
        config,
        mut options,
    } = request;
    let chunk_size = options.chunk_size;
    let mut reported: Option<Instant> = None;
    options.on_progress = Some(Box::new(move |so_far| {
        let recent = reported.is_some_and(|at| at.elapsed() < Duration::from_secs(2));
        if so_far.total() > chunk_size && (so_far.current == so_far.target || !recent) {
            reported = Some(Instant::now());
            let _ = writeln!(logs::Stderr, "{}", progress(so_far));
        }
    }));
    match rollback(shutdown, &config, options) {
        Ok(result) => Answer::text(report(&result)),
        Err(failed) => failure(&failed),
    }
}

fn progress(so_far: &RollbackResult) -> String {
    let (gone, total) = (so_far.rolled_back(), so_far.total());
    format!(
        "rollback progress: height {} (rolled back {gone}/{total} momentums, {:.1}%)",
        so_far.current.height,
        gone as f64 * 100.0 / total as f64
    )
}

fn failure(failed: &RollbackFailure) -> Answer {
    let err = &failed.error;
    if err.is_fatal_state() {
        return Answer::error(
            2,
            format_args!("error: canonical state is uncertain: {err}"),
        );
    }
    match failed.reached.as_deref() {
        Some(at) if at.current.height == at.target.height => Answer::error(
            1,
            format_args!(
                "error: nom reached height {} ({}), but post-rollback step failed; re-run with \
                 --height {} to complete reconciliation: {err}",
                at.current.height, at.current.hash, at.target.height
            ),
        ),
        Some(at) if at.rolled_back() > 0 => Answer::error(
            1,
            format_args!(
                "error: rollback stopped at height {} ({}; rolled back {}/{} momentums); re-run \
                 with --height {} to resume: {err}",
                at.current.height,
                at.current.hash,
                at.rolled_back(),
                at.total(),
                at.target.height
            ),
        ),
        _ => Answer::error(1, format_args!("error: {err}")),
    }
}

fn report(done: &RollbackResult) -> String {
    let RollbackResult {
        data_path,
        from,
        target,
        current,
        ..
    } = done;
    if done.no_op {
        return format!(
            "already at height {} ({}); nothing to roll back\n",
            from.height, from.hash
        );
    }
    let cache = cache_summary(done);
    let consensus = if done.consensus_pruned {
        "pruned"
    } else {
        "unchanged"
    };
    let compacted = done.compact_targets.join(", ");
    let (mut report, last) = if done.dry_run {
        let when = if from.height > target.height {
            "; auxiliary DBs compacted only if reconciled"
        } else {
            ""
        };
        (
            format!(
                "dry-run: no databases were modified\n\
                 \x20 data:      {data_path}\n\
                 \x20 from:      height {} ({})\n\
                 \x20 target:    height {} ({})\n\
                 \x20 rollback:  {} momentum(s)\n\
                 \x20 cache:     {cache}\n\
                 \x20 consensus: {consensus}\n",
                from.height,
                from.hash,
                target.height,
                target.hash,
                done.total()
            ),
            format!("  compact:   {compacted} (planned synchronous compaction{when})\n"),
        )
    } else {
        (
            format!(
                "rollback complete\n\
                 \x20 data:      {data_path}\n\
                 \x20 from:      height {} ({})\n\
                 \x20 to:        height {} ({})\n\
                 \x20 removed:   {} momentum(s) in {} batch(es)\n\
                 \x20 cache:     {cache}\n\
                 \x20 consensus: {consensus}\n",
                from.height,
                from.hash,
                current.height,
                current.hash,
                done.rolled_back(),
                done.chunks_completed
            ),
            format!("  compacted: true ({compacted})\n"),
        )
    };
    if !compacted.is_empty() {
        report.push_str(&last);
    }
    report
}

fn cache_summary(done: &RollbackResult) -> String {
    let (action, from, to) = (done.cache_action, done.cache_from, done.cache_to);
    match action {
        CacheAction::Popped | CacheAction::Rebuilt => format!("{action} ({from} -> {to})"),
        CacheAction::Reset => {
            format!("{action} ({from} -> 0; will rebuild automatically on next znnd start)")
        }
        CacheAction::KeptPrefix => {
            format!("{action} (height {from}; will backfill on next znnd start)")
        }
        CacheAction::AlreadyAligned => format!("{action} (height {from})"),
        CacheAction::Unchanged => action.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;
    use zenon_common::types::{Hash, HashHeight};
    use zenon_node::node::NodeError;

    use super::*;

    /// What `tools/go-v1-cli/rollback_test.go` wrote.
    fn recorded() -> Value {
        serde_json::from_str(include_str!("../tests/fixtures/go_v1_rollback.json")).unwrap()
    }

    fn result(cache: (CacheAction, u64, u64)) -> RollbackResult {
        let nothing = HashHeight::ZERO;
        RollbackResult {
            data_path: String::new(),
            from: nothing,
            target: nothing,
            current: nothing,
            chunks_completed: 0,
            dry_run: false,
            no_op: false,
            compact_targets: Vec::new(),
            cache_action: cache.0,
            cache_from: cache.1,
            cache_to: cache.2,
            consensus_pruned: false,
        }
    }

    #[test]
    fn a_rollback_that_ends_early_says_what_that_of_go_v1_says() {
        let recorded = recorded();
        let canceled = recorded["canceled"].as_array().unwrap();
        let mut progress_until_now = String::new();
        let mut kinds = [0; 4];
        for record in canceled {
            let at = |height: &str, hash: &str| {
                let result = &record["result"];
                let hash = result[hash].as_str().unwrap();
                HashHeight::new(
                    Hash::from_hex(hash).unwrap(),
                    result[height].as_u64().unwrap(),
                )
            };
            let reached = record["result"].is_object().then(|| {
                Box::new(RollbackResult {
                    from: at("FromHeight", "FromHash"),
                    target: at("TargetHeight", "TargetHash"),
                    current: at("CurrentHeight", "CurrentHash"),
                    ..result((CacheAction::Unchanged, 0, 0))
                })
            });
            let stderr = record["stderr"].as_str().unwrap();
            let last = stderr.trim_end().rsplit('\n').next().unwrap();
            kinds[match reached.as_deref() {
                None => 0,
                Some(so_far) if so_far.rolled_back() == 0 => 1,
                Some(so_far) if so_far.rolled_back() < so_far.total() => 2,
                Some(_) => 3,
            }] += 1;
            if let Some(so_far) = reached.as_deref().filter(|so_far| so_far.rolled_back() > 0) {
                let line = progress(so_far) + "\n";
                // It says so every other second, and once it is there.
                if so_far.rolled_back() == 30 || so_far.current == so_far.target {
                    if !progress_until_now.contains(&line) {
                        progress_until_now += &line;
                    }
                    let expected = format!("{progress_until_now}{last}\n");
                    assert_eq!(stderr, expected);
                }
            }
            let error = record["error"].as_str().unwrap();
            let failed = RollbackFailure {
                error: NodeError::Other(error.into()),
                reached,
            };
            assert_eq!(record["code"], 1);
            assert_eq!(failure(&failed), Answer::error(1, format_args!("{last}")));
        }
        assert!(kinds.iter().all(|count| *count > 0), "{kinds:?}");
    }

    /// The end is not certain, so the same rollback again is no advice.
    #[test]
    fn a_chain_that_is_uncertain_ends_with_2() {
        let failed = RollbackFailure {
            error: NodeError::CanonicalStateUncertain("why".into()),
            reached: Some(Box::new(result((CacheAction::Unchanged, 0, 0)))),
        };
        let expected = "error: canonical state is uncertain: chain: canonical state uncertain \
                        after failed rollback: why";
        assert_eq!(
            failure(&failed),
            Answer::error(2, format_args!("{expected}"))
        );
    }

    #[test]
    fn the_chain_cache_is_described_as_by_go_v1() {
        let recorded = recorded();
        let caches = recorded["caches"].as_object().unwrap();
        for action in [
            CacheAction::Unchanged,
            CacheAction::AlreadyAligned,
            CacheAction::KeptPrefix,
            CacheAction::Popped,
            CacheAction::Reset,
            CacheAction::Rebuilt,
        ] {
            let summary = cache_summary(&result((action, 12, 34)));
            assert_eq!(caches[&action.to_string()], summary);
        }
        assert_eq!(caches.len(), 6);
    }
}
