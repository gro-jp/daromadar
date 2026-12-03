//! Origin and environment pins (spec 04 §10): canonical form at creation and the normative matcher used at use time
//! and by hosts' policy input. Comparison is on the parsed WHATWG form only; errors report `scheme://host:port`,
//! never a path or query.

use url::{Host, Url};

use crate::error::{PinError, TargetRejectReason, TijoriError};

/// A pin as the owner writes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PinSpec {
    /// An origin, optionally with a path prefix.
    Origin {
        /// `https://host[:port][/prefix]`, or `https://*.base` with `allow_subdomains`.
        url: String,
        /// Opt-in for a leading `*.` label (matches exactly one label below the base).
        allow_subdomains: bool,
        /// Opt-in for `http` to a loopback IP literal.
        insecure_loopback: bool,
    },
    /// An environment variable name for `EnvVarSink` (`^[A-Z_][A-Z0-9_]{0,127}$`).
    EnvVar {
        /// The variable name.
        name: String,
    },
}

/// Most pins per version.
pub(crate) const MAX_PINS: usize = 16;

/// Built-in shared-hosting suffixes on which wildcards are refused (spec 04 §10.1; a heuristic, not a PSL).
pub const SHARED_HOSTING_SUFFIXES: &[&str] = &[
    "githubusercontent.com",
    "github.io",
    "gitlab.io",
    "bitbucket.io",
    "herokuapp.com",
    "appspot.com",
    "googleusercontent.com",
    "storage.googleapis.com",
    "web.app",
    "firebaseapp.com",
    "cloudfront.net",
    "amazonaws.com",
    "azurewebsites.net",
    "azureedge.net",
    "azurestaticapps.net",
    "blob.core.windows.net",
    "vercel.app",
    "netlify.app",
    "pages.dev",
    "workers.dev",
    "r2.dev",
    "trycloudflare.com",
    "ngrok.io",
    "ngrok-free.app",
    "onrender.com",
    "fly.dev",
    "glitch.me",
    "repl.co",
    "surge.sh",
    "blogspot.com",
    "wordpress.com",
];

const CC_SECOND_LEVEL: &[&str] = &[
    "co", "com", "net", "org", "gov", "edu", "ac", "or", "ne", "go", "gob", "nic", "mil",
];

/// Whether `name` matches `^[A-Z_][A-Z0-9_]{0,127}$`.
pub(crate) fn valid_env_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && (b[0].is_ascii_uppercase() || b[0] == b'_')
        && b[1..]
            .iter()
            .all(|&c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
}

fn has_encoded_slash(path: &str) -> bool {
    let l = path.to_ascii_lowercase();
    l.contains("%2f") || l.contains("%5c")
}

fn is_loopback(host: &Host<&str>) -> bool {
    match host {
        Host::Ipv4(a) => a.is_loopback(),
        Host::Ipv6(a) => a.is_loopback(),
        Host::Domain(_) => false,
    }
}

/// Canonical form of a pin with the built-in shared-hosting list only.
///
/// # Errors
///
/// A [`PinError`] for every rejection of spec 04 §10.1.
pub fn canonical_pin(spec: &PinSpec) -> Result<String, PinError> {
    canonical_pin_with(spec, &[])
}

