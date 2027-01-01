//! Only adapt the subscription envelope. Mihomo owns node parsing and validation.
use crate::{
    http::{download_agent, shell_proxy},
    storage::Cancellation,
    CORE_VERSION, LIMIT,
};
use anyhow::{anyhow, bail, Context, Result};
use base64::{
    engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD},
    Engine,
};
use std::{
    error::Error,
    io::{self, Read},
    time::Duration,
};
use ureq::{rustls, ErrorKind};
use url::Url;

fn parse(value: &str) -> Result<Url> {
    if value.chars().any(|c| c <= ' ' || c == '\x7f') {
        bail!("订阅链接不能包含空格或控制字符。")
    }
    Url::parse(value).map_err(|_| anyhow!("订阅链接格式有误，请重新粘贴。"))
}

pub fn subscription_url(value: &str) -> Result<Url> {
    let mut url = parse(value.trim())?;
    if matches!(url.scheme(), "clash" | "clash-verge") && url.host_str() == Some("install-config") {
        let mut links = url.query_pairs().filter(|(k, _)| k == "url");
        let link = links.next().context("一键导入链接缺少订阅地址。")?.1;
        if links.next().is_some() {
            bail!("一键导入链接包含多个订阅地址。")
        }
        url = parse(&link)?;
    }
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        bail!("请输入 HTTP 或 HTTPS 订阅链接。")
    }
    Ok(url)
}

// Never display ureq errors: even their source or redirected URL can contain a token.
fn download_error(err: ureq::Error) -> anyhow::Error {
    use rustls::CertificateError::*;
    if let ureq::Error::Status(code, _) = err {
        let hint = match code {
            401 | 403 => "请确认订阅权限和有效期",
            404 | 410 => "请重新获取订阅地址",
            429 => "请求过于频繁，请稍后重试",
            500..=599 => "订阅服务异常，请稍后重试",
            _ => "请检查订阅地址",
        };
        return anyhow!("订阅 HTTP {code}，{hint}。");
    }
    let source = err.source().and_then(|s| s.downcast_ref::<io::Error>());
    if let Some(rustls::Error::InvalidCertificate(reason)) = source
        .and_then(io::Error::get_ref)
        .and_then(|e| e.downcast_ref::<rustls::Error>())
    {
        return match reason {
            Expired | ExpiredContext { .. } => {
                anyhow!("订阅证书已过期，请检查系统时间或联系服务商更新证书。")
            }
            NotValidYet | NotValidYetContext { .. } => {
                anyhow!("订阅证书尚未生效，请检查系统时间。")
            }
            _ => anyhow!("订阅证书校验失败，请向服务商确认 HTTPS 地址和证书。"),
        };
    }
    match err.kind() {
        ErrorKind::Dns => anyhow!("订阅域名解析失败，请检查地址和 DNS。"),
        ErrorKind::InsecureRequestHttpsOnly => anyhow!("已拒绝订阅从 HTTPS 跳转到 HTTP。"),
        ErrorKind::TooManyRedirects => anyhow!("订阅重定向次数过多，请更新地址。"),
        _ if source.is_some_and(|e| e.kind() == io::ErrorKind::TimedOut) => {
            anyhow!("订阅下载超时，请检查网络。")
        }
        _ => anyhow!("订阅连接失败，请检查网络和代理设置。"),
    }
}

pub fn fetch(url: &Url, cancel: &Cancellation) -> Result<Vec<u8>> {
    let download = |proxy| {
        let response = download_agent(url, proxy)
            .timeout_connect(Duration::from_secs(6))
            .timeout(Duration::from_secs(30))
            .build()
            .request_url("GET", url)
            .set("User-Agent", &format!("clash.meta/{CORE_VERSION}"))
            .call()
            .map_err(|e| {
                let retry = !matches!(e, ureq::Error::Status(401 | 404 | 410 | 429, _));
                (download_error(e), retry)
            })?;
        read_body(response, cancel).map_err(|e| (e, true))
    };
    cancel.checkpoint()?;
    let body = match download(None) {
        Ok(body) => body,
        Err((error, false)) => return Err(error),
        Err((direct, true)) => {
            cancel.checkpoint()?;
            let Some(proxy) = shell_proxy(url).map_err(|e| anyhow!("直连：{direct} 代理：{e}"))?
            else {
                return Err(direct);
            };
            download(Some(proxy)).map_err(|(err, _)| {
                if err.is::<crate::storage::Cancelled>() {
                    err
                } else {
                    anyhow!("直连：{direct} 代理：{err}")
                }
            })?
        }
    };
    normalize(body)
}

fn read_body(response: ureq::Response, cancel: &Cancellation) -> Result<Vec<u8>> {
    subscription_url(response.get_url())?;
    let mut reader = response.into_reader().take((LIMIT + 1) as u64);
    let mut body = Vec::new();
    let mut buffer = [0; 65536];
    loop {
        cancel.checkpoint()?;
        let read = reader.read(&mut buffer);
        cancel.checkpoint()?;
        let count = read.context("订阅读取中断，请检查网络。")?;
        if count == 0 {
            break;
        }
        body.extend_from_slice(&buffer[..count]);
    }
    if body.is_empty() || body.len() > LIMIT {
        bail!("订阅为空或超过 10 MB，请检查链接。")
    }
    Ok(body)
}

