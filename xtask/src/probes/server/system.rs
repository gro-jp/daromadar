//! The probe server's host reads: the wall clock and OS randomness.
//!
//! Everything else in `probes/server*` gets these injected (`RequestLog`'s clock, the token bytes
//! of [`super::ProbeToken::from_bytes`], the sleeper of [`super::tools::Sleeper`]), so the unit
//! tests stay deterministic. xtask is exempt from the determinism bans (spec 00 §9.1); the module
//! still follows the `system` convention of spec 00 §5 so the host reads are in one place.

use std::io::Read as _;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Context as _;

/// The OS random device read for token bytes (present on macOS and Linux).
const RANDOM_DEVICE: &str = "/dev/urandom";

/// Wall-clock time in epoch milliseconds, for the request log's `t_ms` and the default log name.
#[allow(clippy::disallowed_methods)] // SYSTEM: the request log records wall-clock times (spec 11 §3.2); tests inject a clock.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// `N` bytes of OS randomness from [`RANDOM_DEVICE`].
///
/// # Errors
///
/// Fails when the device cannot be opened or read.
// SYSTEM: the per-run bearer token needs 32 bytes of OS randomness (spec 16 §4.1 format).
pub fn random_bytes<const N: usize>() -> anyhow::Result<[u8; N]> {
    let mut device = std::fs::File::open(RANDOM_DEVICE)
        .with_context(|| format!("cannot open {RANDOM_DEVICE}"))?;
    let mut bytes = [0u8; N];
    device
        .read_exact(&mut bytes)
        .with_context(|| format!("cannot read {RANDOM_DEVICE}"))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_bytes_are_not_all_equal_across_two_reads() {
        let a: [u8; 32] = random_bytes().unwrap();
        let b: [u8; 32] = random_bytes().unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn now_is_after_2026() {
        assert!(now_ms() > 1_767_225_600_000);
    }
}
