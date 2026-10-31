//! Where the device may fetch a URL that a model chose (`web_fetch`, live programs): a floor no
//! setting removes, the owner's list of LAN hosts that may be reached anyway, and a block list.
//!
//! Addresses are judged as resolved, never by the URL's text. A name that resolves to any
//! refused address is refused (a rebinding trick wants exactly that), and the caller connects to
//! an address it checked. An IPv4 address carried in IPv6 (mapped, compatible, NAT64, 6to4) is
//! judged as that IPv4 address.
//!
//! The endpoints the owner configured (the assistant, MCP servers) aren't held to this: they are
//! the owner's choice, not a model's.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::http::Url;

/// Longest URL accepted.
pub const MAX_URL: usize = 2048;

/// What an address is, for fetching.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// On the internet.
    Public,
    /// On a private network (RFC 1918, carrier-grade NAT, IPv6 unique local): only hosts the
    /// owner listed.
    Private,
    /// Never: loopback, link-local (cloud metadata services), unspecified, multicast, broadcast,
    /// reserved and documentation ranges.
    Never,
}

pub fn classify(ip: IpAddr) -> Reach {
    match ip {
        IpAddr::V4(v4) => classify_v4(v4),
        IpAddr::V6(v6) => match carried_v4(v6) {
            Some(v4) => classify_v4(v4),
            None => classify_v6(v6),
        },
    }
}

fn classify_v4(ip: Ipv4Addr) -> Reach {
    let [a, b, c, _] = ip.octets();
    match (a, b, c) {
        (0, ..) | (127, ..) | (169, 254, _) | (224..=255, ..) => Reach::Never,
        (192, 0, 0) | (192, 0, 2) | (198, 51, 100) | (203, 0, 113) | (198, 18..=19, _) => Reach::Never,
        (10, ..) | (172, 16..=31, _) | (192, 168, _) | (100, 64..=127, _) => Reach::Private,
        _ => Reach::Public,
    }
}

fn classify_v6(ip: Ipv6Addr) -> Reach {
    let s = ip.segments();
    let link_local = s[0] & 0xffc0 == 0xfe80;
    let multicast = s[0] & 0xff00 == 0xff00;
    let site_local = s[0] & 0xffc0 == 0xfec0;
    let documentation = s[0] == 0x2001 && s[1] == 0x0db8;
    if ip.is_unspecified() || ip.is_loopback() || link_local || multicast || site_local || documentation {
        Reach::Never
    } else if s[0] & 0xfe00 == 0xfc00 {
        Reach::Private // unique local
    } else {
        Reach::Public
    }
}

/// The IPv4 address an IPv6 address carries: mapped (`::ffff:a.b.c.d`), compatible
/// (`::a.b.c.d`), NAT64 (`64:ff9b::/96`) or 6to4 (`2002::/16`).
fn carried_v4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    let s = ip.segments();
    let low = |hi: u16, lo: u16| Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8);
    match s {
        [0, 0, 0, 0, 0, 0xffff, hi, lo] => Some(low(hi, lo)),
        [0, 0, 0, 0, 0, 0, hi, lo] if (hi, lo) != (0, 0) && (hi, lo) != (0, 1) => Some(low(hi, lo)),
        [0x64, 0xff9b, 0, 0, 0, 0, hi, lo] => Some(low(hi, lo)),
        [0x2002, hi, lo, ..] => Some(low(hi, lo)),
        _ => None,
    }
}

/// The owner's choices on top of the floor, plus the device's own addresses.
#[derive(Clone, Debug, Default)]
pub struct Policy {
    /// Hosts on a private network that may be fetched (names or IPv4 addresses, lowercase).
    lan_hosts: Vec<String>,
    /// Hosts never fetched, with their subdomains.
    blocked: Vec<String>,
    own: Vec<IpAddr>,
}

