use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=ZENON_GIT_COMMIT");
    println!("cargo:rerun-if-env-changed=ZENON_VCS_REVISION");

    let here = Path::new(".");
    for file in files_of_head(here) {
        println!("cargo:rerun-if-changed={}", file.display());
    }

    let revision = std::env::var("ZENON_VCS_REVISION")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| git(here, &["rev-parse", "HEAD"]))
        .unwrap_or_default();

    println!("cargo:rustc-env=ZENON_VCS_REVISION={revision}");
}

/// The files of which one changes with the commit that is checked out in `dir`. Git is asked where
/// they are: a worktree has no `.git` directory, and shares its branch with the main checkout.
pub fn files_of_head(dir: &Path) -> Vec<PathBuf> {
    let branch = git(dir, &["symbolic-ref", "-q", "HEAD"]);
    // A branch may have no file of its own until its next commit (`git pack-refs`). The log has
    // that commit, but can be switched off.
    let names = [Some("HEAD"), Some("logs/HEAD"), branch.as_deref()];
    let path = |name| git(dir, &["rev-parse", "--git-path", name]).map(|path| dir.join(path));
    let paths = names.into_iter().flatten().filter_map(path);
    // Cargo would build again every time for a file that is not there.
    paths.filter(|path| path.exists()).collect()
}

/// What git says in `dir`, if that is in a repository.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let mut git = Command::new("git");
    let output = git.current_dir(dir).args(args).output().ok()?;
    let said = String::from_utf8(output.stdout).ok()?;
    let said = said.trim_end_matches(['\r', '\n']);
    (output.status.success() && !said.is_empty()).then(|| said.to_owned())
}
