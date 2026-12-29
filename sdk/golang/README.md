# diff-fusion/go

Go delivery of the diff-fusion Rust kernel: a `wasm32-wasip1` artifact
run by [wazero](https://wazero.io) (pure Go, zero cgo).

## Install

    go get github.com/zdirnecamlcs96/diff-fusion/sdk/golang/kernel@v0.3.0

## Use

    import "github.com/zdirnecamlcs96/diff-fusion/sdk/golang/kernel"

    k, err := kernel.New(ctx)
    defer k.Close(ctx)
    cif, err := k.TransformToCIF(ctx, source, schema, formatID)      // step 1: ingest -> CIF
    changelog, err := k.ThreeWayDiff(ctx, ancestor, a, b)            // step 2: detect changes
    merged, err := k.Resolve(ctx, ancestor, changelog, policyDoc, mergeCtx) // step 3: resolve -> {"value":...,"conflicts":[...]}
    out, err := k.TransformFromCIF(ctx, mergedValue, schema, formatID) // step 4: emit CIF -> source ("value" from step 3)

The four-step pipeline is `TransformToCIF` -> `ThreeWayDiff` -> `Resolve` ->
`TransformFromCIF`, plus `Close`. Wire contract (wire shapes, policy config,
merge outcome) is pinned by `../../spec/schema/`; conformance by
`../../spec/vectors/` — the Rust generator is the sole producer.

`IdempotencyKeyHex(ctx, canonicalID, targetSystem, operation, expectVersion,
payload)` returns the hex idempotency key of one push; a nil `expectVersion`
means the push carries no expected version.

A `Kernel` is safe to share between goroutines; calls run one at a time. Create one `Kernel` per worker for parallel work.

## Policies and first sync

A key of `fields` in the policy document may be a wildcard entry: `supplier.*` applies to `supplier` and to every path inside it. A `set_by_key` array reports a missing or duplicate row identity as a conflict, and with `"on_both_changed": "Union"` merges a row that both sides changed field by field.

When an entity has no stored state, pass side A's document as the ancestor and set `"first_sync": true` in the `ctx` JSON. Side A's document is the baseline, so values that differ on B are read as B's changes and the policies decide them. Rows that only one side holds are kept (with the default `on_added_in_a` / `on_added_in_b` of `Include`). Without the flag, a row that only A holds reads as removed by B.

The `push_a` / `push_b` of `DecideBatch` do not list a `null` write for a field that side does not hold.

## Errors

A failure the kernel reports for an input it rejected is a `*kernel.Error`: `Op` is the kernel function, `Message` (also what `Error()` returns) is the kernel's message, unchanged. Retrying the same input fails the same way. Host and runtime failures (trap, memory, closed kernel) are not of this type. There are no error codes, so kinds of rejection differ only by message. A `DecideBatch` record's own `error` stays in the result JSON.

```go
var rejected *kernel.Error
if errors.As(err, &rejected) {
	return fmt.Errorf("input rejected by %s: %w", rejected.Op, err)
}
```

## Retry after a partial push

`ThreeWayDiff` uses one ancestor for both sides and is correct only when every push of a cycle landed before the ancestor is replaced. With `additive` or `append` fields, a retry after one push failed either applies the change of the side that missed the push twice, if it had one (ancestor kept), or loses the other side's change (ancestor replaced). `ThreeWayDiffSplit` and `DecideBatch` take one base per side and merge each change once, provided each base is what that side held at the end of that cycle. If the push to A landed and the push to B did not, `merged` is the new agreed value and A's base, and B's base is what B held in that cycle:

```go
changelog, err := k.ThreeWayDiffSplit(ctx, merged, merged, aNow, bThen, bNow)
result, err := k.Resolve(ctx, merged, changelog, policyDoc, mergeCtx)
```

A push that timed out may have landed. Find that out before the retry, for example with the idempotency key of the push (`IdempotencyKeyHex`) when the target system stores it. When the push landed, B's base is `merged` too; with `bThen` as the base, an `additive` change that came from A is applied twice.

## Regenerate the artifact

From the repo root (rustup-managed cargo, `wasm32-wasip1` target installed):

    ./scripts/build-wasm-wasip1.sh
    cd sdk/golang && go test ./...

The orchestrator/adapter layers are deliberately not here — app-layer code
is native per host (see ROADMAP "Architecture"). This package is kernel
delivery only.

## SchemaFromStruct

`kernel.SchemaFromStruct` derives the CIF schema JSON that `TransformToCIF`
expects from your system's own native struct — the one you already
`json.Marshal`/`Unmarshal` — instead of hand-writing schema.json:

    type HubspotContact struct {
        Properties struct {
            Email string `json:"email" cif:"email,required"`
            Phone string `json:"phone" cif:"phone"`
        } `json:"properties"`          // no cif tag: transparent
        HsScore int `json:"hs_score"`  // no cif tag: local-only, skipped
    }

    schema, err := kernel.SchemaFromStruct(new(HubspotContact), "hubspot")
    out, err := k.TransformToCIF(ctx, source, schema, "hubspot")

`format` (here `"hubspot"`) is the `format_id` key `TransformToCIF`/
`TransformFromCIF` select by; it can't be empty or `"cif"` (reserved).

Each field's source path comes from its `json` tag name (or the exact Go
field name if there's no `json` tag — no case folding); `json:"-"` skips the
field entirely. A literal `.` or `\` in that key is escaped the same way
`core/src/domain/json_path.rs` does, so it survives as part of the key.

`cif:"<field>[,required]"` puts the field in the CIF document as
`<field>`; `cif:"-"` skips it. A struct/`*struct` field with **no** `cif`
tag is transparent: it isn't a CIF node itself, but its own fields are
walked as if declared on the parent, with source paths prefixed by its own
key (`properties.email` above) — that's how one native struct maps its
whole shape without repeating `cif:"-"` everywhere. A scalar or slice field
with no `cif` tag is simply local-only and skipped (`hs_score` above).

What it emits (pretty-printed here for readability; the real call produces
compact JSON) for the struct above:

    {
      "cif_schema": {
        "email": { "type": "string", "required": true },
        "phone": { "type": "string" }
      },
      "transformations": {
        "hubspot": {
          "email": { "source_path": "properties.email", "type": "string" },
          "phone": { "source_path": "properties.phone", "type": "string" }
        }
      }
    }

- Nested objects must be a `cif`-tagged struct with `cif`-tagged fields of
  its own — map fields are rejected, and a struct with zero `cif`-tagged
  fields is rejected (an opaque `{"type":"object"}` with no declared schema
  isn't allowed).
- Slice/array elements must be primitive scalars or `cif`-tagged structs; a
  slice with no `cif` tag is skipped (an array can't be flattened).
- Time fields must be declared as `string` holding a UTC RFC 3339 timestamp;
  `time.Time` fields are rejected.
- `any`/interface fields are rejected — declare a concrete schema type.
- Types implementing `json.Marshaler` are rejected — reflection can't see
  their custom JSON shape; declare the field with the marshaled type instead
  (e.g. `string`). Or assert the wire shape explicitly with a cif tag type
  override, `cif:"<field>,string|number|boolean"` (e.g.
  `cif:"amount,number"`) — this is the route for decimal/money types and
  `time.Time` fields that marshal to a scalar: it skips reflection's kind
  inspection entirely and trusts the caller's assertion.
- Duplicate `cif` field names within the same CIF scope are rejected,
  including two different native fields landing on the same name via
  transparency.
- Embedded structs without a `json` tag are promoted like `encoding/json`
  does: their fields are walked with no extra path segment.
