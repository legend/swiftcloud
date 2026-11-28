//! Is the network there? (`OfflineManager`'s `NWPathMonitor` in the Mac app.) There is no
//! portable "path status" API, so a small thread tries to open a connection to the API's
//! host now and then: one success is online, two failures in a row are offline (a single
//! dropped probe must not flash "Offline"). The result pauses and resumes downloads
//! (`OfflineManager::set_online`) and shows "Offline. Downloads still play".
//!
//! The probe goes where the app talks anyway: the api-v2 host (or the mock `--api-base`
//! in tests), never anywhere else, and sends nothing.

use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

/// What api-v2 is reached at when no `--api-base` says otherwise.
const API_HOST: &str = "api-v2.soundcloud.com:443";
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// Between probes while online / while offline (coming back is noticed sooner). Online,
/// each probe is a DNS lookup and a TCP connection: every 30 s rather than 10 keeps that
/// from ticking along under a game; a drop is still noticed within half a minute.
pub const EVERY_ONLINE: Duration = Duration::from_secs(30);
pub const EVERY_OFFLINE: Duration = Duration::from_secs(3);

/// `host:port` of what to probe: the base URL's, else api-v2.
pub fn target(api_base: Option<&str>) -> String {
    let Some(base) = api_base else { return API_HOST.to_string() };
    let (scheme, rest) = base.split_once("://").unwrap_or(("http", base));
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    if authority.is_empty() {
        return API_HOST.to_string();
    }
    if authority.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) {
        authority.to_string()
    } else {
        format!("{authority}:{}", if scheme == "https" { 443 } else { 80 })
    }
}

/// One probe: can a connection be opened to `target` (name lookup included)?
pub fn probe(target: &str) -> bool {
    let Ok(addrs) = target.to_socket_addrs() else { return false };
    addrs.into_iter().any(|a| TcpStream::connect_timeout(&a, PROBE_TIMEOUT).is_ok())
}

/// The online / offline decision from a stream of probe results.
#[derive(Debug)]
pub struct Reachability {
    online: bool,
    misses: u8,
}

impl Default for Reachability {
    fn default() -> Self {
        // Online until two probes in a row say otherwise (the Mac app starts online too).
        Self { online: true, misses: 0 }
    }
}

impl Reachability {
    #[cfg(test)]
    pub fn online(&self) -> bool {
        self.online
    }

    /// Feed one probe; the new state when it changed.
    pub fn observe(&mut self, reached: bool) -> Option<bool> {
        if reached {
            self.misses = 0;
            return (!self.online).then(|| {
                self.online = true;
                true
            });
        }
        self.misses = self.misses.saturating_add(1);
        (self.online && self.misses >= 2).then(|| {
            self.online = false;
            false
        })
    }

    /// How long to wait for the next probe: a first miss is checked again soon.
    pub fn next_in(&self) -> Duration {
        if self.online && self.misses == 0 {
            EVERY_ONLINE
        } else if self.online {
            Duration::from_secs(1)
        } else {
            EVERY_OFFLINE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_probe_goes_to_the_api_host() {
        assert_eq!(target(None), "api-v2.soundcloud.com:443");
        assert_eq!(target(Some("http://127.0.0.1:41233/")), "127.0.0.1:41233");
        assert_eq!(target(Some("https://mock.test/v2")), "mock.test:443");
        assert_eq!(target(Some("http://user:pw@host:8080/x?y")), "host:8080");
        assert_eq!(target(Some("localhost:9")), "localhost:9");
        assert_eq!(target(Some("")), "api-v2.soundcloud.com:443");
    }

    #[test]
    fn two_misses_in_a_row_are_offline_one_hit_is_online() {
        let mut r = Reachability::default();
        assert!(r.online());
        assert_eq!(r.observe(false), None, "one dropped probe is not an outage");
        assert_eq!(r.next_in(), Duration::from_secs(1));
        assert_eq!(r.observe(true), None);
        assert_eq!(r.observe(false), None);
        assert_eq!(r.observe(false), Some(false));
        assert!(!r.online());
        assert_eq!(r.observe(false), None, "already offline");
        assert_eq!(r.next_in(), EVERY_OFFLINE);
        assert_eq!(r.observe(true), Some(true));
        assert_eq!((r.online(), r.next_in()), (true, EVERY_ONLINE));
    }

    #[test]
    fn probing_a_listener_and_a_closed_port() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let t = format!("127.0.0.1:{}", l.local_addr().unwrap().port());
        assert!(probe(&t));
        drop(l);
        assert!(!probe(&t));
    }
}
