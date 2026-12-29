---
layout: default
title: Go
parent: SDKs
nav_order: 3
---

# Go

Kernel delivery only: a `wasm32-wasip1` build of the Rust kernel, run by [wazero](https://wazero.io) (pure Go, zero cgo).

## Install

```bash
go get github.com/zdirnecamlcs96/diff-fusion/sdk/golang/kernel@v0.4.0
```

```go
import "github.com/zdirnecamlcs96/diff-fusion/sdk/golang/kernel"
```

## Exported functions

On `kernel.Kernel` (`sdk/golang/kernel/kernel.go`):

```go
func New(ctx context.Context) (*Kernel, error)
func (k *Kernel) Close(ctx context.Context) error

func (k *Kernel) ThreeWayDiff(ctx context.Context, ancestor, a, b []byte) ([]byte, error)
func (k *Kernel) ThreeWayDiffSplit(ctx context.Context, agreed, baseA, a, baseB, b []byte) ([]byte, error)
func (k *Kernel) Resolve(ctx context.Context, ancestor, changelog, policyDoc, mergeCtx []byte) ([]byte, error)
func (k *Kernel) DecideBatch(ctx context.Context, items, policyDoc, mergeCtx []byte) ([]byte, error)
func (k *Kernel) TransformToCIF(ctx context.Context, source, schema []byte, formatID string) ([]byte, error)
func (k *Kernel) TransformFromCIF(ctx context.Context, cif, schema []byte, formatID string) ([]byte, error)
func (k *Kernel) IdempotencyKeyHex(ctx context.Context, canonicalID, targetSystem, operation string, expectVersion *string, payload []byte) (string, error)
```

```go
k, err := kernel.New(ctx)
defer k.Close(ctx)
out, err := k.ThreeWayDiff(ctx, ancestor, a, b) // JSON bytes in/out
```

`IdempotencyKeyHex` returns the hex idempotency key of one push; a nil `expectVersion` means the push carries no expected version.

## JSON-bytes-in/out contract

The diff, resolve, decide and transform functions take and return raw JSON bytes — no Go structs cross the boundary. The wire shapes (changelog, policy config, merge outcome) are pinned by the JSON Schemas in `spec/schema/`; conformance is checked against the golden vectors in `spec/vectors/`, generated solely by the Rust examples and compared byte-exact, including error strings.

A key of `fields` in the policy document may be a wildcard entry: `supplier.*` applies to `supplier` and to every path inside it. See [Merge policies]({{ site.baseurl }}/concepts#merge-policies) for the lookup order.

## `set_by_key` policy config

The `set_by_key` policy declaration in the policy document carries the full configuration of the policy. `identity`, `a_anchor` and `b_anchor` are required. `on_added_in_a`, `on_added_in_b`, `on_removed_in_a`, `on_removed_in_b`, `on_both_changed`, `on_both_added`, `field_owner` and `nested` are optional.

`on_both_changed` takes one of these values:

- `Escalate` (default): report a conflict.
- `OwnedByA`: A owns the row, A's row wins.
- `OwnedByB`: B owns the row, B's row wins.
- `Union`: combine the two rows field by field. `field_owner` (`A` by default, or `B`) wins a field that both changed, see [Merge policies]({{ site.baseurl }}/concepts#merge-policies).

`on_both_added` applies to `Union`, when both sides added a row with the same identity and different content:

- `Escalate` (default): report a conflict.
- `Merge`: they are one row, combine them. Use it only when the identity is a business key such as `sku`, not a line number.

An unknown key in a `set_by_key` declaration is an error.

A row without a value for every `identity` field, or two rows with one identity, are a conflict.

## First sync

When an entity has no stored state, pass one side's document (A) as the ancestor and as both bases, and set `"first_sync": true` in the `ctx` JSON. A `set_by_key` array then keeps the rows of both sides (with the default `on_added_in_a` / `on_added_in_b` of `Include`). An empty ancestor `{}` with the flag gives the same rows. Without the flag, a row that only A holds reads as removed by B and is deleted. Do not set the flag once you store an agreed document for the entity. See [Sync state]({{ site.baseurl }}/concepts#sync-state).

## Rejected edits

An edit by a side that does not own the field loses without a conflict. The output of `DecideBatch` still shows it, so a caller can log it:

```json
{
  "changelog": {"changes": [{"path": "memo", "old_value": "old", "new_from_b": "edit", "source": "b"}]},
  "resolved": [{"path": "memo", "value": "old"}],
  "conflicts": [],
  "push_b": [{"path": "memo", "value": "old"}]
}
```

`changelog.changes` holds the value each side wrote (`new_from_a`, `new_from_b`), `resolved` holds the value that won at the same path, and `push_a` / `push_b` hold the write that sets the losing side back. An entry whose side value differs from the `resolved` value is a rejected edit.

`push_a` / `push_b` do not list a `null` write for a field that side does not hold.

## Errors

A failure the kernel reports for an input it rejected is a `*kernel.Error`: `Op` is the kernel function, `Message` (also what `Error()` returns) is the kernel's message, unchanged. Retrying the same input fails the same way. Host and runtime failures (trap, memory, closed kernel) are not of this type. There are no error codes, so kinds of rejection differ only by message. A `DecideBatch` record's own `error` stays in the result JSON.

```go
var rejected *kernel.Error
if errors.As(err, &rejected) {
	return fmt.Errorf("input rejected by %s: %w", rejected.Op, err)
}
```

## Concurrency

A `Kernel` is safe to share between goroutines; calls run one at a time. Create one `Kernel` per worker for parallel work.

## Retry after a partial push

`ThreeWayDiff` uses one ancestor for both sides and is correct only when every push of a cycle landed before the ancestor is replaced. With `additive` or `append` fields, a retry after one push failed either applies the change of the side that missed the push twice, if it had one (ancestor kept), or loses the other side's change (ancestor replaced). `ThreeWayDiffSplit` and `DecideBatch` take one base per side and merge each change once, provided each base is what that side held at the end of that cycle. If the push to A landed and the push to B did not, `merged` is the new agreed value and A's base, and B's base is what B held in that cycle:

```go
changelog, err := k.ThreeWayDiffSplit(ctx, merged, merged, aNow, bThen, bNow)
result, err := k.Resolve(ctx, merged, changelog, policyDoc, mergeCtx)
```

A push that timed out may have landed. Find that out before the retry, for example with the idempotency key of the push (`IdempotencyKeyHex`) when the target system stores it. When the push landed, B's base is `merged` too; with `bThen` as the base, an `additive` change that came from A is applied twice.

## No orchestrator or adapter layer

Unlike the Rust and TypeScript deliveries, Go ships **kernel only**. There is no `SyncEngine`, no `SystemPort`, no ancestor store or escalation queue in this package — the orchestrator/adapter layers are deliberately not here (see the roadmap's architecture notes). If your Go service needs the full reconciliation pipeline, you build that app layer natively in Go and call the kernel functions above from inside it.

## Regenerate the artifact

From the repo root (rustup-managed `cargo`, `wasm32-wasip1` target installed):

```bash
./scripts/build-wasm-wasip1.sh
cd sdk/golang && go test ./...
```
