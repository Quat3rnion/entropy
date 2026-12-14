//! Process-group identities include the boot and leader start time, so a
//! stale database cannot authorize a signal to a reused process ID. This
//! tracks an ordinary process session, not programs that detach with setsid.
use serde::{Deserialize, Serialize};
use std::{io, path::Path, thread, time::Duration, time::Instant};

/// The kill loop waits at most this long for members to disappear. A member
/// that survives SIGKILL is stuck; the timeout is evidence of a wait, not
/// proof of exit, so callers must not treat it as a completed cleanup.
pub(super) const STOP_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Serialize, Deserialize)]
pub(crate) struct Group {
    leader: u32,
    start: u64,
    boot: String,
}

fn info(path: &Path) -> Option<(u32, u32, u64, bool)> {
    let stat = std::fs::read_to_string(path).ok()?;
    let (_, rest) = stat.rsplit_once(") ")?;
    let mut parts = rest.split_whitespace();
    let zombie = matches!(parts.next()?, "Z" | "X");
    let group = parts.nth(1)?.parse().ok()?;
    let session = parts.next()?.parse().ok()?;
    let start = parts.nth(15)?.parse().ok()?;
    Some((group, session, start, zombie))
}

fn boot() -> io::Result<String> {
    static BOOT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    if let Some(boot) = BOOT.get() {
        return Ok(boot.clone());
    }
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let _ = BOOT.set(boot.clone());
    Ok(boot)
}

impl Group {
    pub(crate) fn observe(leader: u32) -> io::Result<Self> {
        let (_, _, start, _) = info(Path::new(&format!("/proc/{leader}/stat")))
            .ok_or_else(|| io::Error::other("cannot identify guarded command process group"))?;
        Ok(Self {
            leader,
            start,
            boot: boot()?,
        })
    }

    fn members(&self) -> io::Result<Vec<u32>> {
        if boot()? != self.boot {
            return Ok(Vec::new());
        }
        if info(Path::new(&format!("/proc/{}/stat", self.leader)))
            .is_some_and(|(_, _, start, _)| start != self.start)
        {
            return Ok(Vec::new());
        }
        Ok(std::fs::read_dir("/proc")?
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let pid = entry.file_name().to_str()?.parse().ok()?;
                let (group, session, _, zombie) = info(&entry.path().join("stat"))?;
                (!zombie && (group == self.leader || session == self.leader)).then_some(pid)
            })
            .collect())
    }

    pub(crate) fn stop(&self) -> io::Result<()> {
        self.stop_within(STOP_TIMEOUT)
    }

    /// Kill every member and wait until the group is empty, at most `limit`.
    /// On timeout the error names the leader, the wait and the members still
    /// present; the group is not empty and the resource is still in use.
    pub(crate) fn stop_within(&self, limit: Duration) -> io::Result<()> {
        let began = Instant::now();
        loop {
            let members = self.members()?;
            if members.is_empty() {
                return Ok(());
            }
            for pid in members.iter().copied() {
                // A pidfd cannot signal a different process if a member
                // exits between enumeration and the signal.
                let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) };
                if fd < 0 {
                    if io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                        continue;
                    }
                    return Err(io::Error::last_os_error());
                }
                if info(Path::new(&format!("/proc/{pid}/stat"))).is_some_and(
                    |(group, session, _, zombie)| {
                        !zombie && (group == self.leader || session == self.leader)
                    },
                ) {
                    let sent = unsafe {
                        libc::syscall(libc::SYS_pidfd_send_signal, fd, libc::SIGKILL, 0usize, 0u32)
                    };
                    if sent < 0 && io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) {
                        let err = io::Error::last_os_error();
                        unsafe {
                            libc::close(fd as i32);
                        }
                        return Err(err);
                    }
                }
                unsafe {
                    libc::close(fd as i32);
                }
            }
            if began.elapsed() >= limit {
                return Err(io::Error::other(format!(
                    "process group {} did not stop within {}s; members still present: {members:?}",
                    self.leader,
                    limit.as_secs()
                )));
            }
            thread::sleep(Duration::from_millis(25));
        }
    }

    pub(crate) fn is_empty(&self) -> io::Result<bool> {
        self.members().map(|members| members.is_empty())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    #[test]
    fn stop_waits_bounded_and_reports_surviving_members() {
        let mut child = Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let group = Group::observe(child.id()).unwrap();
        // A zero limit reports the wait with evidence instead of assuming
        // the member is gone.
        let err = group.stop_within(Duration::ZERO).unwrap_err().to_string();
        assert!(err.contains(&child.id().to_string()), "{err}");
        assert!(err.contains("members still present"), "{err}");
        // The bounded stop still kills the member when given the full window.
        group.stop().unwrap();
        assert!(!child.wait().unwrap().success());
    }
}
