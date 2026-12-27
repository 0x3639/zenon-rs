#![forbid(unsafe_code)]

//! Error type of the `znnd` CLI and `libznn`.

use zenon_node::node::NodeError;

zenon_common::define_error! {
    /// Errors returned by the `zenon-app` entry points.
    ///
    /// Displays exactly the underlying message (Go's `error.Error()` text), so CLI output and
    /// test expectations such as `"node is already running"` match Go byte for byte.
    #[derive(Debug)]
    pub enum AppError {
        /// A failure described by its message alone (Go `errors.New` / `fmt.Errorf`).
        Msg(msg: String) => "{msg}",
        /// A node construction, start or stop failure.
        #[from]
        Node(err: NodeError) => "{err}",
        /// A file-system or stdout failure.
        #[from]
        Io(err: std::io::Error) => "{err}",
    }
}

/// `Result` defaulting to [`AppError`].
pub type Result<T, E = AppError> = std::result::Result<T, E>;

impl AppError {
    /// Builds an [`AppError::Msg`].
    pub fn msg(msg: impl Into<String>) -> Self {
        Self::Msg(msg.into())
    }

    /// See [`NodeError::is_fatal_state`].
    pub fn is_fatal_state(&self) -> bool {
        matches!(self, Self::Node(err) if err.is_fatal_state())
    }
}

/// Builds an [`AppError::Msg`] from a format string (`anyhow!` / `fmt.Errorf` replacement).
#[macro_export]
macro_rules! app_err {
    ($($arg:tt)*) => {
        $crate::error::AppError::Msg(::std::format!($($arg)*))
    };
}

/// Returns early with an [`AppError::Msg`] built from a format string (`bail!` replacement).
#[macro_export]
macro_rules! app_bail {
    ($($arg:tt)*) => {
        return ::std::result::Result::Err($crate::app_err!($($arg)*))
    };
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;

    use super::*;

    fn bails(flag: bool) -> Result<u8> {
        if flag {
            app_bail!("invalid value: {:?}", "bogus");
        }
        Ok(1)
    }

    #[test]
    fn displays_the_underlying_message_and_keeps_sources() {
        assert_eq!(
            AppError::msg("node is already running").to_string(),
            "node is already running"
        );
        assert_eq!(
            bails(true).unwrap_err().to_string(),
            "invalid value: \"bogus\""
        );
        assert_eq!(bails(false).unwrap(), 1);

        let node: AppError = NodeError::NodeRunning.into();
        assert_eq!(node.to_string(), NodeError::NodeRunning.to_string());
        let io: AppError = std::io::Error::other("disk").into();
        assert_eq!(io.to_string(), "disk");
        assert!(io.source().is_some());
    }
}
