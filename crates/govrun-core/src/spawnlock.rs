//! One lock between making a descriptor meant for one child alone and
//! every other child this process starts. A pipe or socket pair is open
//! for an instant before its close-on-exec flag is set (pipe(2) on macOS
//! has no flag for it); a child forked in that instant would keep it.
//! Spawns hold [`spawning`] (shared, so they never wait on each other);
//! the maker holds [`handing`] until the flags are set.

use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

static LOCK: RwLock<()> = RwLock::new(());

/// Held around starting a child process (a tool's shell, a hook, an MCP
/// server): no descriptor for another child is half made meanwhile.
pub fn spawning() -> RwLockReadGuard<'static, ()> {
    LOCK.read().unwrap_or_else(PoisonError::into_inner)
}

/// Held while making descriptors for one child, until each is
/// close-on-exec. Never held while spawning.
pub fn handing() -> RwLockWriteGuard<'static, ()> {
    LOCK.write().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawns_wait_while_descriptors_are_handed_and_never_on_each_other() {
        let a = spawning();
        let b = spawning();
        assert!(LOCK.try_write().is_err(), "the maker waits for spawns");
        drop((a, b));
        let h = handing();
        assert!(LOCK.try_read().is_err(), "spawns wait for the maker");
        drop(h);
        assert!(LOCK.try_read().is_ok());
    }
}
