//! Idempotency keys for pushes to external systems.
//!
//! `idempotency_key(canonical_id, target_system, operation, expect_version,
//! payload)` is a pure function of its inputs — no timestamps, no random IDs. When an adapter retries a push
//! after a transient failure, the external system sees the same key and
//! treats the second attempt as a no-op instead of a duplicate record.
//!
//! This is the specific fix for the legacy NetSuite item-receipt duplication
//! class of bug: duplicate records that appeared when webhooks fired
//! mid-cycle and the push was retried.
//!
//! # Determinism
//!
//! The payload is serialized via `serde_json::to_string`. `serde_json::Map`
//! is `BTreeMap`-backed by default (no `preserve_order` feature enabled), so
//! object keys are always sorted — two semantically-equal `Value`s hash
//! identically.
//!
//! Each field is length-prefixed before hashing so
//! `("a", "bc", ...)` and `("ab", "c", ...)` never collide. The expected
//! version is preceded by a presence byte, so `None` and `Some("")` differ.
//!
//! # Why the target system and expected version are inputs
//!
//! A key built only from `(canonical_id, operation, payload)` repeats when a
//! value flips X -> Y -> X. A vendor that remembers keys then drops the
//! third write as a duplicate. The expected version changes after every
//! write, so each real write gets a fresh key, while a retry of the same
//! write (same version) keeps its key.

use blake3::Hasher;
use serde_json::Value;

/// Compute a 32-byte idempotency key.
///
/// Stable under:
/// - retries (same inputs → same key)
/// - key reordering inside JSON objects (BTreeMap-backed `Map`)
///
/// Sensitive to:
/// - any change in `canonical_id`, `target_system`, `operation`,
///   `expect_version`, or the serialized payload
pub fn idempotency_key(
    canonical_id: &str,
    target_system: &str,
    operation: &str,
    expect_version: Option<&str>,
    payload: &Value,
) -> [u8; 32] {
    let mut hasher = Hasher::new();
    write_field(&mut hasher, canonical_id.as_bytes());
    write_field(&mut hasher, target_system.as_bytes());
    write_field(&mut hasher, operation.as_bytes());
    match expect_version {
        None => {
            hasher.update(&[0]);
        }
        Some(v) => {
            hasher.update(&[1]);
            write_field(&mut hasher, v.as_bytes());
        }
    }
    let payload_str = serde_json::to_string(payload)
        .expect("serde_json::Value always serializes to string");
    write_field(&mut hasher, payload_str.as_bytes());
    *hasher.finalize().as_bytes()
}

/// Hex-encoded form of [`idempotency_key`] — 64 lowercase hex chars.
pub fn idempotency_key_hex(
    canonical_id: &str,
    target_system: &str,
    operation: &str,
    expect_version: Option<&str>,
    payload: &Value,
) -> String {
    hex_lower(&idempotency_key(
        canonical_id,
        target_system,
        operation,
        expect_version,
        payload,
    ))
}

