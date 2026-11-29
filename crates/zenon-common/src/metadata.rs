//! Build identity metadata for the node binary and `libznn` shared library.
//!
//! 1:1 port of Go `metadata/` (`version.go`, `version_libznn.go`, `git_commit.go`).

/// Release version compiled into the standalone node binary.
/// Defaults to `"dev"` unless `ZENON_VERSION` is injected at build time.
pub const VERSION: &str = match option_env!("ZENON_VERSION") {
    Some(v) => v,
    None => "dev",
};

/// Release version compiled into the shared library (`libznn`) build.
/// Carries the `"-libznn"` suffix to distinguish it from the standalone binary.
pub const VERSION_LIBZNN: &str = match option_env!("ZENON_VERSION_LIBZNN") {
    Some(v) => v,
    None => "dev-libznn",
};

/// Git revision the binary was built from, injected at build time via `ZENON_GIT_COMMIT`.
pub const GIT_COMMIT: &str = match option_env!("ZENON_GIT_COMMIT") {
    Some(v) => v,
    None => "",
};

/// Returns `GIT_COMMIT`, falling back to `ZENON_VCS_REVISION` if set at build time,
/// or `""` when neither is available.
pub fn commit_hash() -> &'static str {
    if !GIT_COMMIT.is_empty() {
        return GIT_COMMIT;
    }
    option_env!("ZENON_VCS_REVISION").unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_metadata_values() {
        assert!(!VERSION.is_empty());
        assert!(VERSION_LIBZNN.contains("libznn"));
        // commit_hash returns a static string without panicking
        let _ = commit_hash();
    }
}
