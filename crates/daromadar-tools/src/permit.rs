//! The permit gate (spec 14 INV-05, spec 16 §7.2): the dispatcher is the only path to a handler.
//!
//! A handler runs only through [`crate::ToolRegistry::execute`], which consumes a [`DispatchPermit`]. A permit
//! names one call id and one call digest and can only come from the [`PermitMint`] that the registry
//! constructor returns once; the composition root hands that mint to the runtime's dispatcher, which mints a
//! permit only after the ledger row is `allowed` (`executing` for `Effect` and `IdempotentWrite`), or after an
//! approved intent's `approved → executing` commit. Neither type can be built, cloned or copied outside this
//! crate (SEC-DSP-01, compile-fail doctests in `redteam`).

use crate::digest::to_hex;
use daromadar_types::CallId;
use std::fmt;

/// Private type that keeps the permit types unconstructible outside the crate.
#[derive(Debug)]
struct Seal;

/// A single-use permission to execute one call (fields private; no `Clone`, no `Copy`).
pub struct DispatchPermit {
    call_id: CallId,
    call_digest: [u8; 32],
    _seal: Seal,
}

impl DispatchPermit {
    /// The call this permit is for.
    pub fn call_id(&self) -> CallId {
        self.call_id
    }

    /// The call digest this permit is for.
    pub fn call_digest(&self) -> &[u8; 32] {
        &self.call_digest
    }

    /// `true` when the permit covers exactly this call id and digest.
    pub(crate) fn covers(&self, call_id: CallId, call_digest: &[u8; 32]) -> bool {
        self.call_id == call_id && &self.call_digest == call_digest
    }
}

impl fmt::Debug for DispatchPermit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DispatchPermit")
            .field("call_id", &self.call_id)
            .field("call_digest", &to_hex(&self.call_digest))
            .finish()
    }
}

/// The one source of permits (no `Clone`). Only the registry constructor creates it.
pub struct PermitMint {
    _seal: Seal,
}

impl PermitMint {
    /// Created only together with a registry.
    pub(crate) fn new() -> Self {
        Self { _seal: Seal }
    }

    /// Mints a permit for one call.
    pub fn mint(&self, call_id: CallId, call_digest: [u8; 32]) -> DispatchPermit {
        DispatchPermit {
            call_id,
            call_digest,
            _seal: Seal,
        }
    }
}

impl fmt::Debug for PermitMint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PermitMint")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daromadar_types::SeededIdGen;

    #[test]
    fn permit_fields_and_cover() {
        let ids = SeededIdGen::new(1);
        let call = CallId::generate(&ids);
        let other = CallId::generate(&ids);
        let mint = PermitMint::new();
        let permit = mint.mint(call, [7; 32]);
        assert_eq!(permit.call_id(), call);
        assert_eq!(permit.call_digest(), &[7; 32]);
        assert!(permit.covers(call, &[7; 32]));
        assert!(!permit.covers(other, &[7; 32]));
        assert!(!permit.covers(call, &[8; 32]));
        let debug = format!("{permit:?}");
        assert!(debug.contains(&"07".repeat(32)) && debug.contains("DispatchPermit"));
        assert_eq!(format!("{mint:?}"), "PermitMint");
        assert_eq!(format!("{:?}", Seal), "Seal");
    }
}
