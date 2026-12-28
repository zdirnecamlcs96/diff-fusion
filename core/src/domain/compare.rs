use crate::domain::json_path::escape_segment;
use serde_json::Value;
use std::collections::BTreeSet;

/// Compare two JSONs recursively. Exact:
/// - a missing key differs from a key set to `null`. Both read as `null`
///   in the output pair, but the path is reported;
/// - numbers are equal only when they have the same value: `5` equals
///   `5.0`, while `0.1 + 0.2` differs from `0.3` (no epsilon). Two decimal
///   texts that parse to the same `f64` still compare equal; send money as
///   decimal strings to keep every digit.
pub fn compare_json(a: &Value, b: &Value) -> Vec<(String, (Value, Value))> {
    let mut diffs = Vec::new();
    recurse_compare("", Some(a), Some(b), &mut diffs);
    diffs
}

/// The writes that bring `current` to `target`: [`compare_json`] without
/// missing-against-`null`. A write of `null` cannot tell "remove" from
/// "set to null".
pub(crate) fn write_list(current: &Value, target: &Value) -> Vec<(String, Value)> {
    compare_json(current, target)
        .into_iter()
        .filter(|(_, (old, new))| !(old.is_null() && new.is_null()))
        .map(|(path, (_, new))| (path, new))
        .collect()
}

/// Deep equality with exact numeric comparison across int/float forms.
pub fn json_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => same_number(x, y),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| json_equal(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| json_equal(v, w)))
        }
        _ => a == b,
    }
}

fn same_number(x: &serde_json::Number, y: &serde_json::Number) -> bool {
    match (x.as_i64(), y.as_i64(), x.as_u64(), y.as_u64()) {
        (Some(p), Some(q), _, _) => p == q,
        (_, _, Some(p), Some(q)) => p == q,
        // Known limit: f64 compare once either side is a float; exact for any
        // value serde parsed, lossy only for integers beyond 2^53 vs floats.
        _ => x.as_f64() == y.as_f64(),
    }
}

/// `None` is a missing key (the explicit "absent" marker).
fn recurse_compare(
    path: &str,
    a: Option<&Value>,
    b: Option<&Value>,
    diffs: &mut Vec<(String, (Value, Value))>,
) {
    let (a, b) = match (a, b) {
        (Some(a), Some(b)) => (a, b),
        // Absent on one side: always a change, even against `null`.
        (a, b) => {
            let leaf = |v: Option<&Value>| v.cloned().unwrap_or(Value::Null);
            diffs.push((path.to_string(), (leaf(a), leaf(b))));
            return;
        }
    };
    if json_equal(a, b) {
        return;
    }

    match (a, b) {
        (Value::Object(map_a), Value::Object(map_b)) => {
            let keys: BTreeSet<_> = map_a.keys().chain(map_b.keys()).collect();
            for key in keys {
                let escaped_key = escape_segment(key);
                let new_path = if path.is_empty() {
                    escaped_key
                } else {
                    format!("{path}.{escaped_key}")
                };
                recurse_compare(&new_path, map_a.get(key), map_b.get(key), diffs);
            }
        }
        _ => {
            diffs.push((path.to_string(), (a.clone(), b.clone())));
        }
    }
}
