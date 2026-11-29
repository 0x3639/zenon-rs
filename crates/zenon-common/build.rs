use std::path::Path;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=ZENON_GIT_COMMIT");
    println!("cargo:rerun-if-env-changed=ZENON_VCS_REVISION");

    let git_head = Path::new("../../.git/HEAD");
    if git_head.exists() {
        println!("cargo:rerun-if-changed=../../.git/HEAD");
        if let Ok(head_contents) = std::fs::read_to_string(git_head) {
            if let Some(ref_path) = head_contents.trim().strip_prefix("ref: ") {
                let resolved = Path::new("../../.git").join(ref_path);
                if resolved.exists() {
                    println!("cargo:rerun-if-changed={}", resolved.display());
                }
            }
        }
    }

    let revision = std::env::var("ZENON_VCS_REVISION")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            Command::new("git")
                .args(["rev-parse", "HEAD"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default();

    println!("cargo:rustc-env=ZENON_VCS_REVISION={revision}");
}
