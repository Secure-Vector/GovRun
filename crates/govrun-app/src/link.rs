//! The live link to the SecureVector app.
//!
//! `Connection` is a snapshot taken at startup. An [`AppLink`] wraps one and
//! keeps it current: while no app answers, a background thread runs the same
//! discovery again every [`RETRY_EVERY`]; when one answers, the link switches
//! in place and everything holding the link (the gate, the observer, the
//! header) sees it. When an app that was answering stops (two health checks,
//! or a health check and two posts, in a row, fail) the link drops back to
//! off and retries resume. Every call is the loopback call the first
//! discovery makes, with the same timeouts; nothing here touches the UI
//! thread, and the thread ends with the last clone of the link.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, SystemTime};

use govrun_core::AppConfig;

use crate::{AppClient, Connection, RuntimeFile, discovery_address, lock, runtime_file_state};

/// How often discovery (and the health check of a connected app) runs.
/// Nothing retries faster than this unless the person asks (`/app retry`).
pub const RETRY_EVERY: Duration = Duration::from_secs(30);

/// Failed checks in a row before a connected app counts as lost.
const LOST_AFTER: u32 = 2;

/// What the harness knows about the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppState {
    /// An app answered the health check.
    Connected,
    /// The app's runtime file exists, nothing answers.
    InstalledNotRunning,
    /// No runtime file: the app was never run here.
    NotInstalled,
}

impl AppState {
    /// The state in the words `/app` shows.
    pub fn word(self) -> &'static str {
        match self {
            AppState::Connected => "connected",
            AppState::InstalledNotRunning => "installed, not running",
            AppState::NotInstalled => "not installed",
        }
    }
}

/// A switch the link made, for the transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkEvent {
    /// An app answered after none did.
    Connected,
    /// The app stopped answering.
    Lost,
}

/// Everything `/app` shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppStatus {
    pub state: AppState,
    /// The loopback address tried (or in use).
    pub address: String,
    /// When the app last answered a health check.
    pub last_health: Option<SystemTime>,
    /// Events sent to the app this session.
    pub forwarded: u64,
    /// A muted reason, for example `runtime file not trusted`.
    pub note: Option<String>,
}

struct Live {
    conn: Connection,
    failures: u32,
    last_health: Option<SystemTime>,
    /// Events forwarded through earlier clients of this link.
    forwarded_before: u64,
    events: VecDeque<LinkEvent>,
    /// An app has answered at some point: a missing one is then a loss.
    ever_connected: bool,
}

impl Live {
    fn push(&mut self, ev: LinkEvent) {
        if self.events.len() >= EVENTS_CAP {
            self.events.pop_front();
        }
        self.events.push_back(ev);
    }
}

#[derive(Default)]
struct Wake {
    retry_now: bool,
    stop: bool,
}

type WakeSignal = Arc<(Mutex<Wake>, Condvar)>;
type Discover = Box<dyn Fn() -> Connection + Send + Sync>;

struct Inner {
    live: Mutex<Live>,
    cfg: Option<AppConfig>,
    installed: Box<dyn Fn() -> bool + Send + Sync>,
    wake: WakeSignal,
    /// Health checks and discoveries run (tests read it).
    checks: AtomicU64,
}

impl Drop for Inner {
    fn drop(&mut self) {
        let (m, cv) = &*self.wake;
        lock(m).stop = true;
        cv.notify_all();
    }
}

/// A connection that follows the app coming and going. Cheap to clone.
#[derive(Clone)]
pub struct AppLink {
    inner: Arc<Inner>,
}

fn runtime_file_exists() -> bool {
    runtime_file_state() == RuntimeFile::Trusted
}

/// Queued switches kept for a reader that never drains them.
const EVENTS_CAP: usize = 32;

impl AppLink {
    /// A link that never retries: `connection` as it is. Short-lived relay
    /// processes and tests use it.
    pub fn fixed(connection: Connection) -> AppLink {
        AppLink::build(connection, None, Box::new(runtime_file_exists))
    }

    /// The harness's link: starts from `initial` (the startup discovery)
    /// and re-runs discovery every [`RETRY_EVERY`] off the calling thread.
    pub fn live(initial: Connection, cfg: &AppConfig) -> AppLink {
        let cfg_for_thread = cfg.clone();
        let link = AppLink::build(initial, Some(cfg.clone()), Box::new(runtime_file_exists));
        link.spawn(
            Box::new(move || AppClient::rediscover(&cfg_for_thread)),
            RETRY_EVERY,
        );
        link
    }

    /// A link with its parts given: the discovery to repeat, how often, and
    /// how "installed" is told. Tests use a short interval; the harness
    /// goes through [`AppLink::live`].
    pub fn with_parts(
        initial: Connection,
        discover: impl Fn() -> Connection + Send + Sync + 'static,
        installed: impl Fn() -> bool + Send + Sync + 'static,
        interval: Duration,
    ) -> AppLink {
        let link = AppLink::build(initial, None, Box::new(installed));
        link.spawn(Box::new(discover), interval);
        link
    }

