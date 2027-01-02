use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, Request};
use axum::http::HeaderMap;
use ipnet::IpNet;

use crate::config::ServerConfig;

const FREE_FAILURES: u32 = 5;
const FORGET_AFTER: Duration = Duration::from_mins(15);
const MAX_ENTRIES: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum Scope {
    Basic,
    Login,
}

type Key = (Scope, IpAddr);

struct Entry {
    failures: u32,
    pending: u32,
    last: Instant,
}

#[derive(Default)]
pub struct LoginThrottle {
    entries: Mutex<HashMap<Key, Entry>>,
}

#[derive(Clone)]
pub struct LoginGuard {
    throttle: Arc<LoginThrottle>,
    ip: IpAddr,
}

pub(crate) struct Attempt {
    throttle: Arc<LoginThrottle>,
    key: Key,
}

fn client_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V4(v4) => v4.into(),
        IpAddr::V6(v6) => IpAddr::V6((v6.to_bits() & (u128::MAX << 64)).into()),
    }
}

fn client_ip(peer: IpAddr, headers: &HeaderMap, trusted: &[IpNet]) -> IpAddr {
    let mut client = peer.to_canonical();
    for value in headers.get_all("x-forwarded-for").iter().rev() {
        let Ok(value) = value.to_str() else { break };
        for hop in value.rsplit(',') {
            if !trusted.iter().any(|net| net.contains(&client)) {
                return client;
            }
            let Ok(ip) = hop.trim().parse::<IpAddr>() else {
                return client;
            };
            client = ip.to_canonical();
        }
    }
    client
}

pub(super) fn trusted_proxies(config: &ServerConfig) -> Vec<IpNet> {
    config
        .get_json("trustedProxies")
        .and_then(|value| serde_json::from_value::<Vec<String>>(value).ok())
        .unwrap_or_default()
        .iter()
        .filter_map(|host| {
            let host = host.trim();
            host.parse().ok().or_else(|| {
                host.parse::<IpAddr>()
                    .ok()
                    .map(|ip| IpNet::from(ip.to_canonical()))
            })
        })
        .collect()
}

fn delay(failures: u32) -> Duration {
    failures
        .checked_sub(FREE_FAILURES)
        .map_or(Duration::ZERO, |extra| {
            Duration::from_secs((1_u64 << extra.min(6)).min(60))
        })
}

impl LoginThrottle {
    fn lock(&self) -> MutexGuard<'_, HashMap<Key, Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl LoginGuard {
    pub(super) fn from_request(
        throttle: &Arc<LoginThrottle>,
        request: &Request,
        trusted: &[IpNet],
    ) -> Self {
        let ip = request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |peer| {
                client_ip(peer.0.ip(), request.headers(), trusted)
            });
        Self {
            throttle: Arc::clone(throttle),
            ip: client_key(ip),
        }
    }

    pub(crate) fn begin(&self, scope: Scope) -> Result<Attempt, u64> {
        let key = (scope, self.ip);
        let mut entries = self.throttle.lock();
        let now = Instant::now();
        if entries.len() >= MAX_ENTRIES && !entries.contains_key(&key) {
            let oldest = entries
                .iter()
                .filter(|(_, entry)| entry.pending == 0)
                .min_by_key(|(_, entry)| entry.last)
                .map(|(key, _)| *key)
                .ok_or(1_u64)?;
            entries.remove(&oldest);
        }
        let entry = entries.entry(key).or_insert(Entry {
            failures: 0,
            pending: 0,
            last: now,
        });
        let elapsed = now.duration_since(entry.last);
        if elapsed >= FORGET_AFTER {
            entry.failures = 0;
        }
        let wait = delay(entry.failures).saturating_sub(elapsed);
        if !wait.is_zero() {
            return Err(wait.as_secs() + u64::from(wait.subsec_nanos() > 0));
        }
        if entry.pending >= FREE_FAILURES {
            return Err(1);
        }
        entry.pending += 1;
        drop(entries);
        Ok(Attempt {
            throttle: Arc::clone(&self.throttle),
            key,
        })
    }
}

impl Attempt {
    pub(crate) fn fail(self) {
        if let Some(entry) = self.throttle.lock().get_mut(&self.key) {
            entry.failures = entry.failures.saturating_add(1);
            entry.last = Instant::now();
        }
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        let mut entries = self.throttle.lock();
        if let Some(entry) = entries.get_mut(&self.key) {
            entry.pending -= 1;
            if entry.pending == 0 && entry.failures == 0 {
                entries.remove(&self.key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_success_cannot_erase_failures_or_blocks() {
        let guard = LoginGuard {
            throttle: Arc::default(),
            ip: Ipv4Addr::LOCALHOST.into(),
        };
        let valid = guard.begin(Scope::Login).unwrap();
        for _ in 0..FREE_FAILURES {
            guard.begin(Scope::Login).unwrap().fail();
        }
        assert_eq!(guard.begin(Scope::Login).err(), Some(1));
        drop(valid);
        assert_eq!(guard.begin(Scope::Login).err(), Some(1));
        assert!(guard.begin(Scope::Basic).is_ok());
        assert_eq!(
            (4..=12)
                .map(|count| delay(count).as_secs())
                .collect::<Vec<_>>(),
            [0, 1, 2, 4, 8, 16, 32, 60, 60]
        );
    }

    #[test]
    fn ipv6_clients_share_a_prefix_and_mapped_addresses_use_ipv4() {
        let key = |ip: &str| client_key(ip.parse().unwrap());
        assert_eq!(key("2001:db8::1"), key("2001:db8::ffff"));
        assert_ne!(key("2001:db8::1"), key("2001:db8:0:1::1"));
        assert_eq!(key("::ffff:127.0.0.1"), key("127.0.0.1"));
    }

    #[test]
    fn forwarded_chain_stops_at_first_untrusted_or_invalid_hop() {
        let mut headers = HeaderMap::new();
        headers.append("x-forwarded-for", "192.0.2.99, 192.0.2.1".parse().unwrap());
        headers.append("x-forwarded-for", "10.0.0.1".parse().unwrap());
        let peer = Ipv4Addr::LOCALHOST.into();
        let trusted = [
            "127.0.0.1/32".parse().unwrap(),
            "10.0.0.0/8".parse().unwrap(),
        ];
        assert_eq!(client_ip(peer, &headers, &[]), peer);
        assert_eq!(client_ip(peer, &headers, &trusted).to_string(), "192.0.2.1");
        headers.insert(
            "x-forwarded-for",
            "192.0.2.99, bad, 10.0.0.1".parse().unwrap(),
        );
        assert_eq!(client_ip(peer, &headers, &trusted).to_string(), "10.0.0.1");
    }
}
