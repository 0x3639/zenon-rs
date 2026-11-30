#![forbid(unsafe_code)]

//! CLI help formatting mirroring Go `app/templates.go` and `urfave/cli/v2`.

use std::fmt::Write as _;

use zenon_common::metadata;

use crate::flags::all_flags;
use crate::goflag::{FlagKind, FlagSpec};

/// Top-level `znnd` help template matching Go `app/templates.go`.
pub const APP_HELP_TEMPLATE: &str = "\
NAME:
\t{name} - the Zenon command line interface

USAGE:
\t{usage}

VERSION:
   {version}

COMMANDS:
{subcommands}

ZENON OPTIONS:
{options}

COPYRIGHT:
\tCopyright 2020-2021 The Zenon Developers
";

/// Subcommand help template matching Go `app/templates.go`.
pub const COMMAND_HELP_TEMPLATE: &str = "\
{usage}
{about-with-newline}
{all-args}";

fn format_flag_line(spec: &FlagSpec) -> String {
    let mut names = format!("--{}", spec.name);
    for alias in spec.aliases {
        if alias.len() == 1 {
            let _ = write!(names, ", -{alias}");
        } else {
            let _ = write!(names, ", --{alias}");
        }
    }
    let val_hint = match spec.kind {
        FlagKind::Bool => "",
        _ => " value",
    };
    let default_note = if spec.kind == FlagKind::Bool || spec.default.is_empty() {
        String::new()
    } else if spec.kind == FlagKind::String {
        format!(" (default: \"{}\")", spec.default)
    } else {
        format!(" (default: {})", spec.default)
    };
    format!("   {names}{val_hint}\t{}{default_note}", spec.usage)
}

/// Renders the root `znnd` help text matching Go `app/templates.go`.
pub fn render_app_help(bin_name: &str) -> String {
    let mut options = String::new();
    for spec in all_flags() {
        let _ = writeln!(options, "{}", format_flag_line(&spec));
    }
    let _ = writeln!(options, "   --help, -h\tshow help");
    let _ = writeln!(options, "   --version, -v\tprint the version");

    format!(
        "NAME:\n\t{bin_name} - the Zenon command line interface\n\n\
USAGE:\n\t{bin_name} [global options] command [command options] [arguments...]\n\n\
VERSION:\n   {}\n\n\
COMMANDS:\n   license\tDisplay license information\n   version\tPrint version numbers\n   help, h\tShows a list of commands or help for one command\n\n\
ZENON OPTIONS:\n{options}\
COPYRIGHT:\n\tCopyright 2020-2021 The Zenon Developers\n",
        metadata::VERSION
    )
}

/// Renders help text for a `znnd` subcommand (`version`, `license`, `help`).
pub fn render_subcommand_help(bin_name: &str, name: &str, usage: &str, args_usage: &str) -> String {
    format!(
        "NAME:\n   {bin_name} {name} - {usage}\n\n\
USAGE:\n   {bin_name} {name} command [command options] {args_usage}\n\n\
COMMANDS:\n   help, h  Shows a list of commands or help for one command\n\n\
OPTIONS:\n   --help, -h  show help\n"
    )
}