    fn build(
        initial: Connection,
        cfg: Option<AppConfig>,
        installed: Box<dyn Fn() -> bool + Send + Sync>,
    ) -> AppLink {
        let initial_connected = initial.is_connected();
        let last_health = initial.is_connected().then(SystemTime::now);
        AppLink {
            inner: Arc::new(Inner {
                live: Mutex::new(Live {
                    conn: initial,
                    failures: 0,
                    last_health,
                    forwarded_before: 0,
                    events: VecDeque::new(),
                    ever_connected: initial_connected,
                }),
                cfg,
                installed,
                wake: Arc::new((Mutex::new(Wake::default()), Condvar::new())),
                checks: AtomicU64::new(0),
            }),
        }
    }

    fn spawn(&self, discover: Discover, interval: Duration) {
        let weak: Weak<Inner> = Arc::downgrade(&self.inner);
        let wake = Arc::clone(&self.inner.wake);
        std::thread::spawn(move || {
            loop {
                {
                    let (m, cv) = &*wake;
                    let guard = lock(m);
                    let (mut w, _) = cv
                        .wait_timeout_while(guard, interval, |w| !w.stop && !w.retry_now)
                        .unwrap_or_else(|p| p.into_inner());
                    if w.stop {
                        return;
                    }
                    w.retry_now = false;
                }
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                inner.step(&discover);
            }
        });
    }

    /// The connection as it is now.
    pub fn connection(&self) -> Connection {
        lock(&self.inner.live).conn.clone()
    }

    pub fn is_connected(&self) -> bool {
        lock(&self.inner.live).conn.is_connected()
    }

    /// The client, when connected.
    pub fn client(&self) -> Option<AppClient> {
        lock(&self.inner.live).conn.client().cloned()
    }

    /// An app answered earlier and none does now.
    pub fn lost(&self) -> bool {
        let live = lock(&self.inner.live);
        live.ever_connected && !live.conn.is_connected()
    }

    /// The state: connected, installed but not running, or not installed.
    pub fn state(&self) -> AppState {
        if self.is_connected() {
            AppState::Connected
        } else if (self.inner.installed)() {
            AppState::InstalledNotRunning
        } else {
            AppState::NotInstalled
        }
    }

    /// Everything `/app` shows.
    pub fn status(&self) -> AppStatus {
        let state = self.state();
        let live = lock(&self.inner.live);
        let address = match (&live.conn, &self.inner.cfg) {
            (Connection::Connected(c), _) => c.base_url().to_string(),
            (_, Some(cfg)) => {
                discovery_address(cfg, std::env::var(crate::APP_URL_ENV).ok().as_deref())
            }
            _ => String::new(),
        };
        let current = live.conn.client().map_or(0, AppClient::forwarded);
        let note = (self.inner.cfg.is_some()
            && !live.conn.is_connected()
            && runtime_file_state() == RuntimeFile::Untrusted)
            .then(|| crate::RUNTIME_NOT_TRUSTED.to_string());
        AppStatus {
            state,
            address,
            last_health: live.last_health,
            forwarded: live.forwarded_before + current,
            note,
        }
    }

    /// Runs discovery at once (`/app retry`, `r`), on the link's thread.
    /// A link made with [`AppLink::fixed`] has none and ignores it.
    pub fn retry_now(&self) {
        let (m, cv) = &*self.inner.wake;
        lock(m).retry_now = true;
        cv.notify_all();
    }

    /// The switches made since the last call, oldest first.
    pub fn take_events(&self) -> Vec<LinkEvent> {
        lock(&self.inner.live).events.drain(..).collect()
    }

    /// Ends the retry thread now (it also ends with the last clone).
    pub fn stop(&self) {
        let (m, cv) = &*self.inner.wake;
        lock(m).stop = true;
        cv.notify_all();
    }

    /// Checks and discoveries run so far.
    pub fn checks(&self) -> u64 {
        self.inner.checks.load(Ordering::Relaxed)
    }
}

