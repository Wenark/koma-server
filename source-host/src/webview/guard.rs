use super::{Result, WebViewError};
use crate::net_guard::{NetGuard, is_private};
use std::net::IpAddr;
use url::Url;

pub(super) fn blocked_peer(response: &serde_json::Value, guard: &NetGuard) -> bool {
    response["remoteIPAddress"].as_str().is_some_and(|address| {
        !address.is_empty()
            && address
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .map_or(true, is_private)
            && !response["url"]
                .as_str()
                .and_then(|url| Url::parse(url).ok())
                .is_some_and(|url| guard.exempt(&url))
    })
}

pub(super) async fn check(input: &str, guard: Option<&NetGuard>) -> Result<Url> {
    let url = Url::parse(input)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(WebViewError::Blocked(input.to_owned()));
    }
    if let Some(guard) = guard {
        guard
            .check_resolved(&url)
            .await
            .map_err(|_| WebViewError::Blocked(input.to_owned()))?;
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::check;

    #[tokio::test]
    async fn guard_checks_canonical_hosts_and_schemes() {
        let guard = super::NetGuard::default();
        for host in [
            "localhost",
            "x.localhost.",
            "127.1",
            "2130706433",
            "10.0.1.2",
            "172.31.1.1",
            "192.168.0.1",
            "100.64.0.1",
            "169.254.169.254",
            "0.0.0.0",
            "224.0.0.1",
            "[::]",
            "[::1]",
            "[fe80::1]",
            "[fc00::1]",
            "[::ffff:127.0.0.1]",
        ] {
            let url = format!("http://{host}/");
            assert!(check(&url, Some(&guard)).await.is_err(), "{host}");
            assert!(check(&url, None).await.is_ok(), "{host}");
        }
        for url in [
            "file:///tmp/x",
            "about:blank",
            "javascript:1",
            "chrome://version",
            "data:,test",
            "devtools://x",
        ] {
            assert!(check(url, None).await.is_err());
        }
        assert!(check("https://8.8.8.8", Some(&guard)).await.is_ok());
    }
}
