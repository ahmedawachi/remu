//! Locking this desk's screen when the controller asks.
//!
//! The host does it rather than being sent the shortcut because Windows will
//! not take Win+L from a program, and desktops on Linux do not agree on one.

use tokio::process::Command;

/// How this system is locked.
#[derive(Debug)]
pub enum Method {
    /// Run this. `trust_status` is whether its exit status means anything.
    Run {
        command: Box<Command>,
        trust_status: bool,
    },
    /// Press this on the session's own injector.
    Keys(&'static [remu_proto::KeyCode]),
    /// Nothing here can lock the screen.
    Unsupported,
}

#[cfg(target_os = "windows")]
pub fn method() -> Method {
    // The documented LockWorkStation, reached without unsafe code of ours. By
    // full path, so nothing earlier in the search order runs instead.
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let mut command = Command::new(std::path::Path::new(&root).join(r"System32\rundll32.exe"));
    command.arg("user32.dll,LockWorkStation");
    Method::Run {
        command: Box::new(command),
        // rundll32 reports its own success, not the function's.
        trust_status: false,
    }
}

#[cfg(target_os = "macos")]
pub fn method() -> Method {
    Method::Keys(crate::special_keys::MACOS_LOCK_CHORD)
}

#[cfg(target_os = "linux")]
pub fn method() -> Method {
    let mut command = Command::new("loginctl");
    command.arg("lock-session");
    // Without an ID it locks the caller's session, and an app started by the
    // desktop's service manager is not always inside one.
    if let Some(session) = std::env::var_os("XDG_SESSION_ID") {
        command.arg(session);
    }
    Method::Run {
        command: Box::new(command),
        trust_status: true,
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
pub fn method() -> Method {
    Method::Unsupported
}

/// Runs a [`Method::Run`] and says whether it did not report a failure.
pub async fn run(mut command: Command, trust_status: bool) -> bool {
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    match command.status().await {
        Ok(status) => !trust_status || status.success(),
        Err(err) => {
            tracing::warn!(%err, "could not run the command that locks the screen");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_system_has_a_way_to_lock_its_screen() {
        assert!(!matches!(method(), Method::Unsupported));
    }

    #[tokio::test]
    async fn a_lock_command_that_cannot_run_is_reported_as_failed() {
        let missing = Command::new("remu-no-such-program-anywhere");
        assert!(!run(missing, false).await);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_exit_status_counts_only_where_it_means_something() {
        assert!(!run(Command::new("false"), true).await);
        assert!(run(Command::new("false"), false).await);
    }
}
