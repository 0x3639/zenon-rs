#![forbid(unsafe_code)]

//! `znnd version` subcommand mirroring Go `app/action_version.go`.

use std::env;
use std::io::{self, Write};

use clap::Command;
use zenon_common::metadata;

/// Subcommand name for `version`.
pub const VERSION_COMMAND_NAME: &str = "version";

/// Builds the `version` clap subcommand.
pub fn version_command() -> Command {
    Command::new(VERSION_COMMAND_NAME).about("Print version numbers")
}

/// Formats the `znnd version` output string matching Go `app/action_version.go`.
pub fn format_version() -> String {
    let arch = env::consts::ARCH;
    let os = env::consts::OS;
    let rust_version = option_env!("CARGO_PKG_RUST_VERSION").unwrap_or("unknown");
    format!(
        "znnd\nVersion:{}\nArchitecture:{}\nRust Version:{}\nOperating System:{}\nCommit hash:{}\n",
        metadata::VERSION,
        arch,
        rust_version,
        os,
        metadata::commit_hash(),
    )
}

/// Writes the `znnd version` output to `writer`.
pub fn write_version<W: Write>(mut writer: W) -> io::Result<()> {
    writer.write_all(format_version().as_bytes())
}

/// Executes the `version` subcommand, writing to stdout.
pub fn version_action() -> io::Result<()> {
    write_version(io::stdout().lock())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_version_includes_expected_fields() {
        let out = format_version();
        assert!(out.starts_with("znnd\n"));
        assert!(out.contains(&format!("Version:{}\n", metadata::VERSION)));
        assert!(out.contains(&format!("Architecture:{}\n", env::consts::ARCH)));
        assert!(out.contains(&format!("Operating System:{}\n", env::consts::OS)));
        assert!(out.contains(&format!("Commit hash:{}\n", metadata::commit_hash())));
    }
}
