//! The public-URL fetch guard, shared by every feature that downloads
//! something a user supplied: the animated-emoji tools and the watched-group
//! import.
//!
//! Port of `HttpURLInputStream.get(url, PUBLIC_ONLY)` in Java — a fetch that
//! refuses anything but HTTPS, refuses embedded credentials, resolves the
//! host and refuses private, loopback, link-local, carrier-grade-NAT,
//! documentation and other special addresses, re-validates on every
//! redirect, caps the number of redirects, and streams with a hard byte
//! limit so a hostile response can't exhaust memory.
//!
//! This lived inside the animated-emoji command; it is shared here because
//! the second caller (importing watched groups from a URL) needs exactly the
//! same protections, and a second copy would be one to forget to fix.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// How long one download may take in all, redirects included. Without it a
/// server sending a byte at a time could hold a download open for good.
const DOWNLOAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Which websites may be asked for something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sites {
    /// Any, for whoever runs Celeste or the server.
    Any,
    /// Only [`KNOWN_SITES`]. A website sees the internet address of whoever
    /// asks it for something, and anybody can have one: with a link of their
    /// own, somebody could find out where Celeste runs.
    Known,
}

/// Where GIFs come from, and what doesn't show its visitors to its users.
const KNOWN_SITES: &[&str] = &[
    "tenor.com",
    "giphy.com",
    "imgur.com",
    "discordapp.com",
    "discordapp.net",
    "7tv.app",
    "betterttv.net",
    "frankerfacez.com",
];

impl Sites {
    fn include(self, url: &reqwest::Url) -> bool {
        let host = url.host_str().unwrap_or_default().trim_end_matches('.');
        self == Sites::Any
            || KNOWN_SITES.iter().any(|site| host.strip_suffix(site).is_some_and(|rest| rest.is_empty() || rest.ends_with('.')))
    }
}

pub async fn download_public(url: reqwest::Url, limit: usize, sites: Sites) -> Result<Vec<u8>, String> {
    within(DOWNLOAD_TIMEOUT, download(url, limit, sites)).await
}

async fn within<T>(
    limit: std::time::Duration,
    work: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    tokio::time::timeout(limit, work)
        .await
        .unwrap_or_else(|_| Err(format!("the server took longer than {} seconds", limit.as_secs())))
}

async fn download(mut url: reqwest::Url, limit: usize, sites: Sites) -> Result<Vec<u8>, String> {
    for _ in 0..=5 {
        if !sites.include(&url) {
            return Err(format!(
                "only links to {} are taken from you, because any other website would see where Celeste connects from. Save the GIF and use `from-file`, or ask a server admin",
                KNOWN_SITES.join(", ")
            ));
        }
        // The request goes to the address that was checked, never to a
        // second lookup of the name. Checking one lookup and connecting by
        // another let a hostile DNS server answer "public" for the check
        // and an address on the local network for the download.
        let addresses = public_addresses(&url).await?;
        let host = url.host_str().unwrap_or_default().to_string();
        let client = reqwest::Client::builder()
            // A proxy, where one is set, looks the name up itself. It can't
            // be led to this network by that: nothing there can prove to be
            // that website, which https asks of it.
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(celeste_core::identity::user_agent())
            .resolve_to_addrs(&host, &addresses)
            .build()
            .map_err(|err| err.to_string())?;
        let mut response = client
            .get(url.clone())
            .header(reqwest::header::ACCEPT, "image/gif,text/html;q=0.5")
            .send()
            .await
            .map_err(|err| err.to_string())?;
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| "redirect response omitted Location".to_string())?;
            url = url.join(location).map_err(|err| err.to_string())?;
            continue;
        }
        if !response.status().is_success() {
            return Err(format!("HTTP {}", response.status()));
        }
        if response
            .content_length()
            .is_some_and(|length| length > limit as u64)
        {
            return Err(format!("it is larger than the {} MB allowed", limit / (1024 * 1024)));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|err| err.to_string())? {
            if bytes.len().saturating_add(chunk.len()) > limit {
                return Err(format!("it is larger than the {} MB allowed", limit / (1024 * 1024)));
            }
            bytes.extend_from_slice(&chunk);
        }
        return Ok(bytes);
    }
    Err("too many redirects".into())
}

