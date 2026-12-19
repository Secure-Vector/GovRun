//! Address ranges a call must not reach unasked, shared by the fetch tool
//! and the safety floor so both read one table: the fetch tool refuses
//! every non-public address, the floor asks on a shell call to a private
//! or link-local one.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Where an address leads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpScope {
    /// Any other address.
    Public,
    /// 127.0.0.0/8 and `::1`, or one carried inside an IPv6 form.
    Loopback,
    /// 169.254.0.0/16 and fe80::/10 (cloud metadata lives here, and at
    /// `fd00:ec2::254`, which is unique-local).
    LinkLocal,
    /// 10/8, 172.16/12, 192.168/16, the shared range 100.64/10, unique
    /// local fc00::/7, the old site-local fec0::/10 and the NAT64
    /// local-use prefix 64:ff9b:1::/48.
    Private,
    /// Unspecified, broadcast, multicast, documentation, benchmarking,
    /// `0/8`, `192.0.0/24` and `240/4`.
    Reserved,
}

/// The scope of `ip`. An IPv4 address carried in an IPv6 form (mapped,
/// NAT64, 6to4, Teredo, IPv4-compatible) has the scope of the IPv4 one.
pub fn ip_scope(ip: IpAddr) -> IpScope {
    match ip {
        IpAddr::V4(v) => v4_scope(v),
        IpAddr::V6(v) => v6_scope(v),
    }
}

/// Loopback, private, link-local, shared, unspecified, multicast and
/// documentation ranges: anything but [`IpScope::Public`].
pub fn is_private(ip: IpAddr) -> bool {
    ip_scope(ip) != IpScope::Public
}

/// How much a scope matters to a caller that asks before reaching it.
fn strength(s: IpScope) -> u8 {
    match s {
        IpScope::Public => 0,
        IpScope::Reserved => 1,
        IpScope::Loopback => 2,
        IpScope::Private => 3,
        IpScope::LinkLocal => 4,
    }
}

fn v4_scope(v: Ipv4Addr) -> IpScope {
    let o = v.octets();
    if v.is_loopback() {
        IpScope::Loopback
    } else if v.is_link_local() {
        IpScope::LinkLocal
    } else if v.is_private() || (o[0] == 100 && (o[1] & 0xc0) == 64) {
        IpScope::Private
    } else if v.is_unspecified()
        || v.is_broadcast()
        || v.is_multicast()
        || v.is_documentation()
        || o[0] == 0
        || (o[0] == 192 && o[1] == 0 && o[2] == 0)
        || (o[0] == 198 && (o[1] & 0xfe) == 18)
        || o[0] >= 240
    {
        IpScope::Reserved
    } else {
        IpScope::Public
    }
}

fn v6_scope(v: Ipv6Addr) -> IpScope {
    if let Some(v4) = v.to_ipv4_mapped() {
        return v4_scope(v4);
    }
    let s = v.segments();
    let embedded =
        |hi: u16, lo: u16| Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8);
    // NAT64 well-known prefix 64:ff9b::/96: the last 32 bits are IPv4.
    if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return v4_scope(embedded(s[6], s[7]));
    }
    // NAT64 local-use prefix 64:ff9b:1::/48 (RFC 8215): never public.
    if s[0] == 0x64 && s[1] == 0xff9b && s[2] == 1 {
        return IpScope::Private;
    }
    // Teredo 2001::/32: server IPv4 in bits 32..64, client IPv4
    // (bit-inverted) in the last 32 bits.
    if s[0] == 0x2001 && s[1] == 0 {
        // The stronger of the two, so a reserved server cannot hide a
        // private or link-local client.
        let server = v4_scope(embedded(s[2], s[3]));
        let client = v4_scope(embedded(!s[6], !s[7]));
        return if strength(client) > strength(server) {
            client
        } else {
            server
        };
    }
    // 6to4 2002::/16: bits 16..48 are IPv4.
    if s[0] == 0x2002 {
        return v4_scope(embedded(s[1], s[2]));
    }
    // IPv4-compatible ::a.b.c.d (deprecated), other than :: and ::1.
    if s[..6] == [0; 6] && !v.is_loopback() && !v.is_unspecified() {
        return v4_scope(embedded(s[6], s[7]));
    }
    if v.is_loopback() {
        IpScope::Loopback
    } else if (s[0] & 0xffc0) == 0xfe80 {
        IpScope::LinkLocal
    } else if (s[0] & 0xfe00) == 0xfc00 || (s[0] & 0xffc0) == 0xfec0 {
        IpScope::Private
    } else if v.is_unspecified() || v.is_multicast() || (s[0] == 0x2001 && s[1] == 0x0db8) {
        IpScope::Reserved
    } else {
        IpScope::Public
    }
}

/// `host` read as an address the way curl, wget, nc and the C resolver
/// read it: an IPv6 address (brackets and a `%zone` dropped), or an IPv4
/// one in dotted, integer, hex, octal or mixed form (`2852039166`,
/// `0xa9fea9fe`, `0251.0376.0251.0376`, `169.254.43518`, `10.1`).
/// `None` for a name.
pub fn parse_ip_loose(host: &str) -> Option<IpAddr> {
    let h = host.trim();
    let h = h
        .strip_prefix('[')
        .and_then(|r| r.strip_suffix(']'))
        .unwrap_or(h);
    let h = h.trim_end_matches('.');
    if h.contains(':') {
        let bare = h.split('%').next().unwrap_or(h);
        return bare.parse::<Ipv6Addr>().ok().map(IpAddr::V6);
    }
    loose_v4(h).map(IpAddr::V4)
}