/// Canonical form of a pin; `extra_suffixes` extends the shared-hosting list (`VaultConfig.extra_shared_suffixes`).
///
/// # Errors
///
/// A [`PinError`] for every rejection of spec 04 §10.1.
pub fn canonical_pin_with(spec: &PinSpec, extra_suffixes: &[String]) -> Result<String, PinError> {
    let (raw, allow_subdomains, insecure_loopback) = match spec {
        PinSpec::EnvVar { name } => {
            return if valid_env_name(name) {
                Ok(format!("env:{name}"))
            } else {
                Err(PinError::EnvName)
            };
        }
        PinSpec::Origin {
            url,
            allow_subdomains,
            insecure_loopback,
        } => (url.as_str(), *allow_subdomains, *insecure_loopback),
    };
    let (scheme_part, rest) = raw.split_once("://").ok_or(PinError::Unparseable)?;
    let (wildcard, rest) = match rest.strip_prefix("*.") {
        Some(r) => (true, r),
        None => {
            let host_end = rest.find(['/', ':', '?', '#']).unwrap_or(rest.len());
            if &rest[..host_end] == "*" {
                return Err(PinError::WildcardTooBroad);
            }
            (false, rest)
        }
    };
    if rest.contains('*') {
        return Err(PinError::WildcardPosition);
    }
    let url = Url::parse(&format!("{scheme_part}://{rest}")).map_err(|_| PinError::Unparseable)?;
    let host = url.host().ok_or(PinError::NoHost)?;
    match url.scheme() {
        "https" => {}
        "http" if insecure_loopback && !wildcard && is_loopback(&host) => {}
        "http" => return Err(PinError::InsecureScheme),
        _ => return Err(PinError::Scheme),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(PinError::Userinfo);
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(PinError::QueryOrFragment);
    }
    let host_str = url.host_str().ok_or(PinError::NoHost)?.to_owned();
    if host_str.ends_with('.') {
        return Err(PinError::TrailingDot);
    }
    let path = url.path();
    if has_encoded_slash(path) {
        return Err(PinError::EncodedSlash);
    }
    let prefix = path.trim_end_matches('/');
    if wildcard {
        if !matches!(host, Host::Domain(_)) {
            return Err(PinError::WildcardOnIp);
        }
        check_wildcard_base(&host_str, extra_suffixes)?;
        if !prefix.is_empty() {
            return Err(PinError::WildcardWithPath);
        }
        if !allow_subdomains {
            return Err(PinError::WildcardNotAllowed);
        }
    }
    let port = url.port_or_known_default().ok_or(PinError::Unparseable)?;
    Ok(format!(
        "{}://{}{host_str}:{port}{prefix}",
        url.scheme(),
        if wildcard { "*." } else { "" }
    ))
}

fn check_wildcard_base(base: &str, extra_suffixes: &[String]) -> Result<(), PinError> {
    let labels: Vec<&str> = base.split('.').collect();
    if labels.len() < 2 {
        return Err(PinError::WildcardTooBroad);
    }
    let tld = labels[labels.len() - 1];
    let sld = labels[labels.len() - 2];
    if tld.len() == 2
        && tld.bytes().all(|c| c.is_ascii_alphabetic())
        && CC_SECOND_LEVEL.contains(&sld)
        && labels.len() < 3
    {
        return Err(PinError::WildcardTooBroad);
    }
    let shared = SHARED_HOSTING_SUFFIXES
        .iter()
        .copied()
        .chain(extra_suffixes.iter().map(String::as_str))
        .any(|s| {
            let s = s.trim_start_matches('.');
            base.eq_ignore_ascii_case(s)
                || (base.len() > s.len()
                    && base[base.len() - s.len()..].eq_ignore_ascii_case(s)
                    && base.as_bytes()[base.len() - s.len() - 1] == b'.')
        });
    if shared {
        return Err(PinError::SharedHostingSuffix);
    }
    Ok(())
}

/// Canonicalises, sorts and deduplicates a pin list; 1..=16 pins.
pub(crate) fn canonical_pins(
    specs: &[PinSpec],
    extra_suffixes: &[String],
) -> Result<Vec<String>, PinError> {
    let mut v = specs
        .iter()
        .map(|s| canonical_pin_with(s, extra_suffixes))
        .collect::<Result<Vec<_>, _>>()?;
    v.sort();
    v.dedup();
    if v.is_empty() {
        return Err(PinError::NoPins);
    }
    if v.len() > MAX_PINS {
        return Err(PinError::TooManyPins);
    }
    Ok(v)
}

/// A canonical origin pin, parsed.
#[derive(Debug, PartialEq, Eq)]
struct ParsedPin<'a> {
    scheme: &'a str,
    host: &'a str,
    wildcard: bool,
    port: u16,
    path: Option<&'a str>,
}

