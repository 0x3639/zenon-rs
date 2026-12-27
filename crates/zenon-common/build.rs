use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=ZENON_GIT_COMMIT");
    println!("cargo:rerun-if-env-changed=ZENON_VCS_REVISION");

    let root = checkout(Path::new("."));
    for file in root.iter().flat_map(|root| files_of_head(root)) {
        println!("cargo:rerun-if-changed={}", file.display());
    }

    let revision = std::env::var("ZENON_VCS_REVISION")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| git(root.as_deref()?, &["rev-parse", "HEAD"]))
        .unwrap_or_default();

    println!("cargo:rustc-env=ZENON_VCS_REVISION={revision}");
}

/// The root of the workspace, if `dir` is this crate in a checkout of it. For the sources from an
/// archive and those of `cargo vendor`, git would answer for a repository that they are in.
pub fn checkout(dir: &Path) -> Option<PathBuf> {
    let root = dir.join("../..");
    let ours = root.join("crates/zenon-common").canonicalize().ok()?;
    (ours == dir.canonicalize().ok()? && root.join(".git").exists()).then_some(root)
}

/// The files of which one changes with the commit that is checked out in `root`. Git is asked where
/// they are: a worktree has no `.git` directory, and shares its branch with the main checkout.
pub fn files_of_head(root: &Path) -> Vec<PathBuf> {
    let branch = git(root, &["symbolic-ref", "-q", "HEAD"]);
    // A branch may have no file of its own until its next commit (`git pack-refs`). The log has
    // that commit, but can be switched off: then the next commit but one is the first noticed.
    let names = [Some("HEAD"), Some("logs/HEAD"), branch.as_deref()];
    let path = |name| git(root, &["rev-parse", "--git-path", name]).map(|path| root.join(path));
    let paths = names.into_iter().flatten().filter_map(path);
    // Cargo would build again every time for a file that is not there.
    paths.filter(|path| path.exists()).collect()
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let mut git = Command::new("git");
    let output = git.current_dir(root).args(args).output().ok()?;
    let said = String::from_utf8(output.stdout).ok()?;
    let said = said.trim_end_matches(['\r', '\n']);
    (output.status.success() && !said.is_empty()).then(|| said.to_owned())
}
