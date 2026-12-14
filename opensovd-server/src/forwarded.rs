// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! Host and scheme of the client-facing URL behind a reverse proxy.
//!
//! Public so that other SOVD servers built on this crate, such as the classic
//! diagnostic adapter, resolve forwarding headers the same way.

use std::net::IpAddr;
use std::str::FromStr;

use http::HeaderMap;
use http::uri::Authority;
use thiserror::Error;

const FORWARDED: &str = "forwarded";
const X_FORWARDED_HOST: &str = "x-forwarded-host";
const X_FORWARDED_PROTO: &str = "x-forwarded-proto";

/// A peer address or a network of peer addresses whose forwarding headers
/// are trusted: `10.0.0.1`, `10.0.0.0/8` or `fd00::/8`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrustedProxy {
    addr: IpAddr,
    prefix: u8,
}

#[derive(Debug, Error)]
#[error("invalid trusted proxy `{0}`: expected an IP address or CIDR such as 10.0.0.0/8")]
pub struct ParseTrustedProxyError(String);

impl FromStr for TrustedProxy {
    type Err = ParseTrustedProxyError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || ParseTrustedProxyError(s.to_string());
        let (addr, prefix) = match s.split_once('/') {
            Some((addr, prefix)) => (addr, Some(prefix)),
            None => (s, None),
        };
        let addr: IpAddr = addr.parse().map_err(|_| err())?;
        let max = u8::try_from(bits_in(addr)).map_err(|_| err())?;
        let prefix = match prefix {
            Some(p) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
                p.parse().map_err(|_| err())?
            }
            Some(_) => return Err(err()),
            None => max,
        };
        if prefix > max {
            return Err(err());
        }
        let (addr, prefix) = match addr {
            IpAddr::V6(addr) if prefix >= 96 => {
                if let Some(addr) = addr.to_ipv4_mapped() {
                    (IpAddr::V4(addr), prefix.saturating_sub(96))
                } else {
                    (IpAddr::V6(addr), prefix)
                }
            }
            _ => (addr, prefix),
        };
        Ok(Self { addr, prefix })
    }
}

fn bits_in(addr: IpAddr) -> u32 {
    if addr.is_ipv4() { 32 } else { 128 }
}

impl TrustedProxy {
    fn contains(&self, ip: IpAddr) -> bool {
        let (net, ip) = match (self.addr, ip) {
            (IpAddr::V4(net), ip) => {
                let IpAddr::V4(ip) = ip.to_canonical() else {
                    return false;
                };
                (u128::from(u32::from(net)), u128::from(u32::from(ip)))
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => (u128::from(net), u128::from(ip)),
            _ => return false,
        };
        let shift = bits_in(self.addr).saturating_sub(u32::from(self.prefix));
        net.checked_shr(shift).unwrap_or(0) == ip.checked_shr(shift).unwrap_or(0)
    }
}

/// Whether `peer`, the IP address of the connection, is one of `proxies`.
/// A peer without an IP address, such as a Unix socket peer, is never
/// trusted: any local process may connect and set headers.
#[must_use]
pub fn is_trusted(proxies: &[TrustedProxy], peer: Option<IpAddr>) -> bool {
    peer.is_some_and(|ip| proxies.iter().any(|p| p.contains(ip)))
}

/// The host of the client-facing URL: `host=` of the last `Forwarded`
/// element, else the last `X-Forwarded-Host`. `None` if neither is a valid
/// `host[:port]`. Only call it for a request from a trusted proxy.
#[must_use]
pub fn host(headers: &HeaderMap) -> Option<String> {
    forwarded_param(headers, "host")
        .filter(|h| valid_host(h))
        .or_else(|| last_value(headers, X_FORWARDED_HOST).filter(|h| valid_host(h)))
}

/// The scheme of the client-facing URL: `proto=` of the last `Forwarded`
/// element, else the last `X-Forwarded-Proto`. `None` if neither is `http`
/// or `https`. Only call it for a request from a trusted proxy.
#[must_use]
pub fn scheme(headers: &HeaderMap) -> Option<&'static str> {
    forwarded_param(headers, "proto")
        .and_then(|p| valid_scheme(&p))
        .or_else(|| last_value(headers, X_FORWARDED_PROTO).and_then(|p| valid_scheme(&p)))
}

