//! The build script, which gives a binary the commit it is built from.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use zenon_common::fs_lock::ScratchDir;

#[allow(dead_code)]
#[path = "../build.rs"]
mod build;

/// Runs git, whose answer does not matter.
fn git(dir: &Path, args: &[&str]) {
    let mut git = Command::new("git");
    git.current_dir(dir).stdout(Stdio::null());
    for setting in [
        "user.name=x",
        "user.email=x@example.invalid",
        "commit.gpgsign=false",
    ] {
        git.args(["-c", setting]);
    }
    assert!(git.args(args).status().unwrap().success(), "{args:?}");
}

fn commit(dir: &Path) {
    git(dir, &["commit", "-q", "--allow-empty", "-m", "x"]);
}

/// Whether cargo builds again after a commit in `dir`: one of the files that the script names has
/// to change.
fn notices_a_commit(dir: &Path) -> bool {
    let files = build::files_of_head(dir);
    let contents = || -> Vec<_> { files.iter().map(|file| fs::read(file).unwrap()).collect() };
    let old = contents();
    commit(dir);
    contents() != old
}

/// A repository in `scratch`, unless there is no git. The build does without it, too.
fn repository(scratch: &ScratchDir) -> Option<PathBuf> {
    Command::new("git").arg("--version").output().ok()?;
    let main = scratch.path().join("main");
    fs::create_dir(&main).unwrap();
    git(&main, &["init", "-q"]);
    commit(&main);
    Some(main)
}

#[test]
fn a_commit_is_noticed_in_every_checkout() {
    let scratch = ScratchDir::new("zenon-common-build-script").unwrap();
    let Some(main) = repository(&scratch) else {
        return;
    };
    let tree = scratch.path().join("tree");
    git(&main, &["worktree", "add", "-q", "-b", "other", "../tree"]);
    assert!(notices_a_commit(&main));
    assert!(notices_a_commit(&tree));
    git(&tree, &["pack-refs", "--all"]);
    assert!(notices_a_commit(&tree), "with packed refs");

    // Git writes on in a log that is there.
    git(&tree, &["config", "core.logAllRefUpdates", "false"]);
    let files = build::files_of_head(&tree);
    let log = files.iter().find(|file| file.ends_with("logs/HEAD"));
    fs::remove_file(log.unwrap()).unwrap();
    assert!(notices_a_commit(&tree), "without a log");
    git(&tree, &["pack-refs", "--all"]);
    // Nothing that is watched changes then. The next commit is noticed again.
    assert!(!notices_a_commit(&tree), "build.rs says that it is not");
    assert!(notices_a_commit(&tree), "without a log, the second one");
    git(&tree, &["checkout", "-q", "--detach"]);
    assert!(notices_a_commit(&tree), "on no branch");
}

/// Sources from an archive say nothing of a commit, also if they are unpacked in a repository.
#[test]
fn the_commit_of_another_repository_is_not_ours() {
    let scratch = ScratchDir::new("zenon-common-build-script").unwrap();
    let Some(main) = repository(&scratch) else {
        return;
    };
    let head = ["rev-parse", "HEAD"];
    assert!(build::git(&main, &head).is_some());
    let archive = main.join("archive");
    fs::create_dir(&archive).unwrap();
    assert_eq!(build::git(&archive, &head), None);
    assert!(build::files_of_head(&archive).is_empty());
}
