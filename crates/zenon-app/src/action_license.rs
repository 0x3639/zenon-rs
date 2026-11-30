#![forbid(unsafe_code)]

//! `znnd license` subcommand mirroring Go `app/action_license.go`.

use std::io::{self, Write};

use clap::Command;

/// Subcommand name for `license`.
pub const LICENSE_COMMAND_NAME: &str = "license";

/// License text matching Go `app/action_license.go` verbatim.
pub const LICENSE_TEXT: &str = "\
znnd is free software: you can redistribute it and/or modify
it under the terms of the GNU General Public License as published by
the Free Software Foundation, either version 3 of the License, or
(at your option) any later version.

znnd is distributed in the hope that it will be useful,
but WITHOUT ANY WARRANTY; without even the implied warranty of
MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the
GNU General Public License for more details.

You should have received chain copy of the GNU General Public License
along with znnd. If not, see <http://www.gnu.org/licenses/>.";

/// Builds the `license` clap subcommand.
pub fn license_command() -> Command {
    Command::new(LICENSE_COMMAND_NAME).about("Display license information")
}

/// Writes the license text (with trailing newline) to `writer`.
pub fn write_license<W: Write>(mut writer: W) -> io::Result<()> {
    writeln!(writer, "{LICENSE_TEXT}")
}

/// Executes the `license` subcommand, writing to stdout.
pub fn license_action() -> io::Result<()> {
    write_license(io::stdout().lock())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_license_matches_go_text() {
        let mut buf = Vec::new();
        write_license(&mut buf).unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(text.contains("GNU General Public License"));
        assert!(text.contains("http://www.gnu.org/licenses/"));
        assert_eq!(text, format!("{LICENSE_TEXT}\n"));
    }
}
