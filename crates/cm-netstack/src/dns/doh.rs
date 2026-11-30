//! RFC 8484 over the account's authenticated loopback Xray endpoint.
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::Duration;

use crate::ProxyConfig;

pub(crate) fn client(config: &ProxyConfig) -> Option<reqwest::Client> {
    if config.host != "127.0.0.1" {
        return None;
    }
    let auth = config.auth.as_ref()?;
    let proxy = reqwest::Proxy::all(format!("socks5h://127.0.0.1:{}", config.port))
        .ok()?
        .basic_auth(&auth.username, &auth.password);
    let roots = webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .map(|der| reqwest::Certificate::from_der(der))
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    reqwest::Client::builder()
        .no_proxy()
        .proxy(proxy)
        .tls_certs_only(roots)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .ok()
}

pub(crate) async fn exchange(
    client: Option<&reqwest::Client>,
    dst: SocketAddrV4,
    query: &[u8],
) -> io::Result<Vec<u8>> {
    let failed = || io::Error::other("DNS over HTTPS through the account proxy failed");
    let url = match *dst.ip() {
        ip if ip == Ipv4Addr::new(8, 8, 8, 8) => "https://dns.google/dns-query",
        ip if ip == Ipv4Addr::new(1, 1, 1, 1) => "https://cloudflare-dns.com/dns-query",
        _ => return Err(failed()),
    };
    let mut res = client
        .ok_or_else(failed)?
        .post(url)
        .header("Content-Type", "application/dns-message")
        .header("Accept", "application/dns-message")
        .body(query.to_vec())
        .send()
        .await
        .map_err(|_| failed())?;
    if !res.status().is_success() {
        return Err(failed());
    }
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|_| failed())? {
        if chunk.len() > u16::MAX as usize - body.len() {
            return Err(failed());
        }
        body.extend_from_slice(&chunk);
    }
    if body.len() < 12 || body.get(..2) != query.get(..2) || body[2] & 0x80 == 0 {
        return Err(failed());
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProxyAuth;

    #[test]
    fn only_authenticated_loopback_cores_can_carry_https_dns() {
        let mut cfg = ProxyConfig {
            host: "127.0.0.1".to_owned(),
            port: 1080,
            auth: None,
        };
        assert!(client(&cfg).is_none());
        cfg.host = "example.invalid".to_owned();
        cfg.auth = Some(ProxyAuth {
            username: "local".into(),
            password: String::from("local").into(),
        });
        assert!(client(&cfg).is_none());
    }

    #[tokio::test]
    async fn a_missing_core_cannot_query_the_resolver() {
        assert!(
            exchange(
                None,
                SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 53),
                &[0; 17]
            )
            .await
            .is_err()
        );
    }
}
