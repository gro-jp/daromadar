//! Trust levels of content and sources: `TrustLevel` (spec 00 §2 row 17, spec 14 §6.1).

string_enum! {
    /// How far a piece of content can be trusted, by where it came from (spec 14 §6.1).
    ///
    /// Only `Owner` content carries authority (task instructions, answers, approvals). Everything
    /// else is data, whatever it says. Stored as `owner`, `daemon`, `trusted_tool`, `untrusted`
    /// (spec 15 `origin_trust`, spec 13 `result_trust`).
    ///
    /// ```
    /// use daromadar_types::TrustLevel;
    /// assert!(TrustLevel::Owner.carries_authority());
    /// assert!(!TrustLevel::TrustedTool.carries_authority());
    /// assert_eq!(TrustLevel::TrustedTool.as_str(), "trusted_tool");
    /// ```
    pub enum TrustLevel {
        /// The owner: messages through an authenticated surface, owner-authored config and schedules.
        Owner => "owner",
        /// Text the daemon itself generates (system prompt, receipts, status results).
        Daemon => "daemon",
        /// Results of daemon-owned tools whose content the daemon generated.
        TrustedTool => "trusted_tool",
        /// Web, browser, HTTP and network-file content, provider stderr, quarantined memory.
        Untrusted => "untrusted",
    }
}

impl TrustLevel {
    /// `true` only for [`TrustLevel::Owner`], the one level that carries authority.
    pub const fn carries_authority(self) -> bool {
        matches!(self, TrustLevel::Owner)
    }

    /// `true` for [`TrustLevel::Untrusted`], whose content is wrapped and taints the run.
    pub const fn is_untrusted(self) -> bool {
        matches!(self, TrustLevel::Untrusted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_names() {
        assert_eq!(
            TrustLevel::NAMES,
            ["owner", "daemon", "trusted_tool", "untrusted"]
        );
        for level in TrustLevel::ALL {
            assert_eq!(level.as_str().parse::<TrustLevel>().unwrap(), *level);
        }
    }

    #[test]
    fn authority_and_untrusted() {
        let authority: Vec<_> = TrustLevel::ALL
            .iter()
            .filter(|l| l.carries_authority())
            .collect();
        assert_eq!(authority, [&TrustLevel::Owner]);
        assert!(TrustLevel::Untrusted.is_untrusted());
        assert!(!TrustLevel::Daemon.is_untrusted());
    }
}