impl Policy {
    pub fn new<'a>(
        lan_hosts: impl IntoIterator<Item = &'a str>,
        blocked: impl IntoIterator<Item = &'a str>,
        own: Vec<IpAddr>,
    ) -> Self {
        let lower = |hosts: &mut dyn Iterator<Item = &'a str>| -> Vec<String> {
            hosts.map(|h| h.trim().trim_end_matches('.').to_ascii_lowercase()).collect()
        };
        Self { lan_hosts: lower(&mut lan_hosts.into_iter()), blocked: lower(&mut blocked.into_iter()), own }
    }

    /// Before resolving: the block list.
    pub fn check_host(&self, host: &str) -> Result<(), String> {
        let host = host.to_ascii_lowercase();
        let blocked = self.blocked.iter().any(|b| host == *b || host.strip_suffix(b.as_str()).is_some_and(|p| p.ends_with('.')));
        if blocked { Err(format!("{host} is on the device's block list")) } else { Ok(()) }
    }

    /// Each address `host` resolved to.
    pub fn check_address(&self, host: &str, ip: IpAddr) -> Result<(), String> {
        if self.own.contains(&ip) {
            return Err("that's the device's own address".into());
        }
        match classify(ip) {
            Reach::Public => Ok(()),
            Reach::Private if self.lan_hosts.iter().any(|h| h.eq_ignore_ascii_case(host) || *h == ip.to_string()) => Ok(()),
            Reach::Private => Err(format!(
                "{host} is on the local network ({ip}); only hosts listed under Settings → Web pages → LAN hosts can be read"
            )),
            Reach::Never => Err(format!("{host} resolves to {ip}, an address that is never fetched")),
        }
    }
}

/// A URL a model wrote, checked and split for connecting: `base` has an empty path, and `path`
/// is the path with its query (never empty, starting with `/`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub base: Url,
    pub path: String,
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let scheme = if self.base.tls { "https" } else { "http" };
        write!(f, "{scheme}://{}{}", self.base.host_header(), self.path)
    }
}

impl Target {
    /// Parses an absolute URL: http or https, a host name or a dotted-quad IPv4 address, no user
    /// name or password. The fragment is dropped, and bytes a request line can't carry (spaces,
    /// non-ASCII) are percent-encoded.
    pub fn parse(url: &str) -> Result<Target, String> {
        let url = url.trim();
        if url.len() > MAX_URL {
            return Err(format!("the URL is longer than {MAX_URL} characters"));
        }
        let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
        let (tls, rest) = if lower.starts_with("https://") {
            (true, &url[8..])
        } else if lower.starts_with("http://") {
            (false, &url[7..])
        } else {
            return Err("only http:// and https:// URLs can be read".into());
        };
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, tail) = rest.split_at(end);
        if authority.contains('@') {
            return Err("URLs with a user name or password aren't read".into());
        }
        if authority.starts_with('[') {
            return Err("URLs with an IPv6 address aren't supported".into());
        }
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => {
                (host, port.parse::<u16>().ok().filter(|p| *p != 0).ok_or_else(|| format!("bad port {port:?}"))?)
            }
            None => (authority, if tls { 443 } else { 80 }),
        };
        let host = check_host_name(host)?;
        let tail = tail.split('#').next().unwrap_or_default();
        let path = match tail.strip_prefix('?') {
            Some(query) => format!("/?{query}"),
            None if tail.is_empty() => "/".to_owned(),
            None => tail.to_owned(),
        };
        Ok(Target { base: Url { tls, host, port, path: String::new() }, path: encode_path(&path) })
    }

    /// Resolves a redirect's `Location` or a link's `href` against this URL.
    pub fn join(&self, location: &str) -> Result<Target, String> {
        let location = location.trim();
        let lower = location.get(..8).unwrap_or(location).to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            return Target::parse(location);
        }
        let scheme = if self.base.tls { "https:" } else { "http:" };
        if location.starts_with("//") {
            return Target::parse(&format!("{scheme}{location}"));
        }
        if has_scheme(location) {
            return Err(format!("not a web address: {location:.60}"));
        }
        let path_only = self.path.split('?').next().unwrap_or("/");
        let joined = if location.starts_with('/') {
            location.to_owned()
        } else if location.starts_with('?') {
            format!("{path_only}{location}")
        } else if location.is_empty() || location.starts_with('#') {
            self.path.clone()
        } else {
            let dir = &path_only[..path_only.rfind('/').map_or(0, |i| i + 1)];
            format!("{dir}{location}")
        };
        let origin = Target { base: self.base.clone(), path: String::new() };
        Target::parse(&format!("{origin}{}", remove_dot_segments(&joined)))
    }
}

