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
go get github.com/zdirnecamlcs96/diff-fusion/sdk/golang/kernel@v0.3.0-rc.3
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

## `set_by_key` policy config can't reach `Union`/`PreferA`/`PreferB`

The `set_by_key` policy declaration accepted in the policy document only carries `identity`, `a_anchor`, and `b_anchor`. The Rust policy itself also has an `on_both_changed` setting (`Escalate` / `PreferA` / `PreferB` / `Union`), but the JSON constructor always defaults it to `Escalate` — there's currently no JSON shape that reaches the other three variants. Since Go has no native policy layer to construct the fuller struct directly, a Go caller using `set_by_key` always escalates when both sides change the same matched element. This is current behavior, not a guarantee — an open design question, not yet decided.
{: .warning }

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
