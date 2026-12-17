//! Plan § 1.9: exact comparison — absent vs null, and decimals.

use diff_fusion::domain::compare::compare_json;
use serde_json::{Value, json};

fn parse(s: &str) -> Value {
    serde_json::from_str(s).unwrap()
}

#[test]
fn absent_vs_null_is_a_change() {
    assert_eq!(compare_json(&json!({}), &json!({"x": null})).len(), 1);
    assert_eq!(compare_json(&json!({"a": {}}), &json!({"a": {"x": null}})).len(), 1);
}

#[test]
fn point_one_plus_point_two_vs_point_three_is_a_change() {
    assert_eq!(compare_json(&json!(0.1 + 0.2), &json!(0.3)).len(), 1);
    assert_eq!(compare_json(&parse("0.30000000000000004"), &parse("0.3")).len(), 1);
}

#[test]
fn five_vs_five_point_zero_is_not_a_change() {
    assert!(compare_json(&parse("5"), &parse("5.0")).is_empty());
    assert!(compare_json(&parse(r#"{"q":[5]}"#), &parse(r#"{"q":[5.0]}"#)).is_empty());
}
