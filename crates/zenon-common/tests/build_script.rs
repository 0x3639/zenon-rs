//! The build script, which gives a binary the commit it is built from.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use zenon_common::fs_lock::ScratchDir;

#[allow(dead_code)]
#[path = "../build.rs"]
mod build;

/// Cargo builds again if one of the files changes that the script names, so each commit has to
/// change one, whatever git keeps where.
#[test]
fn a_commit_is_noticed_in_every_checkout() {
    if Command::new("git").arg("--version").output().is_err() {
        return; // The build does without it, too.
    }
    let git = |dir: &Path, args: &[&str]| {
        let config = ["user.name=x", "user.email=x@example.invalid"];
        let mut git = Command::new("git");
        git.current_dir(dir).stdout(Stdio::null());
        for setting in config.iter().chain(&["commit.gpgsign=false"]) {
            git.args(["-c", setting]);
        }
        assert!(git.args(args).status().unwrap().success(), "{args:?}");
    };
    let scratch = ScratchDir::new("zenon-common-build-script").unwrap();
    let (main, tree) = (scratch.path().join("main"), scratch.path().join("tree"));
    fs::create_dir(&main).unwrap();
    let commit = ["commit", "-q", "--allow-empty", "-m", "x"];
    git(&main, &["init", "-q"]);
    git(&main, &commit);
    git(&main, &["worktree", "add", "-q", "-b", "other", "../tree"]);

    for (dir, before) in [
        (&main, &["status"][..]),
        (&tree, &["status"]),
        (&tree, &["pack-refs", "--all"]),
        (&tree, &["config", "core.logAllRefUpdates", "false"]),
        (&tree, &["checkout", "-q", "--detach"]),
    ] {
        git(dir, before);
        let files = build::files_of_head(dir);
        let contents = || -> Vec<_> { files.iter().map(|file| fs::read(file).unwrap()).collect() };
        let old = contents();
        git(dir, &commit);
        assert_ne!(contents(), old, "{before:?}: {files:?}");
    }
}
