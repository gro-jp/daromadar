//! Where a run came from: `TriggerOrigin` (spec 00 §2 row 17, spec 12, spec 13 `runs.trigger_origin`).

string_enum! {
    /// What started a run. Stored as `interactive`, `scheduled`, `followup`, `api` (spec 13's
    /// `runs.trigger_origin` CHECK list). There is no webhook or chat variant (owner decision D1).
    ///
    /// ```
    /// use daromadar_types::TriggerOrigin;
    /// assert!(TriggerOrigin::Scheduled.is_unattended());
    /// assert_eq!("followup".parse::<TriggerOrigin>().unwrap(), TriggerOrigin::Followup);
    /// ```
    pub enum TriggerOrigin {
        /// The owner started it from the console or the CLI.
        Interactive => "interactive",
        /// A schedule fired (cron or one-shot).
        Scheduled => "scheduled",
        /// A follow-up run created from an earlier run (`continue_conversation` or a follow-up schedule).
        Followup => "followup",
        /// Started through the `/api/v1` HTTP API.
        Api => "api",
    }
}

impl TriggerOrigin {
    /// `true` for runs that start without the owner present (`Scheduled`, `Followup`); spec 07
    /// and spec 05's `allow_unattended` treat these differently.
    pub const fn is_unattended(self) -> bool {
        matches!(self, TriggerOrigin::Scheduled | TriggerOrigin::Followup)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_names_match_spec_13_check_list() {
        assert_eq!(
            TriggerOrigin::NAMES,
            ["interactive", "scheduled", "followup", "api"]
        );
    }

    #[test]
    fn unattended() {
        let unattended: Vec<_> = TriggerOrigin::ALL
            .iter()
            .copied()
            .filter(|o| o.is_unattended())
            .collect();
        assert_eq!(
            unattended,
            [TriggerOrigin::Scheduled, TriggerOrigin::Followup]
        );
    }
}