fn parse_canonical(pin: &str) -> Option<ParsedPin<'_>> {
    let (scheme, rest) = pin.split_once("://")?;
    let (wildcard, rest) = match rest.strip_prefix("*.") {
        Some(r) => (true, r),
        None => (false, rest),
    };
    let host_end = if rest.starts_with('[') {
        rest.find(']')? + 1
    } else {
        rest.find(':')?
    };
    let host = &rest[..host_end];
    let after = rest[host_end..].strip_prefix(':')?;
    let port_end = after.find('/').unwrap_or(after.len());
    let port: u16 = after[..port_end].parse().ok()?;
    let path = &after[port_end..];
    Some(ParsedPin {
        scheme,
        host,
        wildcard,
        port,
        path: (!path.is_empty()).then_some(path),
    })
}

/// `scheme://host:port` of a parsed target.
pub(crate) fn origin_of(url: &Url) -> String {
    match (url.host_str(), url.port_or_known_default()) {
        (Some(h), Some(p)) => format!("{}://{h}:{p}", url.scheme()),
        (Some(h), None) => format!("{}://{h}", url.scheme()),
        _ => String::new(),
    }
}

/// A target parsed and checked by §10.2 steps 1–5.
pub(crate) struct Target {
    pub url: Url,
    pub origin: String,
}

/// §10.2 steps 1–5.
pub(crate) fn parse_target(target: &str) -> Result<Target, TijoriError> {
    let reject = |reason, target_origin| TijoriError::TargetRejected {
        reason,
        target_origin,
    };
    let url =
        Url::parse(target).map_err(|_| reject(TargetRejectReason::Unparseable, String::new()))?;
    let origin = origin_of(&url);
    if !url.username().is_empty() || url.password().is_some() {
        return Err(reject(TargetRejectReason::Userinfo, origin));
    }
    if !matches!(url.scheme(), "https" | "http") {
        return Err(reject(TargetRejectReason::Scheme, origin));
    }
    match url.host() {
        None => return Err(reject(TargetRejectReason::NoHost, origin)),
        Some(Host::Domain(d)) if d.ends_with('.') => {
            return Err(reject(TargetRejectReason::TrailingDot, origin));
        }
        Some(_) => {}
    }
    Ok(Target { url, origin })
}

/// Whether `url` matches the canonical origin pin `pin`; `use_path` applies the pin's path prefix.
pub(crate) fn pin_matches(pin: &str, url: &Url, use_path: bool) -> bool {
    let Some(p) = parse_canonical(pin) else {
        return false;
    };
    let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) else {
        return false;
    };
    if url.scheme() != p.scheme || port != p.port {
        return false;
    }
    let host_ok = if p.wildcard {
        matches!(url.host(), Some(Host::Domain(_)))
            && host.len() > p.host.len() + 1
            && host.ends_with(p.host)
            && host.as_bytes()[host.len() - p.host.len() - 1] == b'.'
            && {
                let label = &host[..host.len() - p.host.len() - 1];
                !label.is_empty() && !label.contains('.')
            }
    } else {
        host == p.host
    };
    if !host_ok {
        return false;
    }
    match (use_path, p.path) {
        (true, Some(prefix)) => {
            let path = url.path();
            (path == prefix
                || path
                    .strip_prefix(prefix)
                    .is_some_and(|r| r.starts_with('/')))
                && !has_encoded_slash(path)
        }
        _ => true,
    }
}

