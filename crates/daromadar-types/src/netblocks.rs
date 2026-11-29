//! Built-in table of blocked address ranges for egress and policy (spec 00 §15.4, spec 06 §6.4).
//!
//! One table, two consumers: `daromadar-egress` checks it at connect time and `daromadar-policy`
//! generates the Cedar guardrails `guard-blocked-ip*` from it, so the proxy and the policy cannot
//! drift. The content (ranges, classes, order) is spec 06 §6.4's; spec 07 keeps no copy. Rows
//! that share one line in spec 06 (the three IPv4 documentation ranges, ORCHID and ORCHIDv2) are
//! separate rows here so that every row has a unique [`BlockedRange::name`]. The CIDR matcher is
//! in-house over [`Ipv4Addr::to_bits`] / [`Ipv6Addr::to_bits`].
//!
//! ```
//! use std::net::IpAddr;
//! use daromadar_types::netblocks::{builtin_block, Overridable};
//! let metadata: IpAddr = "169.254.169.254".parse().unwrap();
//! assert_eq!(builtin_block(metadata).unwrap().overridable, Overridable::Never);
//! let mapped: IpAddr = "::ffff:10.1.2.3".parse().unwrap();     // judged by the IPv4 table
//! assert_eq!(builtin_block(mapped).unwrap().cidr, "10.0.0.0/8");
//! let public: IpAddr = "2606:4700::1111".parse().unwrap();
//! assert!(builtin_block(public).is_none());
//! ```

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;
use std::sync::LazyLock;

/// Whether an operator allowlist entry (spec 06 §6.5) can lift a blocked range.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Overridable {
    /// Never reachable (metadata, this-network, multicast, …).
    Never,
    /// Reachable only by daemon-originated traffic with an allowlist entry (loopback).
    DaemonScopeOnly,
    /// An operator allowlist entry can lift it (private and shared ranges).
    Yes,
}

/// One blocked range.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct BlockedRange {
    /// The range in CIDR notation, e.g. `"10.0.0.0/8"`.
    pub cidr: &'static str,
    /// A unique kebab-case name, e.g. `"private-10"`.
    pub name: &'static str,
    /// Whether the operator allowlist can lift it.
    pub overridable: Overridable,
}

const fn row(cidr: &'static str, name: &'static str, overridable: Overridable) -> BlockedRange {
    BlockedRange {
        cidr,
        name,
        overridable,
    }
}

use Overridable::{DaemonScopeOnly, Never, Yes};

/// Spec 06 §6.4's IPv4 table, in table order.
pub static BLOCKED_V4: &[BlockedRange] = &[
    row("0.0.0.0/8", "this-network", Never),
    row("10.0.0.0/8", "private-10", Yes),
    row("100.64.0.0/10", "shared-address-space", Yes),
    row("127.0.0.0/8", "loopback", DaemonScopeOnly),
    row("169.254.0.0/16", "link-local", Never),
    row("172.16.0.0/12", "private-172-16", Yes),
    row("192.0.0.0/24", "ietf-protocol-assignments", Never),
    row("192.0.2.0/24", "documentation-test-net-1", Never),
    row("198.51.100.0/24", "documentation-test-net-2", Never),
    row("203.0.113.0/24", "documentation-test-net-3", Never),
    row("192.88.99.0/24", "6to4-relay-anycast", Never),
    row("192.168.0.0/16", "private-192-168", Yes),
    row("198.18.0.0/15", "benchmarking", Never),
    row("224.0.0.0/4", "multicast", Never),
    row("240.0.0.0/4", "reserved", Never),
];

/// Name of the IPv4-mapped row. [`builtin_block`] never returns it: a mapped address is judged by
/// the IPv4 table (spec 06 §6.4 step 1), and spec 07's generator does not emit it.
pub const IPV4_MAPPED_NAME: &str = "ipv4-mapped";

/// Spec 06 §6.4's IPv6 table, in table order. `64:ff9b::/96` (NAT64) is `Never` here; the
/// egress proxy's `egress.allow_nat64` handles it before this table (spec 06 step 2).
pub static BLOCKED_V6: &[BlockedRange] = &[
    row("::/128", "unspecified", Never),
    row("::1/128", "loopback-v6", DaemonScopeOnly),
    row("::ffff:0:0/96", IPV4_MAPPED_NAME, Never),
    row("::/96", "ipv4-compatible", Never),
    row("64:ff9b::/96", "nat64", Never),
    row("64:ff9b:1::/48", "nat64-local-use", Never),
    row("100::/64", "discard-only", Never),
    row("2001::/32", "teredo", Never),
    row("2001:2::/48", "benchmarking-v6", Never),
    row("2001:10::/28", "orchid", Never),
    row("2001:20::/28", "orchid-v2", Never),
    row("2001:db8::/32", "documentation-v6", Never),
    row("2002::/16", "6to4", Never),
    row("fc00::/7", "unique-local", Yes),
    row("fe80::/10", "link-local-v6", Never),
    row("fec0::/10", "site-local", Never),
    row("ff00::/8", "multicast-v6", Never),
];

