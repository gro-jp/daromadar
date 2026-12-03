//! Test support (feature `testkit`, spec 03 §1, §8, §13). Only dev-dependency edges enable the feature (spec 00
//! R8); inside this crate it is also compiled for `cfg(test)`.
//!
//! - [`SimulatedClock`], [`SeqIdGen`]: deterministic time and ids.
//! - [`contract`]: the `GraphStore` contract of spec 03 §8.1 and
//!   [`assert_graph_store_contract!`](crate::assert_graph_store_contract).
//! - [`fixture`]: the synthetic fixture generator of spec 03 §13 and its SplitMix64 PRNG.
//! - [`bench`]: the benchmark workloads of spec 03 §13 (timed by `benches/silsila.rs`).
//! - `MemGraphStore` fault injection: [`Fault`](crate::store::Fault), `MemGraphStore::inject_once`.

pub mod bench;
mod clock;
pub mod contract;
pub mod fixture;

pub use clock::{SeqIdGen, SimulatedClock};
pub use contract::ContractEnv;
pub use fixture::{Fixture, FixtureSpec, SplitMix64, synthetic};