/// A host name (labels of letters, digits, `-` and `_`) or a strict dotted-quad IPv4 address,
/// lowercased without a trailing dot. Anything that looks numeric but isn't a strict dotted quad
/// (`127.1`, `0x7f.0.0.1`, `2130706433`) is refused rather than read as a name.
fn check_host_name(host: &str) -> Result<String, String> {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() || host.len() > 253 {
        return Err("the URL has no usable host".into());
    }
    let labels: Vec<&str> = host.split('.').collect();
    let numeric = labels.last().is_some_and(|l| l.bytes().all(|b| b.is_ascii_digit()))
        || labels.iter().any(|l| l.starts_with("0x"));
    if numeric {
        let quad = labels.len() == 4
            && labels.iter().all(|l| !l.is_empty() && l.len() <= 3 && (l.len() == 1 || !l.starts_with('0')) && l.parse::<u8>().is_ok());
        return if quad { Ok(host) } else { Err(format!("{host:?} isn't a host name or an IPv4 address")) };
    }
    let ok = labels.iter().all(|l| {
        (1..=63).contains(&l.len())
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            && !l.starts_with('-')
            && !l.ends_with('-')
    });
    if ok { Ok(host) } else { Err(format!("{host:?} isn't a host name")) }
}

/// Whether `s` starts with a URL scheme (`mailto:`, `javascript:`), rather than a path.
fn has_scheme(s: &str) -> bool {
    s.split_once(':').is_some_and(|(scheme, _)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    })
}

