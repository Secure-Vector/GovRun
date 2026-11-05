//! The process groups this process started for the session (team
//! children, MCP servers) and has not reaped yet. When the session ends on
//! a hang-up or a TERM, [`end_all`] ends every one of them, so nothing of
//! the session keeps running after its terminal closed. Only groups
//! registered here are ever signalled: never a process GovRun did not
//! start.

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

static GROUPS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Records child `pid`, the leader of its own process group.
pub fn track(pid: u32) {
    let mut g = GROUPS.lock().unwrap_or_else(PoisonError::into_inner);
    if !g.contains(&pid) {
        g.push(pid);
    }
}

/// Forgets child `pid` (it was reaped, or its owner killed it).
pub fn untrack(pid: u32) {
    GROUPS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .retain(|p| *p != pid);
}

/// The groups tracked now.
pub fn tracked() -> Vec<u32> {
    GROUPS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// TERM to every tracked group, up to `grace` for them to go, then KILL
/// to what is left. The list is empty afterwards. On Windows the owners'
/// own drops (and job objects) end them; nothing is signalled here.
pub fn end_all(grace: Duration) {
    let groups: Vec<u32> =
        std::mem::take(&mut *GROUPS.lock().unwrap_or_else(PoisonError::into_inner));
    #[cfg(unix)]
    {
        let ids: Vec<i32> = groups
            .iter()
            .filter_map(|p| i32::try_from(*p).ok())
            .filter(|p| *p > 1)
            .collect();
        // SAFETY: kill(2) on a negated pid signals the process group a
        // child of ours leads (started with process_group(0)); no memory
        // is shared with the callee.
        let signal = |pgid: i32, sig: i32| unsafe { libc::kill(-pgid, sig) == 0 };
        for &p in &ids {
            signal(p, libc::SIGTERM);
        }
        let until = Instant::now() + grace;
        while ids.iter().any(|&p| signal(p, 0)) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        for &p in &ids {
            signal(p, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = (groups, grace, Instant::now());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracked_groups_come_and_go() {
        track(4_000_001);
        track(4_000_001);
        assert_eq!(tracked().iter().filter(|p| **p == 4_000_001).count(), 1);
        untrack(4_000_001);
        assert!(!tracked().contains(&4_000_001));
    }

    #[cfg(unix)]
    #[test]
    fn end_all_stops_a_tracked_group_that_ignores_term() {
        use std::os::unix::process::CommandExt;
        let mut child = std::process::Command::new("sh")
            .args(["-c", "trap '' TERM; sleep 30"])
            .process_group(0)
            .spawn()
            .unwrap();
        // The trap is set before the shell sleeps.
        std::thread::sleep(Duration::from_millis(200));
        track(child.id());
        let began = Instant::now();
        end_all(Duration::from_millis(300));
        let status = child.wait().unwrap();
        assert!(!status.success());
        assert!(began.elapsed() < Duration::from_secs(3));
        assert!(!tracked().contains(&child.id()));
    }
}