fn valid_scheme(s: &str) -> Option<&'static str> {
    if s.eq_ignore_ascii_case("http") {
        Some("http")
    } else if s.eq_ignore_ascii_case("https") {
        Some("https")
    } else {
        None
    }
}

fn last_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let value = headers
        .get_all(name)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .next_back()?;
    Some(value.rsplit(',').next()?.trim().to_string())
}

/// The value of parameter `name` in the last element of the `Forwarded`
/// header (RFC 7239). Elements are separated by commas, pairs by semicolons;
/// values are tokens or quoted strings, which may hold both separators.
fn forwarded_param(headers: &HeaderMap, name: &str) -> Option<String> {
    let value = headers
        .get_all(FORWARDED)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .next_back()?;
    let mut quoted = false;
    let mut escaped = false;
    let mut element = 0;
    for (index, c) in value.char_indices() {
        if escaped {
            escaped = false;
        } else if quoted && c == '\\' {
            escaped = true;
        } else if c == '"' {
            quoted = !quoted;
        } else if c == ',' && !quoted {
            element = index.saturating_add(c.len_utf8());
        }
    }
    let mut chars = value.get(element..)?.chars();
    let mut pair = String::new();
    let mut quoted = false;
    let mut found = None;
    let mut finish = |pair: &mut String| {
        if found.is_none()
            && let Some((key, val)) = pair.split_once('=')
            && key.trim().eq_ignore_ascii_case(name)
        {
            found = unquote(val.trim());
        }
        pair.clear();
    };
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                pair.push(c);
            }
            '\\' if quoted => {
                pair.push(c);
                pair.extend(chars.next());
            }
            ';' if !quoted => finish(&mut pair),
            _ => pair.push(c),
        }
    }
    finish(&mut pair);
    found
}

fn unquote(value: &str) -> Option<String> {
    let Some(inner) = value.strip_prefix('"') else {
        return Some(value.to_string());
    };
    let inner = inner.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        out.push(if c == '\\' { chars.next()? } else { c });
    }
    Some(out)
}

/// A syntactically valid `host[:port]`: a registered name or IPv4 address,
/// or a bracketed IPv6 address, with an optional non-zero port. No userinfo,
/// path or anything else that would change the meaning of a link.
fn valid_host(host: &str) -> bool {
    let Ok(authority) = host.parse::<Authority>() else {
        return false;
    };
    if authority.as_str().contains('@')
        || authority.as_str().ends_with(':')
        || authority.port_u16() == Some(0)
    {
        return false;
    }
    let name = authority.host();
    if authority
        .as_str()
        .strip_prefix(name)
        .is_some_and(|suffix| !suffix.is_empty())
        && authority.port_u16().is_none()
    {
        return false;
    }
    if let Some(name) = name
        .strip_prefix('[')
        .and_then(|name| name.strip_suffix(']'))
    {
        name.parse::<std::net::Ipv6Addr>().is_ok()
    } else {
        valid_name(name)
    }
}

