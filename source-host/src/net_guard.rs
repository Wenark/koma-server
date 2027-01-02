use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use suwayomi_config::ServerConfig;
use url::{Host, Url};

const MAX_REDIRECTS: usize = 10;
const PRIVATE_HOSTS: &str = "extensionPrivateHosts";

pub(crate) fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_multicast()
                || ip.is_broadcast()
                || matches!(ip.octets(), [100, 64..=127, _, _] | [0, _, _, _])
        }
        IpAddr::V6(ip) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_multicast()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip.to_ipv4_mapped().is_some()
                || matches!(ip.segments(), [0x64, 0xff9b, ..])
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error(
        "Extensions cannot reach private address {0}. Add it to server.extensionPrivateHosts to allow it"
    )]
    Private(String),
    #[error("Unsupported extension URL")]
    Invalid,
    #[error(transparent)]
    Dns(#[from] std::io::Error),
}

#[derive(Clone, Default)]
pub(crate) struct NetGuard {
    hosts: Arc<[String]>,
}

fn bare(host: &str) -> &str {
    host.trim_end_matches('.').trim_matches(['[', ']'])
}

impl NetGuard {
    pub(crate) fn new(config: Option<&ServerConfig>) -> Self {
        let hosts = config
            .and_then(|cfg| cfg.get_json(PRIVATE_HOSTS))
            .and_then(|value| serde_json::from_value::<Vec<String>>(value).ok())
            .unwrap_or_default();
        Self {
            hosts: hosts.into(),
        }
    }

    pub(crate) fn exempt(&self, url: &Url) -> bool {
        url.host_str().is_some_and(|host| self.allowed(host))
    }

    fn allowed(&self, host: &str) -> bool {
        self.hosts
            .iter()
            .any(|allowed| bare(allowed.trim()).eq_ignore_ascii_case(bare(host)))
    }

    pub(crate) fn check(&self, url: &Url) -> Result<(), Error> {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(Error::Invalid);
        }
        let private = match url.host().ok_or(Error::Invalid)? {
            Host::Ipv4(ip) => is_private(ip.into()),
            Host::Ipv6(ip) => is_private(ip.into()),
            Host::Domain(domain) => {
                let name = bare(domain);
                name == "localhost" || name.ends_with(".localhost")
            }
        };
        if private && !self.exempt(url) {
            return Err(Error::Private(
                url.host_str().unwrap_or_default().to_owned(),
            ));
        }
        Ok(())
    }

    async fn resolve_host(&self, host: &str) -> Result<Vec<SocketAddr>, Error> {
        let found: Vec<_> = tokio::net::lookup_host((host, 0)).await?.collect();
        if found.is_empty()
            || (!self.allowed(host) && found.iter().any(|addr| is_private(addr.ip())))
        {
            return Err(Error::Private(host.to_owned()));
        }
        Ok(found)
    }

    pub(crate) async fn check_resolved(&self, url: &Url) -> Result<(), Error> {
        self.check(url)?;
        if let Some(domain) = url.domain() {
            self.resolve_host(domain).await?;
        }
        Ok(())
    }

    pub(crate) fn redirect_policy(&self) -> reqwest::redirect::Policy {
        let guard = self.clone();
        reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() > MAX_REDIRECTS {
                return attempt.error("too many redirects");
            }
            match guard.check(attempt.url()) {
                Ok(()) => attempt.follow(),
                Err(message) => attempt.error(message),
            }
        })
    }
}

impl Resolve for NetGuard {
    fn resolve(&self, name: Name) -> Resolving {
        let guard = self.clone();
        Box::pin(async move {
            let found = guard.resolve_host(name.as_str()).await?;
            Ok({
                let addresses: Addrs = Box::new(found.into_iter());
                addresses
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use suwayomi_source_api::{Http, Request};

    use super::*;
    use crate::HostHttp;

    fn config(hosts: &str) -> (tempfile::TempDir, Arc<ServerConfig>) {
        let dir = tempfile::tempdir().unwrap();
        let props = HashMap::from([(
            format!("{}{PRIVATE_HOSTS}", suwayomi_config::PREFIX),
            hosts.to_owned(),
        )]);
        let config = ServerConfig::open(dir.path(), props).unwrap();
        (dir, Arc::new(config))
    }

    #[test]
    fn private_literals_are_refused_unless_listed() {
        let guard = NetGuard::new(None);
        for url in [
            "http://127.0.0.1:4567/api/graphql",
            "http://2130706433/",
            "http://0x7f.1/",
            "http://localhost./",
            "http://100.64.0.1/",
            "http://100.127.255.255/",
            "http://172.16.0.1/",
            "http://10.0.0.1/",
            "http://0.0.0.0/",
            "http://224.0.0.1/",
            "http://[::]/",
            "http://[ff02::1]/",
            "http://[fe80::1]/",
            "http://[fd00::1]/",
            "http://[64:ff9b:1::1]/",
            "http://a.localhost/",
            "http://192.168.1.1/",
            "http://169.254.169.254/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://[64:ff9b::7f00:1]/",
        ] {
            assert!(guard.check(&Url::parse(url).unwrap()).is_err(), "{url}");
        }
        assert!(
            guard
                .check(&Url::parse("https://8.8.8.8/").unwrap())
                .is_ok()
        );
        let (_dir, config) = config("[\"192.168.1.5\", \"[::1]\"]");
        let guard = NetGuard::new(Some(&config));
        assert!(
            guard
                .check(&Url::parse("http://192.168.1.5:25600/").unwrap())
                .is_ok()
        );
        assert!(guard.check(&Url::parse("http://[::1]/").unwrap()).is_ok());
        assert!(
            guard
                .check(&Url::parse("http://192.168.1.6/").unwrap())
                .is_err()
        );
    }

    #[tokio::test]
    async fn names_resolving_to_private_addresses_are_refused() {
        let guard = NetGuard::new(None);
        assert!(guard.resolve("localhost".parse().unwrap()).await.is_err());
        let (_dir, config) = config("[\"localhost\"]");
        let guard = NetGuard::new(Some(&config));
        assert!(guard.resolve("localhost".parse().unwrap()).await.is_ok());
    }

    #[tokio::test]
    async fn redirects_to_unlisted_private_addresses_are_refused() {
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = Arc::clone(&hits);
        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = target.local_addr().unwrap().port();
        let router = axum::Router::new()
            .route(
                "/go",
                axum::routing::get(move || async move {
                    axum::response::Redirect::temporary(&format!("http://127.0.0.1:{port}/secret"))
                }),
            )
            .route(
                "/secret",
                axum::routing::get(move || async move {
                    seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    "secret"
                }),
            );
        tokio::spawn(async move { axum::serve(target, router).await });
        let (_dir, config) = config("[\"localhost\"]");
        let http = HostHttp::with_config("test", Some(config)).unwrap();
        let direct = http
            .send(Request::get(format!("http://localhost:{port}/secret")))
            .await
            .unwrap();
        assert_eq!(direct.code, 200);
        let error = http
            .send(Request::get(format!("http://localhost:{port}/go")))
            .await
            .unwrap_err();
        assert!(
            matches!(error, crate::SourceError::Other(ref reason) if reason.contains("private address 127.0.0.1")),
            "{error:?}"
        );
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
