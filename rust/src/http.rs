use anyhow::{Context, Result};
use std::time::Duration;
use url::Url;

/// External downloads follow shell HTTP(S) proxies; controller traffic never does.
pub fn external_agent(url: &Url, timeout: Duration) -> Result<ureq::Agent> {
    Ok(download_agent(url, shell_proxy(url)?)
        .timeout(timeout)
        .build())
}

pub fn download_agent(url: &Url, proxy: Option<ureq::Proxy>) -> ureq::AgentBuilder {
    let builder = ureq::AgentBuilder::new()
        .https_only(url.scheme() == "https")
        .try_proxy_from_env(false);
    match proxy {
        Some(proxy) => builder.proxy(proxy),
        None => builder,
    }
}

pub fn shell_proxy(url: &Url) -> Result<Option<ureq::Proxy>> {
    let bypass = std::env::var("no_proxy")
        .or_else(|_| std::env::var("NO_PROXY"))
        .unwrap_or_default();
    if bypasses(url, &bypass) {
        return Ok(None);
    }
    let key = format!("{}_proxy", url.scheme());
    std::env::var(&key)
        .or_else(|_| std::env::var(key.to_uppercase()))
        .ok()
        .filter(|s| !s.is_empty())
        .map(ureq::Proxy::new)
        .transpose()
        .context("当前终端代理地址无效，请检查代理环境变量。")
}

fn bypasses(url: &Url, list: &str) -> bool {
    let host = url.host_str().unwrap_or("").to_lowercase();
    let authority = format!("{host}:{}", url.port_or_known_default().unwrap_or(0));
    list.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .any(|entry| {
            let entry = entry.to_lowercase();
            let domain = entry.trim_start_matches('.');
            entry == "*"
                || entry == authority
                || host == domain
                || host.ends_with(&format!(".{domain}"))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_proxy_matches_hosts_domains_and_ports_without_matching_other_domains() {
        assert!(bypasses(
            &Url::parse("http://127.0.0.1:1234").unwrap(),
            "localhost,127.0.0.1"
        ));
        assert!(bypasses(
            &Url::parse("https://sub.example.com").unwrap(),
            ".example.com"
        ));
        assert!(!bypasses(
            &Url::parse("https://notexample.com").unwrap(),
            "example.com"
        ));
        assert!(bypasses(
            &Url::parse("https://example.com:8443").unwrap(),
            "example.com:8443"
        ));
        assert!(!bypasses(
            &Url::parse("https://example.com:443").unwrap(),
            "example.com:8443"
        ));
    }
}