/// The global unicast block. Every IPv6 address outside it is blocked (spec 06 §6.4 step 3).
pub const GLOBAL_UNICAST_V6: &str = "2000::/3";

/// Returned by [`builtin_block`] for an IPv6 address outside [`GLOBAL_UNICAST_V6`] that no row
/// of [`BLOCKED_V6`] covers. Its `cidr` names the global block it falls outside of; it is matched
/// by complement, not by containment, and is not part of [`BLOCKED_V6`].
pub static OUTSIDE_GLOBAL_UNICAST_V6: BlockedRange =
    row(GLOBAL_UNICAST_V6, "outside-global-unicast-v6", Never);

/// A parsed CIDR block.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Cidr {
    /// An IPv4 block.
    V4 {
        /// Network address bits.
        addr: u32,
        /// Prefix length, 0..=32.
        prefix: u8,
    },
    /// An IPv6 block.
    V6 {
        /// Network address bits.
        addr: u128,
        /// Prefix length, 0..=128.
        prefix: u8,
    },
}

/// A string that is not a canonical CIDR block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum CidrError {
    /// Not `<address>/<prefix>`, or the address does not parse.
    #[error("invalid CIDR: expected <address>/<prefix length>, e.g. 10.0.0.0/8 or fc00::/7")]
    Syntax,
    /// The prefix length is above 32 (IPv4) or 128 (IPv6).
    #[error("invalid CIDR: prefix length too long for the address family")]
    Prefix,
    /// Bits are set below the prefix (e.g. `10.0.0.1/8`).
    #[error("invalid CIDR: the address has bits set after the prefix")]
    HostBits,
}

const fn mask32(prefix: u8) -> u32 {
    if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    }
}

const fn mask128(prefix: u8) -> u128 {
    if prefix == 0 {
        0
    } else {
        u128::MAX << (128 - prefix)
    }
}

impl Cidr {
    /// The prefix length.
    pub const fn prefix_len(&self) -> u8 {
        match self {
            Cidr::V4 { prefix, .. } | Cidr::V6 { prefix, .. } => *prefix,
        }
    }

    /// `true` if `ip` is inside the block. An IPv4 block never contains an IPv6 address and vice
    /// versa (map IPv4-mapped IPv6 addresses to IPv4 first).
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self, ip) {
            (Cidr::V4 { addr, prefix }, IpAddr::V4(ip)) => ip.to_bits() & mask32(*prefix) == *addr,
            (Cidr::V6 { addr, prefix }, IpAddr::V6(ip)) => ip.to_bits() & mask128(*prefix) == *addr,
            _ => false,
        }
    }

    /// `true` if `other` lies inside `self` and is strictly smaller (spec 07 §7.1 rule 1).
    pub fn strictly_contains(&self, other: &Cidr) -> bool {
        match (self, other) {
            (
                Cidr::V4 { addr, prefix },
                Cidr::V4 {
                    addr: o,
                    prefix: op,
                },
            ) => op > prefix && o & mask32(*prefix) == *addr,
            (
                Cidr::V6 { addr, prefix },
                Cidr::V6 {
                    addr: o,
                    prefix: op,
                },
            ) => op > prefix && o & mask128(*prefix) == *addr,
            _ => false,
        }
    }
}

impl FromStr for Cidr {
    type Err = CidrError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (addr, prefix) = s.split_once('/').ok_or(CidrError::Syntax)?;
        let digits_only = !prefix.is_empty() && prefix.bytes().all(|c| c.is_ascii_digit());
        if !digits_only {
            return Err(CidrError::Syntax);
        }
        let prefix: u8 = prefix.parse().map_err(|_| CidrError::Prefix)?;
        if let Ok(v4) = addr.parse::<Ipv4Addr>() {
            if prefix > 32 {
                return Err(CidrError::Prefix);
            }
            let bits = v4.to_bits();
            if bits & !mask32(prefix) != 0 {
                return Err(CidrError::HostBits);
            }
            Ok(Cidr::V4 { addr: bits, prefix })
        } else if let Ok(v6) = addr.parse::<Ipv6Addr>() {
            if prefix > 128 {
                return Err(CidrError::Prefix);
            }
            let bits = v6.to_bits();
            if bits & !mask128(prefix) != 0 {
                return Err(CidrError::HostBits);
            }
            Ok(Cidr::V6 { addr: bits, prefix })
        } else {
            Err(CidrError::Syntax)
        }
    }
}

