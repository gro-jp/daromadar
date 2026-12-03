//! Test support (feature `testkit`, spec 03 §1, §8). Only dev-dependency edges enable the feature (spec 00 R8);
//! inside this crate it is also compiled for `cfg(test)`.
//!
//! - [`SimulatedClock`], [`SeqIdGen`]: deterministic time and ids.
//! - [`contract`]: the `GraphStore` contract of spec 03 §8.1 and
//!   [`assert_graph_store_contract!`](crate::assert_graph_store_contract).
//! - `MemGraphStore` fault injection: [`Fault`](crate::store::Fault), `MemGraphStore::inject_once`.

mod clock;
pub mod contract;

pub use clock::{SeqIdGen, SimulatedClock};
pub use contract::ContractEnv;
