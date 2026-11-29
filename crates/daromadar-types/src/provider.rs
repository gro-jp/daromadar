//! Provider identifiers: `ProviderId` (spec 00 §2 row 17, spec 05 §2, spec 13 `provider_id` CHECKs).

use std::fmt;
use std::str::FromStr;

/// The id of the subscription CLI provider `claude`.
pub const CLAUDE: &str = "claude";
/// The id of the subscription CLI provider `codex`.
pub const CODEX: &str = "codex";
/// The id of the subscription CLI provider `agy` (Antigravity).
pub const AGY: &str = "agy";
/// Prefix of raw-API provider ids (`api:<name>`).
pub const API_PREFIX: &str = "api:";
/// Longest `<name>` of an `api:<name>` id (spec 13 pattern `[a-z0-9][a-z0-9_-]{0,62}`).
pub const MAX_API_NAME_LEN: usize = 63;

/// A validated provider id: `claude`, `codex`, `agy` or `api:<name>` with `<name>` matching
/// `^[a-z0-9][a-z0-9_-]{0,62}$` (spec 05 §2; the same pattern as spec 13's `provider_id` CHECKs).
///
/// Serialised as the plain string; deserialisation validates, so an invalid id is a decode error.
///
/// ```
/// use daromadar_types::ProviderId;
/// let codex: ProviderId = "codex".parse().unwrap();
/// assert!(!codex.is_api());
/// let ollama = ProviderId::api("ollama").unwrap();
/// assert_eq!(ollama.as_str(), "api:ollama");
/// assert_eq!(ollama.api_name(), Some("ollama"));
/// assert!("api:Foo".parse::<ProviderId>().is_err());
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProviderId(String);

/// A string that is not a valid [`ProviderId`]. The message explains the format and never echoes
/// the rejected input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "invalid provider id: expected claude, codex, agy or api:<name> where <name> is 1 to 63 \
     characters of a-z, 0-9, '_' and '-' starting with a letter or digit"
)]
pub struct InvalidProviderId;

impl ProviderId {
    /// Parses and validates a provider id.
    pub fn parse(text: &str) -> Result<Self, InvalidProviderId> {
        if is_valid(text) {
            Ok(Self(text.to_owned()))
        } else {
            Err(InvalidProviderId)
        }
    }

    /// The `claude` provider.
    pub fn claude() -> Self {
        Self(CLAUDE.to_owned())
    }

    /// The `codex` provider.
    pub fn codex() -> Self {
        Self(CODEX.to_owned())
    }

    /// The `agy` (Antigravity) provider.
    pub fn agy() -> Self {
        Self(AGY.to_owned())
    }

    /// The raw-API provider `api:<name>`.
    pub fn api(name: &str) -> Result<Self, InvalidProviderId> {
        if is_valid_api_name(name) {
            Ok(Self(format!("{API_PREFIX}{name}")))
        } else {
            Err(InvalidProviderId)
        }
    }

    /// The id as stored (`"claude"`, `"api:ollama"`, …).
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The owned string.
    pub fn into_string(self) -> String {
        self.0
    }

    /// `true` for `api:<name>` providers (raw HTTP APIs; they never receive MCP tokens).
    pub fn is_api(&self) -> bool {
        self.0.starts_with(API_PREFIX)
    }

    /// `<name>` of an `api:<name>` id; `None` for the CLI providers.
    pub fn api_name(&self) -> Option<&str> {
        self.0.strip_prefix(API_PREFIX)
    }
}

/// `true` if `name` is a valid `<name>` part of an `api:<name>` provider id.
pub fn is_valid_api_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    let Some((first, rest)) = bytes.split_first() else {
        return false;
    };
    bytes.len() <= MAX_API_NAME_LEN
        && matches!(first, b'a'..=b'z' | b'0'..=b'9')
        && rest
            .iter()
            .all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

fn is_valid(text: &str) -> bool {
    match text.strip_prefix(API_PREFIX) {
        Some(name) => is_valid_api_name(name),
        None => matches!(text, CLAUDE | CODEX | AGY),
    }
}

impl fmt::Display for ProviderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for ProviderId {
    type Err = InvalidProviderId;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl TryFrom<String> for ProviderId {
    type Error = InvalidProviderId;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if is_valid(&value) {
            Ok(Self(value))
        } else {
            Err(InvalidProviderId)
        }
    }
}

impl AsRef<str> for ProviderId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl serde::Serialize for ProviderId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> serde::Deserialize<'de> for ProviderId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::try_from(text).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_providers() {
        for (id, text) in [
            (ProviderId::claude(), "claude"),
            (ProviderId::codex(), "codex"),
            (ProviderId::agy(), "agy"),
        ] {
            assert_eq!(id.as_str(), text);
            assert_eq!(id.to_string(), text);
            assert_eq!(text.parse::<ProviderId>().unwrap(), id);
            assert!(!id.is_api());
            assert_eq!(id.api_name(), None);
            assert_eq!(id.as_ref(), text);
        }
    }

    #[test]
    fn api_providers() {
        let id = ProviderId::api("open-ai_2").unwrap();
        assert!(id.is_api());
        assert_eq!(id.api_name(), Some("open-ai_2"));
        assert_eq!(id.clone().into_string(), "api:open-ai_2");
        let longest = "a".repeat(MAX_API_NAME_LEN);
        assert!(ProviderId::api(&longest).is_ok());
        assert!(ProviderId::api(&format!("{longest}a")).is_err());
    }

    #[test]
    fn rejects_outside_pattern() {
        for bad in [
            "", "Claude", "gpt", "api:", "api:Foo", "api:_x", "api:-x", "api:a b", "api:é",
            " claude",
        ] {
            assert_eq!(bad.parse::<ProviderId>(), Err(InvalidProviderId), "{bad:?}");
            assert!(ProviderId::try_from(bad.to_owned()).is_err());
        }
        assert!(InvalidProviderId.to_string().contains("api:<name>"));
    }

    #[test]
    fn serde_validates() {
        let id = ProviderId::api("ollama").unwrap();
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, "\"api:ollama\"");
        assert_eq!(serde_json::from_str::<ProviderId>(&json).unwrap(), id);
        assert!(serde_json::from_str::<ProviderId>("\"api:Foo\"").is_err());
        assert!(serde_json::from_str::<ProviderId>("1").is_err());
    }
}
