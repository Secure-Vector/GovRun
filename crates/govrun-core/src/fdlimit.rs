//! The open-file limit. macOS starts processes with a soft limit of 256
//! descriptors; a harness holding sockets, pipes, the audit file and its
//! children's pipes can reach that under load, and then every `open`
//! fails. At startup the soft limit is raised toward the hard one.

/// The soft limit [`raise_nofile`] aims for.
pub const WANT: u64 = 4096;

/// Raises the soft `RLIMIT_NOFILE` to `min(hard, WANT)` when it is lower
/// (never lowers it). Returns the soft limit in force afterwards; `None`
/// where there is no such limit (Windows) or it cannot be read.
pub fn raise_nofile() -> Option<u64> {
    #[cfg(unix)]
    {
        let mut lim = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `lim` is a valid, writable rlimit.
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) } != 0 {
            return None;
        }
        let cur: u64 = lim.rlim_cur;
        let want = target(cur, lim.rlim_max);
        if want > cur {
            let next = libc::rlimit {
                rlim_cur: want,
                rlim_max: lim.rlim_max,
            };
            // SAFETY: `next` is a valid rlimit; only the soft limit moves,
            // within the hard one.
            if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &next) } == 0 {
                return Some(want);
            }
        }
        Some(cur)
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// The soft limit to set from `cur` and `hard`: `min(hard, WANT)`, never
/// below `cur`. (`RLIM_INFINITY` reads as a very large hard limit.)
pub fn target(cur: u64, hard: u64) -> u64 {
    cur.max(hard.min(WANT))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_target_is_the_hard_limit_capped_and_never_lower() {
        assert_eq!(target(256, u64::MAX), WANT);
        assert_eq!(target(256, 1024), 1024);
        assert_eq!(target(10_240, u64::MAX), 10_240);
        assert_eq!(target(256, 256), 256);
    }

    #[cfg(unix)]
    #[test]
    fn the_soft_limit_is_raised_and_stays_raised() {
        let now = raise_nofile().unwrap();
        let mut lim = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: as above.
        assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) }, 0);
        assert_eq!(lim.rlim_cur, now);
        assert!(now >= target(now, lim.rlim_max));
        assert!(now >= lim.rlim_max.min(WANT));
        // A second call changes nothing.
        assert_eq!(raise_nofile(), Some(now));
    }
}