fn valid_name(name: &str) -> bool {
    name.len() <= 253
        && name.split('.').all(|label| {
            label
                .as_bytes()
                .first()
                .zip(label.as_bytes().last())
                .is_some_and(|(first, last)| {
                    first.is_ascii_alphanumeric()
                        && last.is_ascii_alphanumeric()
                        && label.len() <= 63
                        && label
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
        })
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use http::HeaderValue;

    use super::*;
    use crate::connect_info::{ConnectInfo, TcpConnectInfo};

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(
                http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        map
    }

    fn tcp(addr: &str) -> ConnectInfo {
        ConnectInfo::Tcp(TcpConnectInfo {
            remote_addr: addr.parse::<SocketAddr>().unwrap(),
        })
    }

    fn proxies(list: &[&str]) -> Vec<TrustedProxy> {
        list.iter().map(|p| p.parse().unwrap()).collect()
    }

    #[test]
    fn forwarded_host_and_proto() {
        let h = headers(&[(
            "forwarded",
            "for=192.0.2.1;host=api.example.com;proto=https",
        )]);
        assert_eq!(host(&h).as_deref(), Some("api.example.com"));
        assert_eq!(scheme(&h), Some("https"));
    }

    #[test]
    fn forwarded_is_case_insensitive_and_unquoted() {
        let h = headers(&[("forwarded", "Host=\"api.example.com:8443\"; PROTO=HTTPS")]);
        assert_eq!(host(&h).as_deref(), Some("api.example.com:8443"));
        assert_eq!(scheme(&h), Some("https"));
    }

    #[test]
    fn forwarded_quoted_ipv6_host() {
        let h = headers(&[("forwarded", "host=\"[2001:db8::1]:8443\"")]);
        assert_eq!(host(&h).as_deref(), Some("[2001:db8::1]:8443"));
    }

    #[test]
    fn x_forwarded() {
        let h = headers(&[
            ("x-forwarded-host", "api.example.com"),
            ("x-forwarded-proto", "https"),
        ]);
        assert_eq!(host(&h).as_deref(), Some("api.example.com"));
        assert_eq!(scheme(&h), Some("https"));
    }

    #[test]
    fn forwarded_wins_over_x_forwarded() {
        let h = headers(&[
            ("forwarded", "host=a.example;proto=https"),
            ("x-forwarded-host", "b.example"),
            ("x-forwarded-proto", "http"),
        ]);
        assert_eq!(host(&h).as_deref(), Some("a.example"));
        assert_eq!(scheme(&h), Some("https"));
    }

    #[test]
    fn each_field_falls_through_on_its_own() {
        let h = headers(&[
            ("forwarded", "proto=https"),
            ("x-forwarded-host", "b.example"),
        ]);
        assert_eq!(host(&h).as_deref(), Some("b.example"));
        assert_eq!(scheme(&h), Some("https"));
    }

    #[test]
    fn only_the_last_element_counts() {
        let h = headers(&[(
            "forwarded",
            "for=1.1.1.1;host=client.example;proto=https, host=hop.example;proto=http",
        )]);
        assert_eq!(host(&h).as_deref(), Some("hop.example"));
        assert_eq!(scheme(&h), Some("http"));

        let h = headers(&[("forwarded", "for=1.1.1.1, host=hop.example;proto=http")]);
        assert_eq!(host(&h).as_deref(), Some("hop.example"));
        assert_eq!(scheme(&h), Some("http"));
    }

    #[test]
    fn comma_in_quoted_string_does_not_split_elements() {
        let h = headers(&[(
            "forwarded",
            "host=client.example, for=\"a,b\";host=api.example",
        )]);
        assert_eq!(host(&h).as_deref(), Some("api.example"));
    }

    #[test]
    fn last_x_forwarded_value_counts() {
        let h = headers(&[
            ("x-forwarded-host", "client.example, hop.example"),
            ("x-forwarded-proto", "https, http"),
        ]);
        assert_eq!(host(&h).as_deref(), Some("hop.example"));
        assert_eq!(scheme(&h), Some("http"));
    }

    #[test]
    fn last_physical_header_value_counts() {
        let h = headers(&[
            ("forwarded", "host=client.example;proto=http"),
            ("forwarded", "host=proxy.example;proto=https"),
            ("x-forwarded-host", "client.example"),
            ("x-forwarded-host", "proxy.example"),
        ]);
        assert_eq!(host(&h).as_deref(), Some("proxy.example"));
        assert_eq!(scheme(&h), Some("https"));
    }

    #[test]
    fn invalid_scheme_is_ignored() {
        for value in ["ftp", "javascript", "", "https://", "ht tp"] {
            let h = headers(&[("x-forwarded-proto", value)]);
            assert_eq!(scheme(&h), None, "{value:?}");
        }
        let h = headers(&[("forwarded", "proto=ftp"), ("x-forwarded-proto", "https")]);
        assert_eq!(scheme(&h), Some("https"));
    }

    #[test]
    fn invalid_host_is_ignored() {
        for value in [
            "",
            "a b",
            "evil.example/path",
            "user@evil.example",
            "evil.example:",
            "evil.example:0",
            "evil.example:65536",
            "evil.example:80:80",
            "evil..example",
            ".example",
            "_service.example",
            "-host.example",
            "host-.example",
            "a.example#x",
            "a.example?x",
            "[::1",
            "[not-ip]",
            "[::1]x",
            "[::1]:",
            "a\\b",
            "\u{e9}.example",
        ] {
            let h = headers(&[("x-forwarded-host", value)]);
            assert_eq!(host(&h), None, "{value:?}");
        }
        let h = headers(&[
            ("forwarded", "host=\"bad host\""),
            ("x-forwarded-host", "good.example"),
        ]);
        assert_eq!(host(&h).as_deref(), Some("good.example"));
    }

    #[test]
    fn valid_hosts() {
        for value in [
            "example.com",
            "localhost",
            "127.0.0.1:8080",
            "service-1.default.svc:80",
            "[::1]",
            "[::1]:8443",
        ] {
            assert!(valid_host(value), "{value:?}");
        }
    }

    #[test]
    fn no_headers_no_values() {
        let h = HeaderMap::new();
        assert_eq!(host(&h), None);
        assert_eq!(scheme(&h), None);
    }

    #[test]
    fn parses_trusted_proxies() {
        for ok in [
            "10.0.0.1",
            "10.0.0.0/8",
            "0.0.0.0/0",
            "::1",
            "fd00::/8",
            "::/0",
            "::ffff:10.1.2.3",
            "::ffff:10.0.0.0/104",
        ] {
            assert!(ok.parse::<TrustedProxy>().is_ok(), "{ok}");
        }
        for bad in [
            "",
            "proxy",
            "10.0.0.1/33",
            "10.0.0.1/",
            "10.0.0.1/-1",
            "::1/129",
            "10.0.0.0/8/8",
            "10.0.0.1/+8",
            "10.0.0.256",
        ] {
            assert!(bad.parse::<TrustedProxy>().is_err(), "{bad}");
        }
    }

    #[test]
    fn matches_addresses_and_networks() {
        let list = proxies(&["10.1.2.3", "192.168.0.0/16", "fd00::/8"]);
        for (peer, trusted) in [
            ("10.1.2.3:1", true),
            ("10.1.2.4:1", false),
            ("192.168.255.1:1", true),
            ("192.169.0.1:1", false),
            ("[fd12::1]:1", true),
            ("[fe80::1]:1", false),
            ("[::ffff:10.1.2.3]:1", true),
            ("[::ffff:10.1.2.4]:1", false),
        ] {
            assert_eq!(is_trusted(&list, tcp(peer).ip()), trusted, "{peer}");
        }
    }

    #[test]
    fn mapped_addresses_keep_their_ipv4_prefix() {
        for (proxy, peer, trusted) in [
            ("::ffff:10.1.2.3", "10.1.2.3:1", true),
            ("::ffff:10.1.2.3", "10.1.2.4:1", false),
            ("::ffff:10.1.2.3", "[::ffff:10.1.2.3]:1", true),
            ("::ffff:10.0.0.0/104", "10.42.2.3:1", true),
            ("::ffff:10.0.0.0/104", "11.42.2.3:1", false),
            ("::/0", "[::ffff:10.1.2.3]:1", true),
            ("::/0", "10.1.2.3:1", false),
        ] {
            assert_eq!(
                is_trusted(&proxies(&[proxy]), tcp(peer).ip()),
                trusted,
                "{proxy}: {peer}"
            );
        }
    }

    #[test]
    fn zero_prefix_matches_every_address_of_its_family() {
        let list = proxies(&["0.0.0.0/0"]);
        assert!(is_trusted(&list, tcp("8.8.8.8:1").ip()));
        assert!(!is_trusted(&list, tcp("[2001:db8::1]:1").ip()));
        let list = proxies(&["::/0"]);
        assert!(is_trusted(&list, tcp("[2001:db8::1]:1").ip()));
    }

    #[test]
    fn empty_list_and_unknown_peer_are_untrusted() {
        assert!(!is_trusted(&[], tcp("127.0.0.1:1").ip()));
        assert!(!is_trusted(&proxies(&["0.0.0.0/0"]), None));
    }
}