/// Percent-encodes the bytes a request line can't carry (controls, space, non-ASCII).
fn encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        if (0x21..0x7f).contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Removes `.` and `..` segments from a path (the query is left alone).
fn remove_dot_segments(path: &str) -> String {
    let (path, query) = match path.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (path, None),
    };
    let mut out: Vec<&str> = Vec::new();
    let segments: Vec<&str> = path.split('/').collect();
    for (i, segment) in segments.iter().enumerate() {
        let last = i == segments.len() - 1;
        match *segment {
            "." => {
                if last {
                    out.push("");
                }
            }
            ".." => {
                if out.len() > 1 {
                    out.pop();
                }
                if last {
                    out.push("");
                }
            }
            s => out.push(s),
        }
    }
    let mut joined = out.join("/");
    if !joined.starts_with('/') {
        joined.insert(0, '/');
    }
    match query {
        Some(q) => format!("{joined}?{q}"),
        None => joined,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v4(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn classifies_addresses() {
        for ip in ["127.0.0.1", "0.0.0.0", "169.254.169.254", "224.0.0.1", "255.255.255.255", "240.0.0.1", "192.0.2.5"] {
            assert_eq!(classify(v4(ip)), Reach::Never, "{ip}");
        }
        for ip in ["10.1.2.3", "172.16.0.1", "172.31.255.255", "192.168.8.254", "100.64.0.1", "100.127.255.255"] {
            assert_eq!(classify(v4(ip)), Reach::Private, "{ip}");
        }
        for ip in ["8.8.8.8", "172.32.0.1", "100.128.0.1", "93.184.216.34"] {
            assert_eq!(classify(v4(ip)), Reach::Public, "{ip}");
        }
        for ip in ["::1", "::", "fe80::1", "ff02::1", "2001:db8::1"] {
            assert_eq!(classify(v4(ip)), Reach::Never, "{ip}");
        }
        assert_eq!(classify(v4("fd12:3456::1")), Reach::Private);
        assert_eq!(classify(v4("2606:4700::1111")), Reach::Public);
    }

    #[test]
    fn judges_ipv4_carried_in_ipv6_as_ipv4() {
        for ip in ["::ffff:127.0.0.1", "::127.0.0.1", "64:ff9b::a9fe:a9fe", "2002:7f00:1::"] {
            assert_eq!(classify(v4(ip)), Reach::Never, "{ip}");
        }
        assert_eq!(classify(v4("::ffff:192.168.1.1")), Reach::Private);
        assert_eq!(classify(v4("::ffff:8.8.8.8")), Reach::Public);
    }

    #[test]
    fn policy_lets_listed_lan_hosts_through_but_never_the_floor() {
        let own = vec![v4("192.168.8.39")];
        let policy = Policy::new(["homeassistant.local", "192.168.8.20"], ["ads.example", "Tracker.COM"], own);
        assert!(policy.check_address("example.com", v4("93.184.216.34")).is_ok());
        assert!(policy.check_address("homeassistant.local", v4("192.168.8.10")).is_ok());
        assert!(policy.check_address("192.168.8.20", v4("192.168.8.20")).is_ok());
        assert!(policy.check_address("router.local", v4("192.168.8.1")).unwrap_err().contains("LAN hosts"));
        assert!(policy.check_address("homeassistant.local", v4("127.0.0.1")).is_err());
        assert!(policy.check_address("evil.example", v4("192.168.8.39")).unwrap_err().contains("own address"));
        assert!(policy.check_host("ads.example").is_err());
        assert!(policy.check_host("x.ads.example").is_err());
        assert!(policy.check_host("tracker.com").is_err());
        assert!(policy.check_host("notads.example").is_ok());
    }

    #[test]
    fn parses_targets() {
        let t = Target::parse("https://Example.COM./a b/ü?q=1#frag").unwrap();
        assert_eq!((t.base.tls, t.base.host.as_str(), t.base.port), (true, "example.com", 443));
        assert_eq!(t.path, "/a%20b/%C3%BC?q=1");
        assert_eq!(t.to_string(), "https://example.com/a%20b/%C3%BC?q=1");
        assert_eq!(Target::parse("http://h:8080").unwrap().to_string(), "http://h:8080/");
        assert_eq!(Target::parse("http://h?x=1").unwrap().path, "/?x=1");
        assert_eq!(Target::parse("http://10.0.0.1/").unwrap().base.host, "10.0.0.1");
        for bad in [
            "ftp://x/",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "http://user:pw@example.com/",
            "http://[::1]/",
            "http://127.1/",
            "http://0x7f.0.0.1/",
            "http://2130706433/",
            "http://010.0.0.1/",
            "http://256.0.0.1/",
            "http://exa mple.com/",
            "http://h:0/",
            "http://h:99999/",
            "http:///path",
        ] {
            assert!(Target::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn joins_redirects_and_links() {
        let base = Target::parse("https://example.com/a/b/page.html?x=1").unwrap();
        let join = |l: &str| base.join(l).unwrap().to_string();
        assert_eq!(join("https://other.org/z"), "https://other.org/z");
        assert_eq!(join("//cdn.example.com/f"), "https://cdn.example.com/f");
        assert_eq!(join("/root"), "https://example.com/root");
        assert_eq!(join("next.html"), "https://example.com/a/b/next.html");
        assert_eq!(join("../up.html"), "https://example.com/a/up.html");
        assert_eq!(join("../../../top"), "https://example.com/top");
        assert_eq!(join("./here/"), "https://example.com/a/b/here/");
        assert_eq!(join("?y=2"), "https://example.com/a/b/page.html?y=2");
        assert_eq!(join("#frag"), "https://example.com/a/b/page.html?x=1");
        assert!(base.join("mailto:a@b.c").is_err());
        assert!(base.join("javascript:void(0)").is_err());
    }
}
