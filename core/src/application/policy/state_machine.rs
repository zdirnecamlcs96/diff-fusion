//! `StateMachine` — enum fields with declared allowed transitions.
//!
//! For a field like `status` with values `draft | open | closed | cancelled`,
//! the policy rejects transitions not listed in its `allowed` set. This
//! prevents corrupt merges like "closed → draft" from silently taking
//! effect.
//!
//! A merge sees only where a side started and where it ended. A side that
//! made two allowed moves between two syncs (`draft → open → closed`) shows
//! up as `draft → closed`, which is rejected unless that pair is declared
//! too. Declare every start/end pair one sync may observe.
//!
//! When both sides move along different branches, the policy escalates —
//! picking a winner would require business judgement the policy doesn't have.

use super::{MergeContext, MergeOutcome, MergePolicy};
use crate::domain::diff::{ChangeSource, FieldChange};
use serde_json::Value;

/// One allowed `from -> to` transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateTransition {
    pub from: String,
    pub to: String,
}

impl StateTransition {
    pub fn new(from: impl Into<String>, to: impl Into<String>) -> Self {
        Self {
            from: from.into(),
            to: to.into(),
        }
    }
}

/// A state machine with a set of allowed transitions.
///
/// All string-valued states that do not appear in any transition are treated
/// as unreachable — a move *to* an unknown state is rejected.
#[derive(Debug, Clone)]
pub struct StateMachine {
    allowed: Vec<StateTransition>,
}

impl StateMachine {
    pub fn new(allowed: impl IntoIterator<Item = StateTransition>) -> Self {
        Self {
            allowed: allowed.into_iter().collect(),
        }
    }

    fn is_allowed(&self, from: &str, to: &str) -> bool {
        from == to || self.allowed.iter().any(|t| t.from == from && t.to == to)
    }
}

impl MergePolicy for StateMachine {
    fn name(&self) -> &'static str {
        "state_machine"
    }

    fn merge(&self, change: &FieldChange, _ctx: &MergeContext) -> MergeOutcome {
        let Some(anc) = change.old_value.as_str() else {
            return non_string("ancestor");
        };
        let new_a = match side_str(change.new_from_a.as_ref(), "a") {
            Ok(v) => v,
            Err(o) => return o,
        };
        let new_b = match side_str(change.new_from_b.as_ref(), "b") {
            Ok(v) => v,
            Err(o) => return o,
        };

        // A transition is checked from the side's own base. When
        // that base differs from agreed, the result must ALSO be reachable
        // from agreed (or equal it), so a stale side cannot move agreed
        // backwards. With base == agreed this is exactly the classic check.
        let Some(base_a) = change.base_a().as_str() else {
            return non_string("base_a");
        };
        let Some(base_b) = change.base_b().as_str() else {
            return non_string("base_b");
        };

        let resolve_to = |from: &str, to: &str, suffix: &str| -> MergeOutcome {
            if !self.is_allowed(from, to) {
                return MergeOutcome::Conflict {
                    reason: format!("illegal transition '{from}' -> '{to}'{suffix}"),
                };
            }
            if from != anc && to != anc && !self.is_allowed(anc, to) {
                return MergeOutcome::Conflict {
                    reason: format!("illegal transition '{anc}' -> '{to}' from agreed{suffix}"),
                };
            }
            MergeOutcome::Resolved(Value::String(to.into()))
        };

        match change.source {
            ChangeSource::A => {
                resolve_to(base_a, new_a.expect("source=A implies new_from_a is Some"), "")
            }
            ChangeSource::B => {
                resolve_to(base_b, new_b.expect("source=B implies new_from_b is Some"), "")
            }
            ChangeSource::Both => {
                let a = new_a.expect("source=Both implies new_from_a is Some");
                let b = new_b.expect("source=Both implies new_from_b is Some");
                if a == b {
                    match resolve_to(base_a, a, " (both sides)") {
                        MergeOutcome::Resolved(_) => resolve_to(base_b, b, " (both sides)"),
                        conflict => conflict,
                    }
                } else {
                    MergeOutcome::Conflict {
                        reason: format!(
                            "divergent state transitions: '{anc}' -> '{a}' (A) vs '{anc}' -> '{b}' (B)"
                        ),
                    }
                }
            }
        }
    }
}

fn side_str<'a>(side: Option<&'a Value>, label: &str) -> Result<Option<&'a str>, MergeOutcome> {
    match side {
        Some(v) => v.as_str().map(Some).ok_or_else(|| non_string(label)),
        None => Ok(None),
    }
}