/// The normative matcher (spec 04 §10.2) over canonical pin strings; never touches ciphertext. Returns the pin
/// that matched.
///
/// # Errors
///
/// `TargetRejected` (steps 1–5) or `PinViolation` (no origin pin matches).
pub fn match_origin<'p>(pins: &'p [String], target: &str) -> Result<&'p str, TijoriError> {
    let t = parse_target(target)?;
    for pin in pins.iter().filter(|p| !p.starts_with("env:")) {
        if pin_matches(pin, &t.url, true) {
            return Ok(pin);
        }
    }
    Err(TijoriError::PinViolation {
        handle: None,
        sink: None,
        target_origin: t.origin,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn origin(url: &str) -> PinSpec {
        PinSpec::Origin {
            url: url.to_owned(),
            allow_subdomains: false,
            insecure_loopback: false,
        }
    }

    fn wild(url: &str) -> PinSpec {
        PinSpec::Origin {
            url: url.to_owned(),
            allow_subdomains: true,
            insecure_loopback: false,
        }
    }

    fn loopback(url: &str) -> PinSpec {
        PinSpec::Origin {
            url: url.to_owned(),
            allow_subdomains: false,
            insecure_loopback: true,
        }
    }

    #[test]
    fn pin_canonical_vectors() {
        let cases = [
            (
                origin("https://API.Example.com"),
                "https://api.example.com:443",
            ),
            (
                origin("https://api.example.com:8443/"),
                "https://api.example.com:8443",
            ),
            (
                origin("https://login.example.com/auth/"),
                "https://login.example.com:443/auth",
            ),
            (
                origin("https://bücher.example"),
                "https://xn--bcher-kva.example:443",
            ),
            (wild("https://*.example.com"), "https://*.example.com:443"),
            (origin("https://[2001:db8::1]"), "https://[2001:db8::1]:443"),
            (loopback("http://127.0.0.1:11434"), "http://127.0.0.1:11434"),
            (loopback("http://[::1]:8080"), "http://[::1]:8080"),
            (
                PinSpec::EnvVar {
                    name: "EXAMPLE_TOKEN".to_owned(),
                },
                "env:EXAMPLE_TOKEN",
            ),
        ];
        for (spec, want) in cases {
            assert_eq!(canonical_pin(&spec).unwrap(), want, "{spec:?}");
        }
    }

    #[test]
    fn pin_creation_rejections() {
        let cases = [
            (
                wild("https://*.githubusercontent.com"),
                PinError::SharedHostingSuffix,
            ),
            (wild("https://*.co.uk"), PinError::WildcardTooBroad),
            (wild("https://*.com"), PinError::WildcardTooBroad),
            (wild("https://*"), PinError::WildcardTooBroad),
            (wild("https://*.203.0.113.10"), PinError::WildcardOnIp),
            (origin("http://example.com"), PinError::InsecureScheme),
            (loopback("http://example.com"), PinError::InsecureScheme),
            (origin("http://127.0.0.1:11434"), PinError::InsecureScheme),
            (origin("https://user@host"), PinError::Userinfo),
            (origin("https://host."), PinError::TrailingDot),
            (origin("ftp://host"), PinError::Scheme),
            (origin("https://host/?q=1"), PinError::QueryOrFragment),
            (origin("https://host/#f"), PinError::QueryOrFragment),
            (origin("https://a*.host"), PinError::WildcardPosition),
            (origin("https://host/a*"), PinError::WildcardPosition),
            (
                origin("https://*.example.com"),
                PinError::WildcardNotAllowed,
            ),
            (wild("https://*.example.com/x"), PinError::WildcardWithPath),
            (origin("https://h/a%2Fb"), PinError::EncodedSlash),
            (origin("https://h/a%5cb"), PinError::EncodedSlash),
            (origin("not a url"), PinError::Unparseable),
            (origin("https://"), PinError::Unparseable),
            (
                PinSpec::EnvVar {
                    name: "lower".to_owned(),
                },
                PinError::EnvName,
            ),
        ];
        for (spec, want) in cases {
            assert_eq!(canonical_pin(&spec), Err(want), "{spec:?}");
        }
        assert!(canonical_pin(&wild("https://*.example.co.uk")).is_ok());
        assert!(canonical_pin(&wild("https://*.example.de")).is_ok());
        assert_eq!(canonical_pins(&[], &[]), Err(PinError::NoPins));
        let many: Vec<PinSpec> = (0..17)
            .map(|i| origin(&format!("https://h{i}.example")))
            .collect();
        assert_eq!(canonical_pins(&many, &[]), Err(PinError::TooManyPins));
        let dup = [
            origin("https://a.example"),
            origin("https://A.example:443/"),
        ];
        assert_eq!(
            canonical_pins(&dup, &[]).unwrap(),
            vec!["https://a.example:443".to_owned()]
        );
    }

    #[test]
    fn shared_suffix_list() {
        for s in SHARED_HOSTING_SUFFIXES {
            assert_eq!(
                canonical_pin(&wild(&format!("https://*.{s}"))),
                Err(PinError::SharedHostingSuffix),
                "{s}"
            );
            assert_eq!(
                canonical_pin(&wild(&format!("https://*.team.{s}"))),
                Err(PinError::SharedHostingSuffix),
                "{s}"
            );
        }
        // Not a suffix match: label boundary.
        assert!(canonical_pin(&wild("https://*.notgithub.io")).is_ok());
        let extra = vec!["corp.example".to_owned()];
        assert_eq!(
            canonical_pin_with(&wild("https://*.a.corp.example"), &extra),
            Err(PinError::SharedHostingSuffix)
        );
        assert!(canonical_pin_with(&wild("https://*.a.other.example"), &extra).is_ok());
    }

    #[test]
    fn wildcard_cc_sld_heuristic() {
        for b in [
            "co.uk", "com.au", "net.br", "gov.in", "ac.jp", "or.jp", "ne.jp", "go.jp", "gob.mx",
            "nic.in", "mil.br", "edu.au", "org.uk",
        ] {
            assert_eq!(
                canonical_pin(&wild(&format!("https://*.{b}"))),
                Err(PinError::WildcardTooBroad),
                "{b}"
            );
            assert!(
                canonical_pin(&wild(&format!("https://*.shop.{b}"))).is_ok(),
                "{b}"
            );
        }
        // Three-letter TLD or a second label outside the list is accepted.
        assert!(canonical_pin(&wild("https://*.co.com")).is_ok());
        assert!(canonical_pin(&wild("https://*.example.uk")).is_ok());
    }

    #[test]
    fn wildcard_one_label_only() {
        let pins = vec![canonical_pin(&wild("https://*.example.com")).unwrap()];
        assert!(match_origin(&pins, "https://a.example.com/").is_ok());
        assert!(match_origin(&pins, "https://a.b.example.com/").is_err());
        assert!(match_origin(&pins, "https://example.com/").is_err());
        assert!(match_origin(&pins, "https://.example.com/").is_err());
    }

    /// The 37 rows of spec 04 §10.3.
    pub(crate) fn match_vectors() -> Vec<(&'static str, &'static str, bool)> {
        let stripe = "https://api.stripe.com:443";
        let wild = "https://*.example.com:443";
        let login = "https://login.example.com:443/auth";
        vec![
            (stripe, "https://api.stripe.com/v1/charges", true),
            (stripe, "https://API.Stripe.COM/v1", true),
            (stripe, "https://api.stripe.com:443/x", true),
            (stripe, "https://api.stripe.com:8443/", false),
            (stripe, "http://api.stripe.com/", false),
            (stripe, "https://api.stripe.com@evil.com/", false),
            (stripe, "https://evil.com@api.stripe.com/", false),
            (stripe, "https://api.stripe.com.evil.com/", false),
            (stripe, "https://evil-api.stripe.com.attacker.io/", false),
            (stripe, "https://evilapi.stripe.com/", false),
            (stripe, "https://stripe.com/", false),
            (stripe, "https://api.stripe.com./", false),
            (stripe, "https://evil.com\\@api.stripe.com/", false),
            (stripe, "https://api.stripe.com%2eevil.com/", false),
            (stripe, "wss://api.stripe.com/", false),
            (stripe, "https://api.stripe.com#@evil.com", true),
            (wild, "https://a.example.com/", true),
            (wild, "https://a.b.example.com/", false),
            (wild, "https://example.com/", false),
            (wild, "https://aexample.com/", false),
            (wild, "https://a.example.com.evil.net/", false),
            (
                "https://paypal.com:443",
                "https://p\u{0430}ypal.com/",
                false,
            ),
            (
                "https://xn--bcher-kva.example:443",
                "https://bücher.example/",
                true,
            ),
            (
                "https://xn--bcher-kva.example:443",
                "https://xn--bcher-kva.example/",
                true,
            ),
            (
                "https://203.0.113.10:8443",
                "https://203.0.113.10:8443/",
                true,
            ),
            ("https://203.0.113.10:8443", "https://203.0.113.10/", false),
            (
                "https://203.0.113.10:8443",
                "https://0xCB.0.113.10:8443/",
                true,
            ),
            (
                "https://api.example.com:443",
                "https://93.184.216.34/",
                false,
            ),
            (
                "https://[2001:db8::1]:443",
                "https://[2001:0db8:0:0::1]/",
                true,
            ),
            (login, "https://login.example.com/auth", true),
            (login, "https://login.example.com/auth/signin?x=1", true),
            (login, "https://login.example.com/authevil", false),
            (login, "https://login.example.com/auth/../admin", false),
            (login, "https://login.example.com/auth%2F..%2Fadmin", false),
            ("http://127.0.0.1:11434", "http://127.0.0.1:11434/api", true),
            (
                "http://127.0.0.1:11434",
                "http://localhost:11434/api",
                false,
            ),
            ("env:GH_TOKEN", "https://api.github.com:443/", false),
        ]
    }

    #[test]
    fn pin_match_vectors() {
        let rows = match_vectors();
        assert_eq!(rows.len(), 37);
        for (i, (pin, target, want)) in rows.into_iter().enumerate() {
            let pins = vec![pin.to_owned()];
            let got = match_origin(&pins, target);
            assert_eq!(
                got.is_ok(),
                want,
                "row {}: {pin} vs {target}: {got:?}",
                i + 1
            );
            if let Ok(p) = got {
                assert_eq!(p, pin);
            }
        }
    }

    #[test]
    fn match_errors_report_origin_only() {
        let pins = vec!["https://api.stripe.com:443".to_owned()];
        match match_origin(&pins, "https://evil.example/path?token=abc") {
            Err(TijoriError::PinViolation { target_origin, .. }) => {
                assert_eq!(target_origin, "https://evil.example:443");
            }
            other => panic!("{other:?}"),
        }
        let reasons = [
            ("::", TargetRejectReason::Unparseable),
            ("https://u:p@api.stripe.com/", TargetRejectReason::Userinfo),
            ("ftp://api.stripe.com/", TargetRejectReason::Scheme),
            ("https://api.stripe.com./", TargetRejectReason::TrailingDot),
        ];
        for (t, want) in reasons {
            match match_origin(&pins, t) {
                Err(TijoriError::TargetRejected {
                    reason,
                    target_origin,
                }) => {
                    assert_eq!(reason, want, "{t}");
                    assert!(!target_origin.contains("u:p"));
                }
                other => panic!("{t}: {other:?}"),
            }
        }
        // A special scheme without a host does not parse; a non-special scheme may have none.
        assert!(matches!(
            parse_target("mailto:x@y"),
            Err(TijoriError::TargetRejected { .. })
        ));
        assert!(matches!(
            parse_target("https:///nohost"),
            Ok(_) | Err(TijoriError::TargetRejected { .. })
        ));
    }

    #[test]
    fn canonical_parse_edge_cases() {
        assert!(parse_canonical("garbage").is_none());
        assert!(parse_canonical("https://h").is_none());
        assert!(parse_canonical("https://h:notaport").is_none());
        assert!(parse_canonical("https://[::1").is_none());
        assert_eq!(
            parse_canonical("https://*.e.com:443").unwrap(),
            ParsedPin {
                scheme: "https",
                host: "e.com",
                wildcard: true,
                port: 443,
                path: None
            }
        );
        let url = Url::parse("https://a.example/").unwrap();
        assert!(!pin_matches("junk", &url, true));
        let url = Url::parse("data:text/plain,x").unwrap();
        assert!(!pin_matches("https://a.example:443", &url, true));
        assert_eq!(origin_of(&url), "");
        let url = Url::parse("foo://host/x").unwrap();
        assert_eq!(origin_of(&url), "foo://host");
        // Path prefix ignored when asked (form-action checks).
        let url = Url::parse("https://login.example.com/other").unwrap();
        assert!(pin_matches(
            "https://login.example.com:443/auth",
            &url,
            false
        ));
        assert!(!pin_matches(
            "https://login.example.com:443/auth",
            &url,
            true
        ));
        assert!(valid_env_name("_A1"));
        assert!(!valid_env_name(""));
        assert!(!valid_env_name("1A"));
        assert!(!valid_env_name(&"A".repeat(129)));
    }
}

/// Slow tier (spec 04 §10.3): 100,000 generated target strings; any match has the pin's host (or exactly one
/// non-empty label in front of a wildcard base), port and scheme on the parsed URL.
#[cfg(test)]
mod slow {
    use proptest::prelude::*;
    use url::Url;

    use super::{PinSpec, canonical_pin, match_origin, parse_canonical};

    const SCHEMES: &[&str] = &[
        "https",
        "http",
        "HTTPS",
        "wss",
        "ftp",
        "https:",
        "javascript",
    ];
    const USERINFO: &[&str] = &[
        "",
        "",
        "",
        "user@",
        "a:b@",
        "api.stripe.com@",
        "evil.com\\@",
        "%40@",
    ];
    const LABELS: &[&str] = &[
        "api",
        "API",
        "stripe",
        "example",
        "com",
        "evil",
        "a",
        "b",
        "login",
        "xn--bcher-kva",
        "bücher",
        "pаypal",
        "githubusercontent",
        "co",
        "uk",
        "127",
        "0",
        "1",
        "203",
        "113",
        "10",
        "0xCB",
        "%2e",
        "",
    ];
    const SEPS: &[&str] = &[".", ".", ".", "%2e", "\\", "@", "..", "。"];
    const PORTS: &[&str] = &[
        "", "", ":443", ":8443", ":80", ":11434", ":0", ":65536", ":",
    ];
    const PATHS: &[&str] = &[
        "",
        "/",
        "/auth",
        "/auth/x",
        "/authevil",
        "/auth/../admin",
        "/auth%2F..%2Fadmin",
        "/v1?x=1",
        "#@evil.com",
        "/%2e%2e/auth",
    ];

    fn pins() -> Vec<String> {
        let o = |url: &str, wild: bool, lo: bool| {
            canonical_pin(&PinSpec::Origin {
                url: url.to_owned(),
                allow_subdomains: wild,
                insecure_loopback: lo,
            })
            .unwrap()
        };
        vec![
            o("https://api.stripe.com", false, false),
            o("https://*.example.com", true, false),
            o("https://login.example.com/auth", false, false),
            o("https://203.0.113.10:8443", false, false),
            o("http://127.0.0.1:11434", false, true),
            o("https://xn--bcher-kva.example", false, false),
            "env:GH_TOKEN".to_owned(),
        ]
    }

    fn target() -> impl Strategy<Value = String> {
        (
            prop::sample::select(SCHEMES),
            prop::sample::select(USERINFO),
            prop::collection::vec(
                (prop::sample::select(LABELS), prop::sample::select(SEPS)),
                1..5,
            ),
            prop::sample::select(PORTS),
            prop::sample::select(PATHS),
        )
            .prop_map(|(scheme, user, labels, port, path)| {
                let mut host = String::new();
                for (i, (l, sep)) in labels.iter().enumerate() {
                    if i > 0 {
                        host.push_str(sep);
                    }
                    host.push_str(l);
                }
                format!("{scheme}://{user}{host}{port}{path}")
            })
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 100_000, ..ProptestConfig::default() })]

        #[test]
        fn match_implies_same_host_port_scheme(t in target()) {
            let pins = pins();
            if let Ok(pin) = match_origin(&pins, &t) {
                let url = Url::parse(&t).unwrap();
                let p = parse_canonical(pin).unwrap();
                prop_assert_eq!(url.scheme(), p.scheme);
                prop_assert_eq!(url.port_or_known_default(), Some(p.port));
                prop_assert!(url.username().is_empty() && url.password().is_none());
                let host = url.host_str().unwrap();
                if p.wildcard {
                    let label = host.strip_suffix(p.host).and_then(|l| l.strip_suffix('.'));
                    prop_assert!(label.is_some_and(|l| !l.is_empty() && !l.contains('.')), "{} vs {}", host, pin);
                } else {
                    prop_assert_eq!(host, p.host);
                }
                if let Some(prefix) = p.path {
                    let path = url.path();
                    let under = path.strip_prefix(prefix).is_some_and(|r| r.is_empty() || r.starts_with('/'));
                    prop_assert!(under, "{} under {}", path, prefix);
                }
            }
        }
    }
}
