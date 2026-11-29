//! Step retry policy with integer math and deterministic jitter (spec 01 §6).

use serde::{Deserialize, Serialize};

use crate::canon::sha256;
use crate::error::ZaaminError;
use crate::ids::RunId;

/// How a `step` retries `AttemptError::Retryable` failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RetryPolicy {
    /// Total attempts, `>= 1`; 1 = no retry.
    pub max_attempts: u32,
    /// Delay after the first failed attempt, before jitter.
    pub initial_backoff_ms: u64,
    /// Upper bound of every delay.
    pub max_backoff_ms: u64,
    /// Growth per attempt in hundredths: 200 = 2.0x; `>= 100`.
    pub multiplier_x100: u32,
    /// `0..=100`: share of the delay that is randomized downward.
    pub jitter_x100: u32,
}

impl Default for RetryPolicy {
    /// 5 attempts, 1 s initial, 60 s max, 2.0x, 20 % jitter.
    fn default() -> Self {
        Self {
            max_attempts: 5,
            initial_backoff_ms: 1_000,
            max_backoff_ms: 60_000,
            multiplier_x100: 200,
            jitter_x100: 20,
        }
    }
}

impl RetryPolicy {
    /// A policy that never retries.
    #[must_use]
    pub fn no_retry() -> Self {
        Self {
            max_attempts: 1,
            ..Self::default()
        }
    }

    /// Rejects `max_attempts = 0`, `multiplier_x100 < 100` and `jitter_x100 > 100`
    /// ([`ZaaminError::InvalidRetryPolicy`] naming the field).
    pub fn validate(&self) -> Result<(), ZaaminError> {
        if self.max_attempts == 0 {
            return Err(ZaaminError::InvalidRetryPolicy {
                field: "max_attempts",
            });
        }
        if self.multiplier_x100 < 100 {
            return Err(ZaaminError::InvalidRetryPolicy {
                field: "multiplier_x100",
            });
        }
        if self.jitter_x100 > 100 {
            return Err(ZaaminError::InvalidRetryPolicy {
                field: "jitter_x100",
            });
        }
        Ok(())
    }

    /// Delay before the next attempt, where `attempt` is the number of the attempt that just failed (1-based; 0 is
    /// treated as 1).
    ///
    /// `d = initial`; repeat `attempt − 1` times `d = min(max, d.saturating_mul(multiplier_x100) / 100)`;
    /// `d = min(d, max)`; `j = d * jitter_x100 / 100`; `r` = first 8 bytes (big-endian) of
    /// `SHA-256("ZMNJ" ‖ run_id bytes ‖ seq BE ‖ attempt BE)`; result `d − (if j == 0 { 0 } else { r % (j + 1) })`.
    /// Reproducible without journaling entropy.
    #[must_use]
    pub fn delay_ms(&self, run_id: &RunId, seq: u32, attempt: u32) -> u64 {
        let attempt = attempt.max(1);
        let mut d = self.initial_backoff_ms;
        let mult = u64::from(self.multiplier_x100);
        for _ in 1..attempt {
            let next = self.max_backoff_ms.min(d.saturating_mul(mult) / 100);
            if next == d {
                break; // fixed point (multiplier 1.0x or capped): further rounds change nothing
            }
            d = next;
        }
        d = d.min(self.max_backoff_ms);
        // d * jitter / 100 without overflow: jitter_x100 <= 100 after validate; clamp defensively.
        let jitter = u128::from(self.jitter_x100.min(100));
        let j = u64::try_from(u128::from(d) * jitter / 100).unwrap_or(d);
        if j == 0 {
            return d;
        }
        d - jitter_draw(run_id, seq, attempt) % (j + 1)
    }

    /// Delay after a failed attempt, honouring `AttemptError::Retryable { retry_after_ms: Some(x) }`, which replaces
    /// the computed delay with `min(x, max_backoff_ms)`.
    #[must_use]
    pub fn next_delay_ms(
        &self,
        run_id: &RunId,
        seq: u32,
        attempt: u32,
        retry_after_ms: Option<u64>,
    ) -> u64 {
        match retry_after_ms {
            Some(x) => x.min(self.max_backoff_ms),
            None => self.delay_ms(run_id, seq, attempt),
        }
    }
}