impl Inner {
    /// One round: discover while off, health-check while connected.
    fn step(&self, discover: &Discover) {
        self.checks.fetch_add(1, Ordering::Relaxed);
        let current = lock(&self.live).conn.clone();
        match current {
            Connection::NotConnected => {
                let found = discover();
                if found.is_connected() {
                    let mut live = lock(&self.live);
                    live.conn = found;
                    live.failures = 0;
                    live.last_health = Some(SystemTime::now());
                    live.ever_connected = true;
                    live.push(LinkEvent::Connected);
                }
            }
            Connection::Connected(client) => {
                let ok = client.health();
                let mut live = lock(&self.live);
                if ok {
                    client.reset_post_failures();
                    live.failures = 0;
                    live.last_health = Some(SystemTime::now());
                } else {
                    live.failures += 1;
                    if live.failures >= LOST_AFTER || client.post_failures() >= LOST_AFTER {
                        live.forwarded_before += client.forwarded();
                        live.conn = Connection::NotConnected;
                        live.failures = 0;
                        live.push(LinkEvent::Lost);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicBool;
    use std::time::Instant;

    const TICK: Duration = Duration::from_millis(20);

    /// A loopback app that answers `/health` with 200 while `up` is set
    /// and drops the connection otherwise.
    fn fake_app() -> (u16, Arc<AtomicBool>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let up = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&up);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                if !flag.load(Ordering::Relaxed) {
                    continue;
                }
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf);
                let _ = s.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                );
            }
        });
        (port, up)
    }

    fn wait_for(what: &str, f: impl Fn() -> bool) {
        let until = Instant::now() + Duration::from_secs(10);
        while !f() {
            assert!(Instant::now() < until, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn discover_port(port: u16) -> impl Fn() -> Connection + Send + Sync + 'static {
        move || {
            let c = AppClient::with_api_key(format!("http://127.0.0.1:{port}"), None);
            if c.health() {
                Connection::Connected(c)
            } else {
                Connection::NotConnected
            }
        }
    }

    #[test]
    fn the_app_is_found_when_it_starts_after_the_harness() {
        let (port, up) = fake_app();
        let link =
            AppLink::with_parts(Connection::NotConnected, discover_port(port), || true, TICK);
        std::thread::sleep(Duration::from_millis(100));
        assert!(!link.is_connected());
        assert!(link.client().is_none());
        up.store(true, Ordering::Relaxed);
        wait_for("the app to be found", || link.is_connected());
        assert_eq!(link.state(), AppState::Connected);
        assert_eq!(link.take_events(), vec![LinkEvent::Connected]);
        assert!(link.take_events().is_empty());
        assert!(link.status().last_health.is_some());
        // Forwarded events count from the switch on.
        link.client().unwrap().track_cost_queued(crate::CostRecord {
            agent_id: "a".into(),
            provider: "p".into(),
            model_id: "m".into(),
            input_tokens: 1,
            output_tokens: 1,
            input_cached_tokens: 0,
            ..Default::default()
        });
        assert_eq!(link.status().forwarded, 1);
        link.stop();
    }

    #[test]
    fn a_lost_app_drops_to_detection_off_once_and_comes_back() {
        let (port, up) = fake_app();
        up.store(true, Ordering::Relaxed);
        let first = discover_port(port)();
        assert!(first.is_connected());
        let link = AppLink::with_parts(first, discover_port(port), || true, TICK);
        std::thread::sleep(Duration::from_millis(100));
        assert!(link.is_connected(), "healthy checks keep it connected");
        assert!(link.take_events().is_empty());
        up.store(false, Ordering::Relaxed);
        wait_for("the loss", || !link.is_connected());
        // Dropped once, however many retries follow.
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(link.take_events(), vec![LinkEvent::Lost]);
        assert_eq!(link.state(), AppState::InstalledNotRunning);
        up.store(true, Ordering::Relaxed);
        wait_for("the app to return", || link.is_connected());
        assert_eq!(link.take_events(), vec![LinkEvent::Connected]);
        link.stop();
    }

    #[test]
    fn one_failed_check_does_not_drop_the_app() {
        let (port, up) = fake_app();
        up.store(true, Ordering::Relaxed);
        let first = discover_port(port)();
        let link = AppLink::with_parts(
            first,
            discover_port(port),
            || true,
            Duration::from_secs(3600),
        );
        up.store(false, Ordering::Relaxed);
        link.retry_now();
        wait_for("one check", || link.checks() >= 1);
        assert!(link.is_connected());
        up.store(true, Ordering::Relaxed);
        link.retry_now();
        wait_for("a second check", || link.checks() >= 2);
        assert!(link.is_connected());
        link.stop();
    }

    #[test]
    fn nothing_retries_before_its_interval_and_the_thread_stops() {
        let (port, _up) = fake_app();
        let link = AppLink::with_parts(
            Connection::NotConnected,
            discover_port(port),
            || false,
            Duration::from_secs(3600),
        );
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(link.checks(), 0);
        assert_eq!(link.state(), AppState::NotInstalled);
        link.retry_now();
        wait_for("the manual retry", || link.checks() == 1);
        let weak = Arc::downgrade(&link.inner);
        drop(link);
        wait_for("the thread to let go", || weak.upgrade().is_none());
    }

    #[test]
    fn a_fixed_link_never_retries() {
        let link = AppLink::fixed(Connection::NotConnected);
        link.retry_now();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(link.checks(), 0);
        assert!(!link.is_connected());
    }
}
