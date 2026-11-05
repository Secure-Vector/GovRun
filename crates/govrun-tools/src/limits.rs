//! Hard limits on what each tool can physically do.

use std::net::IpAddr;
use std::path::PathBuf;
use std::time::Duration;

/// Caps applied by the tools themselves. Policy may replace the defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// Files larger than this return an outline unless a range is given.
    pub read_max_bytes: usize,
    /// Files longer than this return an outline plus the first window.
    pub outline_threshold_lines: usize,
    /// Default range size when the model asks for a window.
    pub read_window_lines: usize,
    pub grep_max_matches: usize,
    pub glob_max_entries: usize,
    /// Wall-clock cap on one grep, checked between files.
    pub grep_timeout: Duration,
    pub bash_timeout: Duration,
    /// Bash output kept inline (head 60 %, tail 40 %); the middle is spilled.
    pub bash_output_cap: usize,
    pub fetch_max_bytes: usize,
    pub fetch_timeout: Duration,
    /// Jobs (`job start`) one session may run at once.
    pub jobs: usize,
    /// Hosts fetch reaches without asking and whose redirects it follows:
    /// exact names, IP literals, or `*.suffix`. Other public hosts are
    /// reached only as the session's [`crate::fence::WebGrants`] allow.
    pub egress_allow: Vec<String>,
    /// Readable roots besides the workspace.
    pub extra_roots: Vec<PathBuf>,
    /// The user config's `[egress] allow`: hosts fetch reaches without
    /// asking and redirects may go to. The repository's list
    /// (`egress_allow`) never stands in for it.
    pub user_allow: Vec<String>,
    /// Test seam (the `test-seams` feature, off in every build that
    /// ships): host names the web tools resolve to these addresses
    /// instead of asking the system resolver. Every check still applies
    /// to the address (a private one stays refused unless it is listed).
    #[cfg(feature = "test-seams")]
    #[doc(hidden)]
    pub resolve_override: Vec<(String, IpAddr)>,
}

impl Limits {
    /// The test seam's names, or none.
    pub(crate) fn resolve_seam(&self) -> &[(String, IpAddr)] {
        #[cfg(feature = "test-seams")]
        {
            &self.resolve_override
        }
        #[cfg(not(feature = "test-seams"))]
        {
            &[]
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            read_max_bytes: 256 * 1024,
            outline_threshold_lines: 400,
            read_window_lines: 200,
            grep_max_matches: 200,
            glob_max_entries: 500,
            grep_timeout: Duration::from_secs(10),
            bash_timeout: Duration::from_secs(120),
            bash_output_cap: 64 * 1024,
            fetch_max_bytes: 1024 * 1024,
            fetch_timeout: Duration::from_secs(30),
            jobs: crate::tools::job::DEFAULT_JOBS,
            egress_allow: Vec::new(),
            extra_roots: Vec::new(),
            user_allow: Vec::new(),
            #[cfg(feature = "test-seams")]
            resolve_override: Vec::new(),
        }
    }
}