fn parsed(table: &'static [BlockedRange]) -> Vec<(Cidr, &'static BlockedRange)> {
    // Every row parses (asserted by the tests); filter_map keeps this free of panics.
    table
        .iter()
        .filter_map(|r| r.cidr.parse().ok().map(|c| (c, r)))
        .collect()
}

static PARSED_V4: LazyLock<Vec<(Cidr, &'static BlockedRange)>> =
    LazyLock::new(|| parsed(BLOCKED_V4));
static PARSED_V6: LazyLock<Vec<(Cidr, &'static BlockedRange)>> =
    LazyLock::new(|| parsed(BLOCKED_V6));

/// The most specific (longest-prefix) row containing `ip`.
fn longest_match(
    table: &[(Cidr, &'static BlockedRange)],
    ip: IpAddr,
) -> Option<&'static BlockedRange> {
    table
        .iter()
        .filter(|(c, _)| c.contains(ip))
        .max_by_key(|(c, _)| c.prefix_len())
        .map(|(_, r)| *r)
}

/// The built-in blocked range `ip` falls in, after spec 06 §6.4's IPv6 steps; `None` for a
/// public address.
///
/// IPv6 order: (1) `::ffff:0:0/96` → the embedded IPv4 address is judged by [`BLOCKED_V4`];
/// (2) `64:ff9b::/96` → the `nat64` row (the proxy decides `allow_nat64` before calling this);
/// (3)/(4) the most specific row of [`BLOCKED_V6`]; otherwise, outside `2000::/3`,
/// [`OUTSIDE_GLOBAL_UNICAST_V6`]. The operator allowlist is applied afterwards by
/// `daromadar-egress::ip::classify`.
pub fn builtin_block(ip: IpAddr) -> Option<&'static BlockedRange> {
    match ip {
        IpAddr::V4(_) => longest_match(&PARSED_V4, ip),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return longest_match(&PARSED_V4, IpAddr::V4(v4));
            }
            if let Some(row) = longest_match(&PARSED_V6, ip) {
                return Some(row);
            }
            let global = Cidr::V6 {
                addr: 0x2000_u128 << 112,
                prefix: 3,
            };
            if global.contains(ip) {
                None
            } else {
                Some(&OUTSIDE_GLOBAL_UNICAST_V6)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn block(ip: &str) -> Option<&'static str> {
        builtin_block(ip.parse().unwrap()).map(|r| r.name)
    }

    #[test]
    fn every_row_parses_and_names_are_unique() {
        let mut names = HashSet::new();
        for r in BLOCKED_V4.iter().chain(BLOCKED_V6) {
            let c: Cidr = r.cidr.parse().unwrap_or_else(|e| panic!("{}: {e}", r.cidr));
            assert!(names.insert(r.name), "duplicate name {}", r.name);
            let v4 = matches!(c, Cidr::V4 { .. });
            assert_eq!(v4, BLOCKED_V4.contains(r), "{} in the wrong table", r.cidr);
        }
        assert!(!names.contains(OUTSIDE_GLOBAL_UNICAST_V6.name));
        assert_eq!(PARSED_V4.len(), BLOCKED_V4.len());
        assert_eq!(PARSED_V6.len(), BLOCKED_V6.len());
        assert_eq!(GLOBAL_UNICAST_V6.parse::<Cidr>().unwrap().prefix_len(), 3);
    }

    #[test]
    fn spec_06_table_and_classes() {
        let class = |cidr: &str| {
            BLOCKED_V4
                .iter()
                .chain(BLOCKED_V6)
                .find(|r| r.cidr == cidr)
                .map(|r| r.overridable)
        };
        for cidr in [
            "10.0.0.0/8",
            "100.64.0.0/10",
            "172.16.0.0/12",
            "192.168.0.0/16",
            "fc00::/7",
        ] {
            assert_eq!(class(cidr), Some(Yes), "{cidr}");
        }
        for cidr in ["127.0.0.0/8", "::1/128"] {
            assert_eq!(class(cidr), Some(DaemonScopeOnly), "{cidr}");
        }
        let never = BLOCKED_V4
            .iter()
            .chain(BLOCKED_V6)
            .filter(|r| r.overridable == Never)
            .count();
        assert_eq!(never, BLOCKED_V4.len() + BLOCKED_V6.len() - 7);
        assert_eq!(BLOCKED_V4.len(), 15);
        assert_eq!(BLOCKED_V6.len(), 17);
    }

    #[test]
    fn ipv4_cases() {
        assert_eq!(block("0.0.0.0"), Some("this-network"));
        assert_eq!(block("127.0.0.1"), Some("loopback"));
        assert_eq!(block("169.254.169.254"), Some("link-local"));
        assert_eq!(block("172.31.255.255"), Some("private-172-16"));
        assert_eq!(block("172.32.0.0"), None);
        assert_eq!(block("192.168.5.2"), Some("private-192-168"));
        assert_eq!(block("100.100.10.1"), Some("shared-address-space"));
        assert_eq!(block("198.19.0.1"), Some("benchmarking"));
        assert_eq!(block("203.0.113.9"), Some("documentation-test-net-3"));
        assert_eq!(block("239.1.1.1"), Some("multicast"));
        assert_eq!(block("255.255.255.255"), Some("reserved"));
        assert_eq!(block("1.1.1.1"), None);
        assert_eq!(block("8.8.8.8"), None);
    }

    #[test]
    fn ipv6_cases() {
        // step 1: IPv4-mapped is judged by the IPv4 table, never by its own row
        assert_eq!(block("::ffff:127.0.0.1"), Some("loopback"));
        assert_eq!(block("::ffff:169.254.169.254"), Some("link-local"));
        assert_eq!(block("::ffff:1.1.1.1"), None);
        // step 2: NAT64
        assert_eq!(block("64:ff9b::a9fe:a9fe"), Some("nat64"));
        assert_eq!(block("64:ff9b:1::1"), Some("nat64-local-use"));
        // most specific row wins
        assert_eq!(block("::"), Some("unspecified"));
        assert_eq!(block("::1"), Some("loopback-v6"));
        assert_eq!(block("::2"), Some("ipv4-compatible"));
        assert_eq!(block("fd00::1"), Some("unique-local"));
        assert_eq!(block("fe80::1"), Some("link-local-v6"));
        assert_eq!(block("ff02::1"), Some("multicast-v6"));
        assert_eq!(block("2001:db8::1"), Some("documentation-v6"));
        assert_eq!(block("2001:0:4136::1"), Some("teredo"));
        assert_eq!(block("2001:2::1"), Some("benchmarking-v6"));
        assert_eq!(block("2001:10::1"), Some("orchid"));
        assert_eq!(block("2001:20::1"), Some("orchid-v2"));
        assert_eq!(block("2002:c000:204::1"), Some("6to4"));
        assert_eq!(block("100::1"), Some("discard-only"));
        assert_eq!(block("fec0::1"), Some("site-local"));
        // step 3: outside 2000::/3 and no row
        assert_eq!(block("4000::1"), Some("outside-global-unicast-v6"));
        assert_eq!(block("1::1"), Some("outside-global-unicast-v6"));
        // public global unicast
        assert_eq!(block("2606:4700::1111"), None);
        assert_eq!(block("2a00:1450::1"), None);
        assert_eq!(block("3fff:ffff::1"), None);
    }

    #[test]
    fn cidr_parsing() {
        assert_eq!(
            "10.0.0.0/8".parse::<Cidr>(),
            Ok(Cidr::V4 {
                addr: 0x0a00_0000,
                prefix: 8
            })
        );
        assert_eq!("0.0.0.0/0".parse::<Cidr>().unwrap().prefix_len(), 0);
        assert_eq!("::/0".parse::<Cidr>().unwrap().prefix_len(), 0);
        for (bad, err) in [
            ("10.0.0.0", CidrError::Syntax),
            ("10.0.0.0/", CidrError::Syntax),
            ("10.0.0.0/+8", CidrError::Syntax),
            ("10.0.0/8", CidrError::Syntax),
            ("host/8", CidrError::Syntax),
            ("10.0.0.0/33", CidrError::Prefix),
            ("10.0.0.0/300", CidrError::Prefix),
            ("::/129", CidrError::Prefix),
            ("10.0.0.1/8", CidrError::HostBits),
            ("fc00::1/7", CidrError::HostBits),
        ] {
            assert_eq!(bad.parse::<Cidr>(), Err(err), "{bad}");
            assert!(!err.to_string().is_empty());
        }
    }

    #[test]
    fn cidr_containment() {
        let v96: Cidr = "::/96".parse().unwrap();
        let lo: Cidr = "::1/128".parse().unwrap();
        let ten: Cidr = "10.0.0.0/8".parse().unwrap();
        let ten_sub: Cidr = "10.1.0.0/16".parse().unwrap();
        assert!(v96.strictly_contains(&lo));
        assert!(!lo.strictly_contains(&v96));
        assert!(!v96.strictly_contains(&v96));
        assert!(ten.strictly_contains(&ten_sub));
        assert!(!ten.strictly_contains(&lo));
        assert!(!ten.contains("::1".parse().unwrap()));
        assert!(!v96.contains("10.0.0.1".parse().unwrap()));
        let all: Cidr = "0.0.0.0/0".parse().unwrap();
        assert!(all.contains("8.8.8.8".parse().unwrap()));
    }
}