fn jitter_draw(run_id: &RunId, seq: u32, attempt: u32) -> u64 {
    let mut buf = Vec::with_capacity(4 + 16 + 4 + 4);
    buf.extend_from_slice(b"ZMNJ");
    buf.extend_from_slice(run_id.0.as_bytes());
    buf.extend_from_slice(&seq.to_be_bytes());
    buf.extend_from_slice(&attempt.to_be_bytes());
    let h = sha256(&buf);
    let mut first = [0u8; 8];
    first.copy_from_slice(&h[..8]);
    u64::from_be_bytes(first)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn rid() -> RunId {
        RunId(uuid::Uuid::from_u128(
            0x0192_0000_0000_7000_8000_0000_0000_0001,
        ))
    }

    #[test]
    fn validate_rules() {
        assert!(RetryPolicy::default().validate().is_ok());
        assert!(RetryPolicy::no_retry().validate().is_ok());
        let p = RetryPolicy {
            max_attempts: 0,
            ..RetryPolicy::default()
        };
        assert_eq!(
            p.validate(),
            Err(ZaaminError::InvalidRetryPolicy {
                field: "max_attempts"
            })
        );
        let p = RetryPolicy {
            multiplier_x100: 99,
            ..RetryPolicy::default()
        };
        assert_eq!(
            p.validate(),
            Err(ZaaminError::InvalidRetryPolicy {
                field: "multiplier_x100"
            })
        );
        let p = RetryPolicy {
            jitter_x100: 101,
            ..RetryPolicy::default()
        };
        assert_eq!(
            p.validate(),
            Err(ZaaminError::InvalidRetryPolicy {
                field: "jitter_x100"
            })
        );
    }

    #[test]
    fn default_table_attempts_1_to_10() {
        let p = RetryPolicy::default();
        let nominal = [
            1_000u64, 2_000, 4_000, 8_000, 16_000, 32_000, 60_000, 60_000, 60_000, 60_000,
        ];
        let no_jitter = RetryPolicy {
            jitter_x100: 0,
            ..p
        };
        for (i, &d) in nominal.iter().enumerate() {
            let attempt = u32::try_from(i).unwrap() + 1;
            assert_eq!(
                no_jitter.delay_ms(&rid(), 3, attempt),
                d,
                "attempt {attempt}"
            );
            let got = p.delay_ms(&rid(), 3, attempt);
            assert!(
                got <= d && got >= d - d * 20 / 100,
                "attempt {attempt}: {got}"
            );
            assert_eq!(got, p.delay_ms(&rid(), 3, attempt), "deterministic");
        }
    }

    #[test]
    fn golden_jitter() {
        // r = u64::from_be_bytes(SHA-256("ZMNJ" ‖ run_id ‖ 3u32 BE ‖ 1u32 BE)[0..8]), computed with shasum.
        let r = jitter_draw(&rid(), 3, 1);
        assert_eq!(
            RetryPolicy::default().delay_ms(&rid(), 3, 1),
            1_000 - r % 201
        );
        assert_eq!(r, 0x6129_2770_6d27_0219);
    }

    #[test]
    fn saturation_and_caps() {
        // u64::MAX initial: the multiplication saturates before the division, so the formula settles at MAX / 100.
        let p = RetryPolicy {
            initial_backoff_ms: u64::MAX,
            max_backoff_ms: u64::MAX,
            jitter_x100: 0,
            ..RetryPolicy::default()
        };
        assert_eq!(p.delay_ms(&rid(), 0, 1), u64::MAX);
        assert_eq!(p.delay_ms(&rid(), 0, 2), u64::MAX / 100);
        assert_eq!(p.delay_ms(&rid(), 0, 10), u64::MAX / 100);
        let p = RetryPolicy {
            jitter_x100: 20,
            ..p
        };
        assert!(p.delay_ms(&rid(), 0, 1) >= u64::MAX - u64::MAX / 5);
        // initial above max is capped
        let p = RetryPolicy {
            initial_backoff_ms: 5_000,
            max_backoff_ms: 1_000,
            jitter_x100: 0,
            ..RetryPolicy::default()
        };
        assert_eq!(p.delay_ms(&rid(), 0, 1), 1_000);
        // multiplier 1.0x keeps the delay constant (and terminates quickly for huge attempts)
        let p = RetryPolicy {
            multiplier_x100: 100,
            jitter_x100: 0,
            ..RetryPolicy::default()
        };
        assert_eq!(p.delay_ms(&rid(), 0, u32::MAX), 1_000);
        // attempt 0 behaves as attempt 1
        assert_eq!(
            RetryPolicy::default().delay_ms(&rid(), 0, 0),
            RetryPolicy::default().delay_ms(&rid(), 0, 1)
        );
        // full jitter stays within [0, d]
        let p = RetryPolicy {
            jitter_x100: 100,
            ..RetryPolicy::default()
        };
        assert!(p.delay_ms(&rid(), 1, 2) <= 2_000);
        // zero initial backoff
        let p = RetryPolicy {
            initial_backoff_ms: 0,
            ..RetryPolicy::default()
        };
        assert_eq!(p.delay_ms(&rid(), 1, 4), 0);
    }

    #[test]
    fn retry_after_is_capped() {
        let p = RetryPolicy::default();
        assert_eq!(p.next_delay_ms(&rid(), 0, 1, Some(5)), 5);
        assert_eq!(p.next_delay_ms(&rid(), 0, 1, Some(10_000_000)), 60_000);
        assert_eq!(
            p.next_delay_ms(&rid(), 0, 2, None),
            p.delay_ms(&rid(), 0, 2)
        );
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]
        #[test]
        fn jitter_bounds(seq in any::<u32>(), attempt in 1u32..40, jitter in 0u32..=100, u in any::<u128>()) {
            let p = RetryPolicy { jitter_x100: jitter, ..RetryPolicy::default() };
            let id = RunId(uuid::Uuid::from_u128(u));
            let nominal = RetryPolicy { jitter_x100: 0, ..p }.delay_ms(&id, seq, attempt);
            let got = p.delay_ms(&id, seq, attempt);
            prop_assert!(got <= nominal);
            prop_assert!(got >= nominal - nominal * u64::from(jitter) / 100);
            prop_assert_eq!(got, p.delay_ms(&id, seq, attempt));
        }
    }
}