fn decode_envelope(mut body: Vec<u8>) -> Result<Vec<u8>> {
    if body.starts_with(b"\xef\xbb\xbf") {
        body.drain(..3);
    }
    // Native YAML and node URIs contain a colon. Avoid copying or decoding either.
    if !body.contains(&b':') && !body.contains(&b'<') {
        body.retain(|c| !c.is_ascii_whitespace());
        let engine = if body.contains(&b'-') || body.contains(&b'_') {
            URL_SAFE_NO_PAD
        } else {
            STANDARD_NO_PAD
        };
        while body.last() == Some(&b'=') {
            body.pop();
        }
        body = engine
            .decode(&body)
            .context("订阅无法识别，请复制 Clash 订阅地址。")?;
    }
    Ok(body)
}

fn normalize(body: Vec<u8>) -> Result<Vec<u8>> {
    let body = decode_envelope(body)?;
    let mut text = String::from_utf8(body).context("订阅内容不是 UTF-8 文本。")?;
    if text.starts_with('\u{feff}') {
        text.remove(0);
    }
    let start = text.trim_start();
    if start.is_empty() {
        bail!("订阅内容为空，请检查链接和套餐状态。")
    }
    if start.starts_with('<') {
        bail!("订阅返回了网页，请复制订阅地址并检查访问权限。")
    }
    if start.starts_with("- ") || start.starts_with('[') {
        text.insert_str(
            0,
            if start.starts_with('[') {
                "proxies: "
            } else {
                "proxies:\n"
            },
        );
    } else if text.contains("Proxy:") && !text.lines().any(|line| line.starts_with("proxies:")) {
        if let Some(pos) = text
            .match_indices("Proxy:")
            .map(|(i, _)| i)
            .find(|&i| i == 0 || text.as_bytes()[i - 1] == b'\n')
        {
            text.replace_range(pos..pos + 5, "proxies");
        }
    }
    // Mihomo's YAML reader rejects JSON surrogate pairs (e.g. escaped flag emoji).
    // Re-encode only complete JSON values, never substitute escapes in arbitrary YAML.
    if text.contains(r"\ud") || text.contains(r"\uD") {
        let json = text.trim_start();
        let value = json.strip_prefix("proxies:").unwrap_or(json).trim_start();
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(value) {
            if parsed.is_array() {
                text = format!("proxies: {parsed}");
            } else if json.starts_with('{') {
                text = parsed.to_string();
            }
        }
    }
    if text.len() > LIMIT {
        bail!("转换后订阅超过 10 MB。")
    }
    Ok(text.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unwraps_one_url_without_losing_signed_parameters() {
        let direct = "https://example.org/sub?token=a%2Bb&flag=1";
        for scheme in ["clash", "clash-verge"] {
            let mut link = Url::parse(&format!("{scheme}://install-config")).unwrap();
            link.query_pairs_mut()
                .append_pair("url", direct)
                .append_pair("name", "Demo");
            assert_eq!(subscription_url(link.as_str()).unwrap().as_str(), direct);
            link.query_pairs_mut().append_pair("url", direct);
            assert!(subscription_url(link.as_str()).is_err());
        }
        for bad in [
            "file:///local",
            "https://user:pass@example.org",
            "https://example.org/%0asecret",
        ] {
            assert!(subscription_url(&format!("clash://install-config?url={bad}")).is_err());
        }
    }

    #[test]
    fn native_documents_and_legacy_keys() {
        let native = b"# Proxy: example\nproxies:\n  - {name: 'Proxy: a'}";
        assert_eq!(normalize(native.to_vec()).unwrap(), native);
        let legacy = b"port: 7890\r\nProxy: []\r\n";
        assert_eq!(
            normalize(legacy.to_vec()).unwrap(),
            b"port: 7890\r\nproxies: []\r\n"
        );
        let indented = b"  - {name: foo}\n  - {name: bar}";
        assert_eq!(
            normalize(indented.to_vec()).unwrap(),
            [b"proxies:\n".as_slice(), indented].concat()
        );
    }

    #[test]
    fn decodes_one_envelope_and_preserves_flag_names() {
        let data = "proxies:\n  - {name: '🇭🇰 HK 01'}\n";
        for engine in [STANDARD_NO_PAD, URL_SAFE_NO_PAD] {
            let encoded = engine.encode(data);
            let wrapped = format!("\u{feff}{}\r\n{}=", &encoded[..8], &encoded[8..]);
            assert_eq!(normalize(wrapped.into_bytes()).unwrap(), data.as_bytes());
        }
    }

    #[test]
    fn tls_and_timeout_errors_do_not_echo_request_details() {
        use rustls::CertificateError::*;
        for (reason, expected) in [
            (Expired, "已过期"),
            (NotValidYet, "尚未生效"),
            (UnknownIssuer, "校验失败"),
        ] {
            let source = io::Error::other(rustls::Error::InvalidCertificate(reason));
            assert!(download_error(source.into()).to_string().contains(expected));
        }
        let timed_out = io::Error::new(io::ErrorKind::TimedOut, "PRIVATE");
        let message = download_error(timed_out.into()).to_string();
        assert!(message.contains("超时") && !message.contains("PRIVATE"));
    }

    #[test]
    fn escaped_json_flags_are_utf8_but_literal_backslashes_survive() {
        let json = br#"{"proxies":[{"name":"\ud83c\udded\ud83c\uddf0","password":"\\ud83c"}]}"#;
        let data = normalize(json.to_vec()).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&data).unwrap();
        assert!(std::str::from_utf8(&data).unwrap().contains("🇭🇰"));
        assert_eq!(value["proxies"][0]["password"], r"\ud83c");
    }

    #[test]
    fn rejects_empty_html_binary_and_over_limit_wrapped_lists() {
        for bad in [b" ".as_slice(), b"<html>secret</html>", b"\xff:"] {
            assert!(normalize(bad.to_vec()).is_err());
        }
        let mut large = b"- a: b".to_vec();
        large.resize(LIMIT, b' ');
        assert!(normalize(large).is_err());
    }
}
