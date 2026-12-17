# Changelog

## Unreleased (0.2.0)

Breaking release: plan PRs 1–9 (correctness fixes). See
`diff-fusion correctness and batch sync implementation plan.md`.

### Breaking

- **Idempotency key inputs (plan 1.5).** `idempotency_key` /
  `idempotencyKey` now take `(canonical_id, target_system, operation,
  expect_version, payload)`. Every key value changes, and
  `spec/vectors/idempotency-vectors.json` is regenerated.

  *Why:* the old key repeated when a value flipped X → Y → X, so a vendor
  that remembers keys dropped the third write.

  *Migrate:* pass the target adapter's `system_type()` and the version you
  send as `expect_version` (`None` / `undefined` when you send none).
  Keys stored by a vendor before the upgrade will not match new ones; a
  write in flight across the upgrade may be applied once more by vendors
  that dedupe only by key.
