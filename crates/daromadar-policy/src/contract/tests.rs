//! The three contracts against this crate's mem stores (spec 07 Tests G5, B5, V2, V3).

use std::sync::Arc;

use daromadar_types::control_mac::FakeControlMacKey;
use daromadar_types::{
    ActorId, CallId, GrantId, IdGen, PolicyVersionId, RunId, SeededIdGen, TurnId, WorkspaceId,
};

use super::{
    BudgetContractEnv, GrantContractEnv, GrantTamper, Owner, PolicyVersionContractEnv,
    PolicyVersionTamper,
};
use crate::budget::BudgetStore;
use crate::facts::PolicyAuditFact;
use crate::grants::GrantStore;
use crate::mem::{MemBudgetStore, MemGrantStore, MemPolicyVersionStore};
use crate::versions::PolicyVersionStore;

fn key() -> Arc<FakeControlMacKey> {
    Arc::new(FakeControlMacKey::new([0x42; 32]))
}

struct MemGrantEnv {
    key: Arc<FakeControlMacKey>,
    store: Arc<MemGrantStore>,
    ids: SeededIdGen,
}

impl MemGrantEnv {
    fn new() -> Self {
        let key = key();
        MemGrantEnv {
            store: Arc::new(MemGrantStore::new(key.clone())),
            key,
            ids: SeededIdGen::new(7),
        }
    }
}

#[async_trait::async_trait]
impl GrantContractEnv for MemGrantEnv {
    fn store(&self) -> Arc<dyn GrantStore> {
        self.store.clone()
    }
    fn set_sealed(&self, sealed: bool) {
        self.key.set_sealed(sealed);
    }
    fn new_id(&self) -> uuid::Uuid {
        self.ids.new_id()
    }
    async fn owner(&self) -> Owner {
        Owner {
            workspace_id: WorkspaceId::generate(&self.ids),
            actor_id: ActorId::generate(&self.ids),
        }
    }
    async fn run(&self, _owner: &Owner) -> RunId {
        RunId::generate(&self.ids)
    }
    async fn call(&self, _owner: &Owner, _run: RunId) -> CallId {
        CallId::generate(&self.ids)
    }
    async fn tamper(&self, grant: GrantId, edit: GrantTamper) {
        assert!(self.store.tamper(grant, &edit), "tamper {edit:?}");
    }
    async fn facts(&self) -> Vec<PolicyAuditFact> {
        self.store.facts()
    }
}

struct MemBudgetEnv {
    store: Arc<MemBudgetStore>,
    ids: SeededIdGen,
}

#[async_trait::async_trait]
impl BudgetContractEnv for MemBudgetEnv {
    fn store(&self) -> Arc<dyn BudgetStore> {
        self.store.clone()
    }
    fn new_id(&self) -> uuid::Uuid {
        self.ids.new_id()
    }
    async fn run(&self) -> RunId {
        let run = RunId::generate(&self.ids);
        self.store.register_run(run);
        run
    }
    async fn attempt(&self, _run: RunId, _attempt: u32) -> TurnId {
        TurnId::generate(&self.ids)
    }
    async fn facts(&self) -> Vec<PolicyAuditFact> {
        self.store.facts()
    }
}

struct MemVersionEnv {
    key: Arc<FakeControlMacKey>,
    store: Arc<MemPolicyVersionStore>,
    ids: Arc<SeededIdGen>,
}

impl MemVersionEnv {
    fn new() -> Self {
        let key = key();
        let ids = Arc::new(SeededIdGen::new(9));
        MemVersionEnv {
            store: Arc::new(MemPolicyVersionStore::new(key.clone(), ids.clone())),
            key,
            ids,
        }
    }
}

#[async_trait::async_trait]
impl PolicyVersionContractEnv for MemVersionEnv {
    fn store(&self) -> Arc<dyn PolicyVersionStore> {
        self.store.clone()
    }
    fn set_sealed(&self, sealed: bool) {
        self.key.set_sealed(sealed);
    }
    async fn actor(&self) -> ActorId {
        ActorId::generate(self.ids.as_ref())
    }
    async fn tamper(&self, id: PolicyVersionId, edit: PolicyVersionTamper) {
        assert!(self.store.tamper(id, &edit), "tamper {edit:?}");
    }
    async fn facts(&self) -> Vec<PolicyAuditFact> {
        self.store.facts()
    }
}

crate::assert_grant_store_contract!(async { Some(MemGrantEnv::new()) });

crate::assert_budget_store_contract!(async {
    Some(MemBudgetEnv {
        store: Arc::new(MemBudgetStore::new()),
        ids: SeededIdGen::new(8),
    })
});

crate::assert_policy_version_store_contract!(async { Some(MemVersionEnv::new()) });

/// A `None` environment skips the case (the integration database is not configured).
#[test]
fn none_environment_skips_the_case() {
    super::run_grant_case(
        super::default_runner,
        async { None::<MemGrantEnv> },
        |_env| -> super::CaseFuture<'_> { panic!("a skipped case must not run") },
    );
}

#[test]
fn block_on_waits_for_a_wake_from_another_thread() {
    let (tx, rx) = futures::channel::oneshot::channel::<u32>();
    let t = std::thread::spawn(move || {
        let _ = tx.send(41);
    });
    let got = super::block_on(async move { rx.await.unwrap_or(0) + 1 });
    t.join().unwrap();
    assert_eq!(got, 42);
}