/// The C library's `inet_aton` reading: one to four parts, each decimal,
/// `0x` hex or `0`-led octal; the last part fills the remaining bytes.
fn loose_v4(h: &str) -> Option<Ipv4Addr> {
    if h.is_empty() {
        return None;
    }
    let parts: Vec<&str> = h.split('.').collect();
    if parts.len() > 4 {
        return None;
    }
    let mut nums = Vec::with_capacity(parts.len());
    for p in &parts {
        nums.push(loose_part(p)?);
    }
    let (last, head) = nums.split_last()?;
    if head.iter().any(|n| *n > 0xff) {
        return None;
    }
    let rest_bits = 8 * (4 - head.len() as u32);
    if rest_bits < 32 && *last >= (1u64 << rest_bits) {
        return None;
    }
    if *last > u64::from(u32::MAX) {
        return None;
    }
    let mut value: u64 = 0;
    for n in head {
        value = (value << 8) | n;
    }
    value = (value << rest_bits) | last;
    Some(Ipv4Addr::from(value as u32))
}

fn loose_part(p: &str) -> Option<u64> {
    let (digits, radix) = if let Some(x) = p.strip_prefix("0x").or_else(|| p.strip_prefix("0X")) {
        (x, 16)
    } else if p.len() > 1 && p.starts_with('0') {
        (&p[1..], 8)
    } else {
        (p, 10)
    };
    if !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    // Leading zeros carry no value (`0x0000000000a9fea9fe`); the cap below
    // only keeps an overflowing part out.
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() {
        return (radix != 10 || !p.is_empty()).then_some(0);
    }
    if digits.len() > 12 {
        return None;
    }
    u64::from_str_radix(digits, radix).ok()
}

/// Cloud metadata service names (lower-case, no trailing dot).
pub const METADATA_NAMES: &[&str] = &[
    "metadata.google.internal",
    "metadata",
    "instance-data",
    "instance-data.ec2.internal",
    "metadata.azure.com",
];

/// True when `host` is a cloud metadata service name, any case, with or
/// without a trailing dot.
pub fn is_metadata_name(host: &str) -> bool {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    METADATA_NAMES.contains(&h.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v4(s: &str) -> Option<String> {
        parse_ip_loose(s).map(|ip| ip.to_string())
    }

    #[test]
    fn loose_ipv4_spellings_read_as_the_resolver_reads_them() {
        let meta = Some("169.254.169.254".to_string());
        for s in [
            "169.254.169.254",
            "2852039166",
            "0xa9fea9fe",
            "0XA9FEA9FE",
            "0251.0376.0251.0376",
            "169.254.43518",
            "0xa9.0xfe.0xa9.0xfe",
            "169.16689662",
            "169.254.169.254.",
        ] {
            assert_eq!(v4(s), meta, "{s}");
        }
        assert_eq!(v4("10.1"), Some("10.0.0.1".into()));
        assert_eq!(v4("0x0000000000a9fea9fe"), meta);
        assert_eq!(v4("00000000000000251.0376.0251.0376"), meta);
        assert_eq!(v4("0x1ffffffff"), None);
        assert_eq!(v4("0x"), Some("0.0.0.0".into()));
        assert_eq!(v4("[fd00:ec2::254]"), Some("fd00:ec2::254".into()));
        assert_eq!(v4("fe80::1%en0"), Some("fe80::1".into()));
        for s in [
            "example.com",
            "1.2.3.4.5",
            "256.1.1.1",
            "08.1.1.1",
            "",
            "metadata",
            "4294967296",
        ] {
            assert_eq!(v4(s), None, "{s}");
        }
    }

    #[test]
    fn scopes() {
        let sc = |s: &str| ip_scope(s.parse().unwrap());
        assert_eq!(sc("169.254.169.254"), IpScope::LinkLocal);
        assert_eq!(sc("fe80::1"), IpScope::LinkLocal);
        assert_eq!(sc("::ffff:169.254.169.254"), IpScope::LinkLocal);
        assert_eq!(sc("64:ff9b::a9fe:a9fe"), IpScope::LinkLocal);
        assert_eq!(sc("2002:a9fe:a9fe::1"), IpScope::LinkLocal);
        assert_eq!(sc("10.0.0.5"), IpScope::Private);
        assert_eq!(sc("100.64.0.1"), IpScope::Private);
        assert_eq!(sc("fd00:ec2::254"), IpScope::Private);
        assert_eq!(sc("127.0.0.1"), IpScope::Loopback);
        assert_eq!(sc("::1"), IpScope::Loopback);
        assert_eq!(sc("0.0.0.0"), IpScope::Reserved);
        // Teredo: a reserved server does not hide a link-local client.
        assert_eq!(sc("2001:0:0:0:0:0:5601:5601"), IpScope::LinkLocal);
        assert!(!is_private("2001:0:5db8:d822::a247:2dcb".parse().unwrap()));
        assert_eq!(sc("93.184.216.34"), IpScope::Public);
        assert!(is_metadata_name("METADATA.Google.Internal."));
        assert!(!is_metadata_name("metadata.example"));
    }
}
