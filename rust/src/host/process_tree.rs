//! Killing a child process together with everything it started.
//!
//! On Windows an npm-installed CLI is a `.cmd` shim, so the direct child is
//! `cmd.exe` and the real work happens in a `node.exe` below it. Killing only
//! the direct child on a timeout leaves that process running with the pipes
//! still open, and a CLI that hangs once hangs on every refresh, so the
//! orphans pile up until reboot.

use std::process::Command;

/// Prepare `command` so [`kill_tree`] can reach everything it starts.
///
/// Unix: the child becomes the leader of its own process group. Windows needs
/// no preparation; the tree is found through parent process ids.
pub(crate) fn contain(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(not(unix))]
    let _ = command;
}

/// Kill the process `pid` and its descendants. Best effort: the caller still
/// kills and reaps its own child afterwards.
///
/// Call this while the direct child is still alive. On Windows the tree is
/// walked from the parent, so a parent that is already gone hides its children.
#[cfg(windows)]
pub(crate) fn kill_tree(pid: u32) {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    const CREATE_NO_WINDOW: u32 = 0x08000000;
    const TASKKILL_DEADLINE: Duration = Duration::from_secs(5);

    let taskkill = super::windows_system_exe("taskkill.exe")
        .unwrap_or_else(|| std::path::PathBuf::from("taskkill.exe"));
    let Ok(mut killer) = Command::new(taskkill)
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    else {
        return;
    };

    let deadline = Instant::now() + TASKKILL_DEADLINE;
    loop {
        match killer.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) | Err(_) => {
                let _ = killer.kill();
                let _ = killer.wait();
                return;
            }
        }
    }
}

/// Kill the process group led by `pid`. Only a child started through
/// [`contain`] leads a group; for any other child this finds no group and
/// does nothing.
#[cfg(unix)]
pub(crate) fn kill_tree(pid: u32) {
    let Some(group) = process_group_target(pid) else {
        return;
    };
    // SAFETY: `kill` has no memory-safety preconditions; it takes plain integers.
    unsafe {
        libc::kill(group, libc::SIGKILL);
    }
}

/// The `kill(2)` target that addresses the process group led by `pid`.
///
/// A negative pid addresses a group, but `kill(0)` is "my own group" and
/// `kill(-1)` is "every process I may signal". Neither may ever be sent from
/// here, so pids 0 and 1 have no target.
#[cfg(unix)]
fn process_group_target(pid: u32) -> Option<i32> {
    i32::try_from(pid)
        .ok()
        .filter(|pid| *pid > 1)
        .map(|pid| -pid)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn kill_tree(_pid: u32) {}

/// Helpers for tests that check a timeout takes a grandchild with it.
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod test_support {
    use std::path::Path;
    use std::time::{Duration, Instant};

    /// `sh -c` script that starts `sleep 120` in the background, writes its
    /// pid to `pid_file`, and waits on it.
    pub(crate) fn grandchild_script(pid_file: &Path) -> String {
        format!("sleep 120 & echo $! > '{}'; wait", pid_file.display())
    }

    /// Read the grandchild pid and wait up to 20s for it to exit. True when it
    /// is gone (a zombie waiting to be reaped counts as gone).
    pub(crate) fn grandchild_exits(pid_file: &Path) -> bool {
        let pid: u32 = std::fs::read_to_string(pid_file)
            .expect("the shell started its child before the deadline")
            .trim()
            .parse()
            .expect("pid");
        let running = || match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => !stat
                .rsplit_once(')')
                .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z')),
            Err(_) => false,
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        while running() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        !running()
    }
}

#[cfg(all(test, any(target_os = "linux", windows)))]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    /// A parent that starts a long-lived child, records the child's pid in
    /// `pid_file`, and then waits on it.
    fn parent_with_grandchild(pid_file: &Path) -> Command {
        #[cfg(windows)]
        {
            let powershell = crate::host::windows_powershell_exe()
                .expect("Windows PowerShell should exist for process tests");
            let script = format!(
                "$p = Start-Process -PassThru -WindowStyle Hidden -FilePath '{}' \
                 -ArgumentList '-NoProfile','-NonInteractive','-Command','Start-Sleep -Seconds 120'; \
                 Set-Content -LiteralPath '{}' -Value $p.Id; \
                 Wait-Process -Id $p.Id",
                powershell.display(),
                pid_file.display(),
            );
            let mut command = Command::new(powershell);
            command.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
            command
        }
        #[cfg(not(windows))]
        {
            let mut command = Command::new("sh");
            command.arg("-c").arg(format!(
                "sleep 120 & echo $! > '{}'; wait",
                pid_file.display()
            ));
            command
        }
    }

    fn process_is_running(pid: u32) -> bool {
        #[cfg(windows)]
        {
            let tasklist = crate::host::windows_system_exe("tasklist.exe")
                .unwrap_or_else(|| std::path::PathBuf::from("tasklist.exe"));
            let output = Command::new(tasklist)
                .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
                .output()
                .expect("tasklist runs");
            String::from_utf8_lossy(&output.stdout).contains(&format!("\"{pid}\""))
        }
        #[cfg(not(windows))]
        {
            // Gone, or a zombie waiting to be reaped: either way not running.
            match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
                Ok(stat) => !stat
                    .rsplit_once(')')
                    .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z')),
                Err(_) => false,
            }
        }
    }

    fn wait_until(deadline: Duration, mut done: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + deadline;
        loop {
            if done() {
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn read_pid(pid_file: &Path) -> Option<u32> {
        std::fs::read_to_string(pid_file).ok()?.trim().parse().ok()
    }

    #[cfg(unix)]
    #[test]
    fn only_a_real_child_pid_addresses_a_process_group() {
        assert_eq!(process_group_target(4321), Some(-4321));
        assert_eq!(process_group_target(2), Some(-2));
        // 0 would signal our own group and 1 would signal everything.
        assert_eq!(process_group_target(0), None);
        assert_eq!(process_group_target(1), None);
        assert_eq!(process_group_target(u32::MAX), None);
    }

    #[test]
    fn killing_the_tree_takes_the_grandchild_with_it() {
        let temp = tempfile::tempdir().expect("temp dir");
        let pid_file = temp.path().join("grandchild.pid");

        let mut command = parent_with_grandchild(&pid_file);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        contain(&mut command);
        let mut parent = command.spawn().expect("parent starts");

        assert!(
            wait_until(Duration::from_secs(60), || read_pid(&pid_file).is_some()),
            "the parent never started its child"
        );
        let grandchild = read_pid(&pid_file).expect("grandchild pid");
        assert!(process_is_running(grandchild));

        kill_tree(parent.id());
        let _ = parent.kill();
        let _ = parent.wait();

        assert!(
            wait_until(Duration::from_secs(20), || !process_is_running(grandchild)),
            "the grandchild outlived its parent"
        );
    }
}
