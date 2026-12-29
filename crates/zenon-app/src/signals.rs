#![forbid(unsafe_code)]

//! The signals that end `znnd` (go-zenon-v1 `setupSignalHandler`).

use std::io::{self, Write};

use zenon_common::cancel::CancellationToken;
use zenon_common::logs;

/// Returns a token that the first signal cancels. A second one ends the process.
pub fn shutdown_requested() -> io::Result<CancellationToken> {
    let mut signals = Signals::new()?;
    let requested = CancellationToken::new();
    let first = requested.clone();
    tokio::spawn(async move {
        let signal = signals.next().await;
        // Said first, which waits for nothing. The stop can be over before this goes on.
        let _ = writeln!(
            logs::Stderr,
            "received signal {signal}; shutting down gracefully (send again to force quit)"
        );
        first.cancel();
        let signal = signals.next().await;
        logs::flush_logging(&format!(
            "received second signal {signal}; forcing immediate exit\n"
        ));
        std::process::exit(1);
    });
    Ok(requested)
}

/// Waits for `SIGINT` and `SIGTERM`, with the names that Go gives them.
#[cfg(unix)]
struct Signals {
    interrupt: tokio::signal::unix::Signal,
    terminate: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl Signals {
    fn new() -> io::Result<Self> {
        use tokio::signal::unix::{signal, SignalKind};
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        })
    }

    async fn next(&mut self) -> &'static str {
        tokio::select! {
            _ = self.interrupt.recv() => "interrupt",
            _ = self.terminate.recv() => "terminated",
        }
    }
}

/// Waits for the events of the console that Go turns into `SIGINT` and `SIGTERM`.
#[cfg(windows)]
struct Signals {
    c: tokio::signal::windows::CtrlC,
    r#break: tokio::signal::windows::CtrlBreak,
    close: tokio::signal::windows::CtrlClose,
    logoff: tokio::signal::windows::CtrlLogoff,
    shutdown: tokio::signal::windows::CtrlShutdown,
}

#[cfg(windows)]
impl Signals {
    fn new() -> io::Result<Self> {
        use tokio::signal::windows;
        Ok(Self {
            c: windows::ctrl_c()?,
            r#break: windows::ctrl_break()?,
            close: windows::ctrl_close()?,
            logoff: windows::ctrl_logoff()?,
            shutdown: windows::ctrl_shutdown()?,
        })
    }

    async fn next(&mut self) -> &'static str {
        tokio::select! {
            _ = self.c.recv() => "interrupt",
            _ = self.r#break.recv() => "interrupt",
            _ = self.close.recv() => "terminated",
            _ = self.logoff.recv() => "terminated",
            _ = self.shutdown.recv() => "terminated",
        }
    }
}