fn write_field(hasher: &mut Hasher, bytes: &[u8]) {
    hasher.update(&(bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    #[test]
    fn deterministic_for_same_inputs() {
        let p = json!({"qty": 5, "sku": "A1"});
        let k1 = idempotency_key("PO-1", "sys_b", "upsert", None, &p);
        let k2 = idempotency_key("PO-1", "sys_b", "upsert", None, &p);
        assert_eq!(k1, k2);
    }

    #[test]
    fn key_order_in_payload_does_not_matter() {
        // BTreeMap-backed Map guarantees serialization reorders keys.
        let p1 = json!({"a": 1, "b": 2});
        let p2 = json!({"b": 2, "a": 1});
        assert_eq!(
            idempotency_key("ID", "sys_b", "upsert", None, &p1),
            idempotency_key("ID", "sys_b", "upsert", None, &p2)
        );
    }

    #[test]
    fn different_canonical_id_changes_key() {
        let p = json!({"x": 1});
        assert_ne!(
            idempotency_key("PO-1", "sys_b", "upsert", None, &p),
            idempotency_key("PO-2", "sys_b", "upsert", None, &p)
        );
    }

    #[test]
    fn different_operation_changes_key() {
        let p = json!({"x": 1});
        assert_ne!(
            idempotency_key("PO-1", "sys_b", "upsert", None, &p),
            idempotency_key("PO-1", "sys_b", "delete", None, &p)
        );
    }

    #[test]
    fn different_payload_changes_key() {
        assert_ne!(
            idempotency_key("PO-1", "sys_b", "upsert", None, &json!({"x": 1})),
            idempotency_key("PO-1", "sys_b", "upsert", None, &json!({"x": 2}))
        );
    }

    #[test]
    fn length_prefix_prevents_boundary_collision() {
        // Without length-prefixing, ("a", "bc", ...) and ("ab", "c", ...)
        // could hash the same if fields were simply concatenated.
        let p = json!(null);
        assert_ne!(
            idempotency_key("a", "sys_b", "bc", None, &p),
            idempotency_key("ab", "sys_b", "c", None, &p)
        );
    }

    #[test]
    fn hex_form_is_64_chars_lowercase() {
        let h = idempotency_key_hex("PO-1", "sys_b", "upsert", None, &json!({}));
        assert_eq!(h.len(), 64);
        assert!(h.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    }

    // Plan § 1.5: a value flipping X -> Y -> X must not reuse the first key,
    // or a vendor that remembers keys drops the legitimate third write.
    #[test]
    fn x_y_x_flip_yields_three_distinct_keys() {
        let x = json!({"status": "open"});
        let y = json!({"status": "closed"});
        let k1 = idempotency_key("PO-1", "sys_b", "upsert", Some("1"), &x);
        let k2 = idempotency_key("PO-1", "sys_b", "upsert", Some("2"), &y);
        let k3 = idempotency_key("PO-1", "sys_b", "upsert", Some("3"), &x);
        assert_ne!(k1, k2);
        assert_ne!(k2, k3);
        assert_ne!(k1, k3);
    }

    #[test]
    fn retry_with_same_version_yields_same_key() {
        let p = json!({"qty": 5});
        assert_eq!(
            idempotency_key("PO-1", "sys_b", "upsert", Some("7"), &p),
            idempotency_key("PO-1", "sys_b", "upsert", Some("7"), &p)
        );
    }

    #[test]
    fn different_target_system_changes_key() {
        let p = json!({"qty": 5});
        assert_ne!(
            idempotency_key("PO-1", "sys_a", "upsert", None, &p),
            idempotency_key("PO-1", "sys_b", "upsert", None, &p)
        );
    }

    #[test]
    fn absent_and_empty_expected_version_differ() {
        let p = json!({});
        assert_ne!(
            idempotency_key("PO-1", "sys_b", "upsert", None, &p),
            idempotency_key("PO-1", "sys_b", "upsert", Some(""), &p)
        );
    }

    proptest! {
        #[test]
        fn same_inputs_same_key(id in "[A-Z0-9-]{1,16}", op in "[a-z]{3,10}", n in prop::num::i64::ANY) {
            let p = json!({"n": n});
            let k1 = idempotency_key(&id, "sys_b", &op, None, &p);
            let k2 = idempotency_key(&id, "sys_b", &op, None, &p);
            prop_assert_eq!(k1, k2);
        }

        #[test]
        fn different_id_or_op_different_key(
            id1 in "[A-Z]{2}",
            id2 in "[A-Z]{2}",
            op in "[a-z]{4}",
        ) {
            prop_assume!(id1 != id2);
            let p = json!({});
            prop_assert_ne!(
                idempotency_key(&id1, "sys_b", &op, None, &p),
                idempotency_key(&id2, "sys_b", &op, None, &p)
            );
        }
    }
}