/// The addresses `url` resolves to, all of them public, or why not.
async fn public_addresses(url: &reqwest::Url) -> Result<Vec<std::net::SocketAddr>, String> {
    // Anything on the way can change what a plain http address answers.
    if url.scheme() != "https" {
        return Err("only https:// addresses are accepted: a plain http download can be altered on the way".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URLs containing credentials are not accepted".into());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "URL has no host".to_string())?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| "URL has no usable port".to_string())?;
    let addresses: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|err| format!("could not resolve host: {err}"))?
        .collect();
    if addresses.is_empty() || addresses.iter().any(|address| !is_public_ip(address.ip())) {
        return Err("URL resolves to a non-public address".into());
    }
    Ok(addresses)
}

pub fn is_public_ip(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => is_public_v6(ip),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.is_unspecified()
        || ip.is_documentation()
        || octets[0] == 0
        || (octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
        || (octets[0] == 100 && (64..=127).contains(&octets[1]))
        || (octets[0] == 198 && (octets[1] == 18 || octets[1] == 19))
        || octets[0] >= 240)
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    if let Some(ip) = ip.to_ipv4_mapped() {
        return is_public_v4(ip);
    }
    let segments = ip.segments();
    let embedded = |high: u16, low: u16| {
        Ipv4Addr::new((high >> 8) as u8, high as u8, (low >> 8) as u8, low as u8)
    };
    // Addresses that carry an IPv4 one, which is where the traffic ends up:
    // NAT64 (how an IPv6-only network reaches ordinary sites, so it has to
    // keep working for public ones) and 6to4.
    if segments[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return is_public_v4(embedded(segments[6], segments[7]));
    }
    if segments[0] == 0x2002 {
        return is_public_v4(embedded(segments[1], segments[2]));
    }
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (segments[0] & 0xfe00) == 0xfc00
        || (segments[0] & 0xffc0) == 0xfe80
        // The old site-local range.
        || (segments[0] & 0xffc0) == 0xfec0
        // `::a.b.c.d`, the old way to write an IPv4 address.
        || segments[..6] == [0; 6]
        // Locally used NAT64, Teredo, and the discard range.
        || (segments[0] == 0x64 && segments[1] == 0xff9b && segments[2] == 1)
        || (segments[0] == 0x2001 && segments[1] == 0)
        || segments[..4] == [0x100, 0, 0, 0]
        || (segments[0] == 0x2001 && segments[1] == 0x0db8))
}

/// Convenience for callers that want text (the CSV/JSON watched-group
/// import), with the same guarantees as [`download_public`].
pub async fn download_public_text(url: &str, limit: usize) -> Result<String, String> {
    let parsed = reqwest::Url::parse(url).map_err(|err| format!("not a valid URL: {err}"))?;
    let bytes = download_public(parsed, limit, Sites::Any).await?;
    String::from_utf8(bytes).map_err(|_| "response was not valid UTF-8 text".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_https_and_only_known_sites_for_most_people() {
        let refused = |url: &str, sites| {
            let url = reqwest::Url::parse(url).unwrap();
            async move { download(url, 1, sites).await.unwrap_err() }
        };
        for plain in ["http://media.tenor.com/a.gif", "ftp://tenor.com/a"] {
            assert!(refused(plain, Sites::Known).await.contains("only https"), "{plain}");
        }
        for other in ["https://eviltenor.com/a", "https://tenor.com.evil.test/a", "https://evil.test/tenor.com", "https://1.1.1.1/a"] {
            assert!(refused(other, Sites::Known).await.contains("where Celeste connects from"), "{other}");
        }
        assert!(refused("https://user:pw@example.com/a", Sites::Any).await.contains("credentials"));
        assert!(refused("https://127.0.0.1/a", Sites::Any).await.contains("non-public"));
        for known in ["https://tenor.com/view/x", "https://media1.tenor.com/a.gif", "https://cdn.discordapp.com./a", "https://i.imgur.com/a"] {
            assert!(Sites::Known.include(&reqwest::Url::parse(known).unwrap()), "{known}");
        }
    }

    #[test]
    fn rejects_private_and_special_addresses() {
        for address in [
            "127.0.0.1",
            "10.0.0.1",
            "169.254.1.1",
            "100.64.0.1",
            "::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "fc00::1",
            "fe80::1",
            "fec0::1",
            "::127.0.0.1",
            "64:ff9b::7f00:1",
            "64:ff9b::192.168.0.1",
            "64:ff9b:1::1",
            "2002:7f00:1::",
            "2002:c0a8:1::1",
            "2001::1",
            "192.0.0.1",
        ] {
            assert!(!is_public_ip(address.parse().unwrap()), "{address}");
        }
        assert!(is_public_ip("1.1.1.1".parse().unwrap()));
        assert!(is_public_ip("2606:4700:4700::1111".parse().unwrap()));
        // An IPv6-only network reaching an ordinary site.
        assert!(is_public_ip("64:ff9b::1.1.1.1".parse().unwrap()));
        assert!(is_public_ip("2001:4860:4860::8888".parse().unwrap()));
    }

    #[tokio::test]
    async fn a_download_that_never_finishes_is_given_up() {
        let short = std::time::Duration::from_millis(20);
        let stuck = within(short, std::future::pending::<Result<(), String>>()).await;
        assert!(stuck.unwrap_err().contains("took longer"));
        assert_eq!(within(DOWNLOAD_TIMEOUT, async { Ok(7) }).await, Ok(7));
    }
}