fn non_string(side: &str) -> MergeOutcome {
    MergeOutcome::Conflict {
        reason: format!("state_machine requires string values ({side} is not a string)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::diff::three_way_diff_split;
    use crate::domain::diff::three_way_diff;
    use serde_json::json;

    fn po_states() -> StateMachine {
        StateMachine::new([
            StateTransition::new("draft", "open"),
            StateTransition::new("open", "closed"),
            StateTransition::new("open", "cancelled"),
        ])
    }

    fn ctx() -> MergeContext {
        MergeContext::new("a", "b")
    }

    #[test]
    fn legal_transition_is_accepted() {
        let anc = json!({"status": "draft"});
        let a = json!({"status": "open"});
        let b = json!({"status": "draft"});
        let log = three_way_diff(&anc, &a, &b);

        let out = po_states().merge(&log.changes[0], &ctx());
        assert_eq!(out, MergeOutcome::Resolved(json!("open")));
    }

    #[test]
    fn illegal_transition_is_rejected() {
        // closed -> draft is not allowed.
        let anc = json!({"status": "closed"});
        let a = json!({"status": "draft"});
        let b = json!({"status": "closed"});
        let log = three_way_diff(&anc, &a, &b);

        let out = po_states().merge(&log.changes[0], &ctx());
        match out {
            MergeOutcome::Conflict { reason } => assert!(reason.contains("illegal transition")),
            _ => panic!("expected conflict"),
        }
    }

    #[test]
    fn both_agree_on_legal_transition() {
        let anc = json!({"status": "open"});
        let a = json!({"status": "closed"});
        let b = json!({"status": "closed"});
        let log = three_way_diff(&anc, &a, &b);

        let out = po_states().merge(&log.changes[0], &ctx());
        assert_eq!(out, MergeOutcome::Resolved(json!("closed")));
    }

    #[test]
    fn diverging_transitions_escalate() {
        let anc = json!({"status": "open"});
        let a = json!({"status": "closed"});
        let b = json!({"status": "cancelled"});
        let log = three_way_diff(&anc, &a, &b);

        let out = po_states().merge(&log.changes[0], &ctx());
        match out {
            MergeOutcome::Conflict { reason } => assert!(reason.contains("divergent")),
            _ => panic!("expected conflict"),
        }
    }


    // --- Transition checked from the side's own base -----------

    #[test]
    fn diverged_base_checks_transition_from_side_base() {
        // B moved open -> approved (legal from its base) and agreed is
        // already approved: the result equals agreed, so it resolves.
        // The classic check (approved -> approved) would have rejected it.
        let sm = StateMachine::new([
            StateTransition::new("open", "approved"),
            StateTransition::new("approved", "shipped"),
        ]);
        let agreed = json!({"s": "approved"});
        let log = three_way_diff_split(
            &agreed, &agreed, &agreed,
            &json!({"s": "open"}), &json!({"s": "approved"}),
        );
        assert_eq!(
            sm.merge(&log.changes[0], &MergeContext::new("a", "b")),
            MergeOutcome::Resolved(json!("approved"))
        );
    }

    #[test]
    fn diverged_base_cannot_move_agreed_backwards() {
        // open -> approved is legal from B's base, but agreed is already
        // shipped; shipped -> approved is not a legal transition.
        let sm = StateMachine::new([
            StateTransition::new("open", "approved"),
            StateTransition::new("approved", "shipped"),
        ]);
        let agreed = json!({"s": "shipped"});
        let log = three_way_diff_split(
            &agreed, &agreed, &agreed,
            &json!({"s": "open"}), &json!({"s": "approved"}),
        );
        assert!(matches!(
            sm.merge(&log.changes[0], &MergeContext::new("a", "b")),
            MergeOutcome::Conflict { .. }
        ));
    }

    #[test]
    fn diverged_base_both_sides_check_each_base() {
        // Both sides land on "shipped". A's move (approved -> shipped) is
        // legal; B's (open -> shipped) is not, so the change conflicts.
        let sm = StateMachine::new([
            StateTransition::new("open", "approved"),
            StateTransition::new("approved", "shipped"),
        ]);
        let agreed = json!({"s": "approved"});
        let log = three_way_diff_split(
            &agreed, &agreed, &json!({"s": "shipped"}),
            &json!({"s": "open"}), &json!({"s": "shipped"}),
        );
        assert!(matches!(
            sm.merge(&log.changes[0], &MergeContext::new("a", "b")),
            MergeOutcome::Conflict { .. }
        ));
    }
}
