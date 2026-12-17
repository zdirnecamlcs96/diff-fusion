//! Plan § 1.7: a shared (non-OwnedBy) field needs Strong conditional writes
//! on both sides, unless the caller opts into best effort.

use diff_fusion::adapters::in_memory_ancestor::InMemoryAncestorStore;
use diff_fusion::adapters::in_memory_escalation::InMemoryEscalationQueue;
use diff_fusion::adapters::test_memory::TestMemoryAdapter;
use diff_fusion::application::orchestrator::{Orchestrator, OrchestratorOptions};
use diff_fusion::application::policy::{Additive, OwnedBy, PolicyMap};
use diff_fusion::ports::system::ConditionalWrites;
use std::sync::Arc;

fn build(
    policies: PolicyMap,
    options: OrchestratorOptions,
) -> Result<
    Orchestrator<TestMemoryAdapter, TestMemoryAdapter>,
    diff_fusion::application::orchestrator::CapabilityError,
> {
    Orchestrator::with_options(
        TestMemoryAdapter::new("sys_a"),
        TestMemoryAdapter::new("sys_b").with_conditional_writes(ConditionalWrites::None),
        Arc::new(InMemoryAncestorStore::new()),
        policies,
        Arc::new(InMemoryEscalationQueue::new()),
        options,
    )
}

#[test]
fn additive_field_with_a_none_side_fails_construction() {
    let err = build(PolicyMap::new().with("qty", Box::new(Additive)), OrchestratorOptions::default())
        .err()
        .expect("construction must fail");
    let msg = err.to_string();
    assert!(msg.contains("qty"), "{msg}");
    assert!(msg.contains("additive"), "{msg}");
    assert!(msg.contains("sys_b"), "{msg}");
    assert!(msg.contains("allow_best_effort_shared_fields"), "{msg}");
}

#[test]
fn additive_field_with_a_none_side_succeeds_with_the_opt_in() {
    let options = OrchestratorOptions { allow_best_effort_shared_fields: true };
    assert!(build(PolicyMap::new().with("qty", Box::new(Additive)), options).is_ok());
}

#[test]
fn owned_by_fields_need_no_conditional_writes() {
    let policies = PolicyMap::new().with("qty", Box::new(OwnedBy::new("sys_a")));
    assert!(build(policies, OrchestratorOptions::default()).is_ok());
}
