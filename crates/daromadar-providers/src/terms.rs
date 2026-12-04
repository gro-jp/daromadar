//! The vendor terms quote sets (spec 05 §14.4, §15) and their digest (§4.4).
//!
//! Before a CLI provider is enrolled, the owner is shown its vendor's quote set verbatim, with URLs, and
//! types `I accept` (until `m6-router` inside `daromadar init`, §14.5). The acknowledgement stores the
//! digest of the shipped set; a provider is routable only while the stored digest equals the digest of
//! the set this build ships, so a changed text (with its `quote_set_version` bumped) needs a new
//! acknowledgement. The codex and agy sets arrive with their adapters (M6).

use daromadar_types::ProviderId;
use daromadar_types::canon::{self, Encoder, Value};

use crate::state::ProviderProfileRow;

/// The canon domain of the terms digest (spec 00 §10.4).
pub const TERMS_DIGEST_DOMAIN: &str = "daromadar.provider.terms.v1";

/// One vendor's quote set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuoteSet {
    /// The provider id it is shown for.
    pub provider: &'static str,
    /// Incremented whenever a quote changes.
    pub quote_set_version: u32,
    /// The quotes in their listed order, each exactly as printed: the quoted text, then its source URL.
    pub quotes: &'static [&'static str],
}

impl QuoteSet {
    /// The `terms_digest` of this set (§4.4).
    pub fn digest(&self) -> [u8; 32] {
        terms_digest(self.provider, self.quote_set_version, self.quotes)
    }

    /// Whether `profile` holds a current acknowledgement of this set: `terms_ack_at_ms` is set and
    /// `terms_digest` equals this set's digest (the §14.4 enrollment predicate).
    pub fn acknowledged_by(&self, profile: &ProviderProfileRow) -> bool {
        profile.terms_ack_at_ms.is_some() && profile.terms_digest == Some(self.digest())
    }

    /// The text shown to the owner: the quotes, separated by blank lines.
    pub fn text(&self) -> String {
        self.quotes.join("\n\n")
    }
}

/// `digest("daromadar.provider.terms.v1", 1 Str provider_id, 2 U32 quote_set_version, 3 List<Str> quotes)`.
pub fn terms_digest(provider: &str, quote_set_version: u32, quotes: &[&str]) -> [u8; 32] {
    canon::sha256(&terms_encoding(provider, quote_set_version, quotes))
}

fn terms_encoding(provider: &str, quote_set_version: u32, quotes: &[&str]) -> Vec<u8> {
    let encode = || -> Result<Vec<u8>, canon::CanonError> {
        let mut e = Encoder::new(TERMS_DIGEST_DOMAIN)?;
        e.field(1, Value::Str(provider))?
            .field(2, Value::U32(quote_set_version))?
            .field(
                3,
                Value::List(quotes.iter().map(|q| Value::Str(q)).collect()),
            )?;
        Ok(e.finish())
    };
    // The domain is a valid constant, the tags increase and a quote set is far below the 16 MiB limit, so
    // the encoder cannot fail; an empty encoding would make every acknowledgement mismatch (fail closed).
    encode().unwrap_or_default()
}

/// The quote set shipped for `provider`, if this build has one.
pub fn quote_set(provider: &ProviderId) -> Option<&'static QuoteSet> {
    TERMS_QUOTE_SETS
        .iter()
        .find(|s| s.provider == provider.as_str())
}

/// Whether `profile` holds a current acknowledgement of the quote set shipped for its provider. `false`
/// when this build ships no set for it.
pub fn terms_acknowledged(profile: &ProviderProfileRow) -> bool {
    quote_set(&profile.provider_id).is_some_and(|s| s.acknowledged_by(profile))
}

/// The quote sets this build ships, keyed by provider (§14.4).
pub static TERMS_QUOTE_SETS: &[QuoteSet] = &[CLAUDE_QUOTE_SET];

/// Spec 05 §15.1 (Anthropic), verbatim.
const CLAUDE_QUOTE_SET: QuoteSet = QuoteSet {
    provider: daromadar_types::provider::CLAUDE,
    quote_set_version: 1,
    quotes: &[
        "\"Nothing changes for your plan: when you're signed in with your Claude plan, the Claude Agent SDK and \
         `claude -p` still draw from your subscription limits.\" — \
         https://support.claude.com/en/articles/15036540-use-the-claude-agent-sdk-with-your-claude-plan (update \
         October 7, 2026)",
        "\"Update June 15, 2026: We've paused the previously-announced changes to Claude Agent SDK usage. For now, \
         nothing has changed: Claude Agent SDK, `claude -p`, and third-party app usage still draw from your \
         subscription limits.\" — \
         https://support.claude.com/en/articles/15036540-use-the-claude-agent-sdk-with-your-claude-plan",
        "\"Nor does it prevent an end user from signing in to the unmodified Claude Code binary with their own \
         Claude subscription\" — https://code.claude.com/docs/en/legal-and-compliance.md",
        "\"OAuth authentication is intended exclusively for purchasers of Claude Free, Pro, Max, Ultra, Team, and \
         Enterprise subscription plans and is designed to support ordinary use of Claude Code and other native \
         Anthropic applications.\" \"Advertised usage limits for Pro, Max, and Ultra plans assume ordinary, \
         individual usage of Claude Code and the Agent SDK.\" \"Anthropic reserves the right to take measures to \
         enforce these restrictions and may do so without prior notice.\" — \
         https://code.claude.com/docs/en/legal-and-compliance.md",
        "\"Developers building products or services that interact with Claude's capabilities, including those \
         using the Agent SDK, should use API key authentication through Claude Console or a supported cloud \
         provider. Anthropic does not permit third-party developers to offer Claude.ai login into their own \
         applications, or to route requests through Free, Pro, Max, or Ultra plan credentials on behalf of their \
         users. Moreover, developers may not collect, store, or intermediate Claude.ai credentials or session \
         tokens — sign-in to a Claude account must complete through Anthropic's own flow.\" — \
         https://code.claude.com/docs/en/legal-and-compliance.md",
        "\"Except when you are accessing our Services via an Anthropic API Key or where we otherwise explicitly \
         permit it, to access the Services through automated or non-human means, whether through a bot, script, \
         or otherwise.\" — https://www.anthropic.com/legal/consumer-terms",
        "\"Resell, proxy, or otherwise provide access to Claude through unauthorized means, including services that \
         route requests through consumer subscriptions or misrepresent the product or client being used\" — \
         https://www.anthropic.com/legal/aup",
        "\"Generate a long-lived OAuth token for CI and scripts. Prints the token to the terminal without saving \
         it. Requires a Claude subscription.\" — https://code.claude.com/docs/en/cli-reference.md",
        "\"`--bare` is the recommended mode for scripted and SDK calls that don't need hooks, and will become the \
         default for `-p` in a future release.\" \"In bare mode, Claude Code never reads OAuth credentials or the \
         system keychain.\" — https://code.claude.com/docs/en/headless.md",
    ],
};

#[cfg(test)]
mod tests;
