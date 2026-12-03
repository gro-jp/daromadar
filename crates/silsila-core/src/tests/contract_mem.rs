//! `assert_graph_store_contract!` on `MemGraphStore` (spec 03 fast item 15).

use std::sync::Arc;

use crate::MemGraphStore;
use crate::testkit::ContractEnv;

crate::assert_graph_store_contract!(mem, async {
    ContractEnv {
        store: Arc::new(MemGraphStore::new()),
        nonce: "mem".into(),
    }
});
