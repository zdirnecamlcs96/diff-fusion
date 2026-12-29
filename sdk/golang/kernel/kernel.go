// Package kernel delivers the diff-fusion Rust kernel to Go via a
// wasm32-wasip1 artifact run by wazero (pure Go, zero cgo). The wire
// contract is the repo's spec/schema/; all inputs and outputs are JSON.
// Regenerate the embedded artifact with scripts/build-wasm-wasip1.sh.
package kernel

import (
	"context"
	_ "embed"
	"encoding/json"
	"errors"
	"fmt"
	"sync"

	"github.com/tetratelabs/wazero"
	"github.com/tetratelabs/wazero/api"
	"github.com/tetratelabs/wazero/imports/wasi_snapshot_preview1"
)

//go:embed diff_fusion.wasm
var wasmBytes []byte

// Kernel is one instantiated WASM module. It is safe to share between
// goroutines; calls run one at a time. Create one Kernel per worker for
// parallel work.
// ponytail: single instance, add a pool if contention shows.
type Kernel struct {
	mu      sync.Mutex
	runtime wazero.Runtime
	module  api.Module
	alloc   api.Function
	dealloc api.Function
	fns     map[string]api.Function
}

// API is the Kernel's exported surface, for host apps to mock in tests
// without instantiating the wazero/WASM runtime.
type API interface {
	TransformToCIF(ctx context.Context, source, schema []byte, formatID string) ([]byte, error)
	ThreeWayDiff(ctx context.Context, ancestor, a, b []byte) ([]byte, error)
	Resolve(ctx context.Context, ancestor, changelog, policyDoc, mergeCtx []byte) ([]byte, error)
	TransformFromCIF(ctx context.Context, cif, schema []byte, formatID string) ([]byte, error)
	Close(ctx context.Context) error
}

var _ API = (*Kernel)(nil)

var runtimeMu sync.Mutex

func New(ctx context.Context) (*Kernel, error) {
	runtimeMu.Lock()
	r := wazero.NewRuntime(ctx)
	runtimeMu.Unlock()
	wasi_snapshot_preview1.MustInstantiate(ctx, r)
	mod, err := r.Instantiate(ctx, wasmBytes)
	if err != nil {
		r.Close(ctx)
		return nil, fmt.Errorf("instantiate kernel: %w", err)
	}
	// A wasip1 cdylib is a reactor: run its initializer if present.
	if init := mod.ExportedFunction("_initialize"); init != nil {
		if _, err := init.Call(ctx); err != nil {
			r.Close(ctx)
			return nil, fmt.Errorf("_initialize: %w", err)
		}
	}
	k := &Kernel{runtime: r, module: mod, fns: map[string]api.Function{}}
	k.alloc = mod.ExportedFunction("df_alloc")
	k.dealloc = mod.ExportedFunction("df_dealloc")
	if k.alloc == nil || k.dealloc == nil {
		r.Close(ctx)
		return nil, errors.New("kernel artifact missing df_alloc/df_dealloc")
	}
	for _, name := range []string{
		"df_three_way_diff", "df_merge_field", "df_canonical_json", "df_idempotency_key_hex",
		"df_compare_json", "df_transform_to_cif", "df_merge_batch", "df_fuse",
		"df_transform_from_cif", "df_resolve", "df_three_way_diff_split", "df_decide_batch",
	} {
		fn := mod.ExportedFunction(name)
		if fn == nil {
			r.Close(ctx)
			return nil, fmt.Errorf("kernel artifact missing export %s", name)
		}
		k.fns[name] = fn
	}
	return k, nil
}

func (k *Kernel) Close(ctx context.Context) error {
	k.mu.Lock()
	defer k.mu.Unlock()
	return k.runtime.Close(ctx)
}

// ThreeWayDiff detects field-level changes between ancestor and a/b (step
// 2: detect), returning the changelog Resolve expects.
func (k *Kernel) ThreeWayDiff(ctx context.Context, ancestor, a, b []byte) ([]byte, error) {
	return k.call(ctx, "df_three_way_diff", ancestor, a, b)
}

// ThreeWayDiffSplit is ThreeWayDiff with a separate base per side:
// a side changed a path when it differs from its own base.
// old_value in the changelog is agreed.
func (k *Kernel) ThreeWayDiffSplit(ctx context.Context, agreed, baseA, a, baseB, b []byte) ([]byte, error) {
	return k.call(ctx, "df_three_way_diff_split", agreed, baseA, a, baseB, b)
}

func (k *Kernel) mergeField(ctx context.Context, change, policyRef, mergeCtx []byte) ([]byte, error) {
	return k.call(ctx, "df_merge_field", change, policyRef, mergeCtx)
}

func (k *Kernel) canonicalJSON(ctx context.Context, doc []byte) ([]byte, error) {
	return k.call(ctx, "df_canonical_json", doc)
}

func (k *Kernel) compareJSON(ctx context.Context, a, b []byte) ([]byte, error) {
	return k.call(ctx, "df_compare_json", a, b)
}

func (k *Kernel) TransformToCIF(ctx context.Context, source, schema []byte, formatID string) ([]byte, error) {
	return k.call(ctx, "df_transform_to_cif", source, schema, []byte(formatID))
}

// TransformFromCIF is the reverse of TransformToCIF: it emits only the
// source paths mapped by schema for formatID, leaving unmapped fields
// untouched (step 4: emit).
func (k *Kernel) TransformFromCIF(ctx context.Context, cif, schema []byte, formatID string) ([]byte, error) {
	return k.call(ctx, "df_transform_from_cif", cif, schema, []byte(formatID))
}

// IdempotencyKeyHex mirrors core/src/domain/idempotency.rs. A nil
// expectVersion means the push carries no expected version.
func (k *Kernel) IdempotencyKeyHex(ctx context.Context, canonicalID, targetSystem, operation string, expectVersion *string, payload []byte) (string, error) {
	version, err := json.Marshal(expectVersion)
	if err != nil {
		return "", err
	}
	out, err := k.call(ctx, "df_idempotency_key_hex",
		[]byte(canonicalID), []byte(targetSystem), []byte(operation), version, payload)
	return string(out), err
}

func (k *Kernel) mergeBatch(ctx context.Context, changelog, policyDoc, mergeCtx []byte) ([]byte, error) {
	return k.call(ctx, "df_merge_batch", changelog, policyDoc, mergeCtx)
}

// Resolve takes ThreeWayDiff's changelog and applies policy resolutions
// onto ancestor (step 3), returning {"value":...,"conflicts":[...]}.
func (k *Kernel) Resolve(ctx context.Context, ancestor, changelog, policyDoc, mergeCtx []byte) ([]byte, error) {
	return k.call(ctx, "df_resolve", ancestor, changelog, policyDoc, mergeCtx)
}

// DecideBatch runs split diff + resolve + apply for many records in one
// call. items is a JSON array of {canonical_id, agreed, base_a,
// a, base_b, b}; the result is a positional JSON array where a malformed
// record carries its own "error".
func (k *Kernel) DecideBatch(ctx context.Context, items, policyDoc, mergeCtx []byte) ([]byte, error) {
	return k.call(ctx, "df_decide_batch", items, policyDoc, mergeCtx)
}

func (k *Kernel) fuse(ctx context.Context, ancestor, a, b, policyDoc, mergeCtx []byte) ([]byte, error) {
	return k.call(ctx, "df_fuse", ancestor, a, b, policyDoc, mergeCtx)
}

// envelope is the wasip1 result shape: exactly one of ok/err is set.
type envelope struct {
	Ok  *string `json:"ok"`
	Err *string `json:"err"`
}

// Error is a failure the kernel reported for an input it rejected. Host and
// runtime failures are not of this type.
type Error struct {
	// Op is the kernel function that rejected the input.
	Op string
	// Message is the kernel's message, unchanged.
	Message string
}

func (e *Error) Error() string { return e.Message }

// call writes each arg into guest memory (df_alloc), invokes the export
// with (ptr, len) pairs, reads back the packed (ptr<<32|len) envelope,
// and frees every guest buffer it caused to exist.
func (k *Kernel) call(ctx context.Context, name string, args ...[]byte) ([]byte, error) {
	k.mu.Lock()
	defer k.mu.Unlock()
	type buf struct{ ptr, len uint32 }
	var argBufs []buf
	defer func() {
		for _, b := range argBufs {
			_, _ = k.dealloc.Call(ctx, uint64(b.ptr), uint64(b.len))
		}
	}()
	stack := make([]uint64, 0, len(args)*2)
	for _, a := range args {
		length := uint32(len(a))
		res, err := k.alloc.Call(ctx, uint64(length))
		if err != nil {
			return nil, fmt.Errorf("df_alloc: %w", err)
		}
		ptr := uint32(res[0])
		argBufs = append(argBufs, buf{ptr, length})
		if !k.module.Memory().Write(ptr, a) {
			return nil, errors.New("df_alloc buffer out of range")
		}
		stack = append(stack, uint64(ptr), uint64(length))
	}
	res, err := k.fns[name].Call(ctx, stack...)
	if err != nil {
		return nil, fmt.Errorf("%s: %w", name, err)
	}
	outPtr, outLen := uint32(res[0]>>32), uint32(res[0])
	view, ok := k.module.Memory().Read(outPtr, outLen)
	if !ok {
		_, _ = k.dealloc.Call(ctx, uint64(outPtr), uint64(outLen))
		return nil, errors.New("result buffer out of range")
	}
	raw := make([]byte, len(view)) // copy: view invalidates on next guest call
	copy(raw, view)
	_, _ = k.dealloc.Call(ctx, uint64(outPtr), uint64(outLen))
	var env envelope
	if err := json.Unmarshal(raw, &env); err != nil {
		return nil, fmt.Errorf("bad kernel envelope: %w", err)
	}
	if env.Err != nil {
		return nil, &Error{Op: name, Message: *env.Err}
	}
	if env.Ok == nil {
		return nil, errors.New("kernel envelope has neither ok nor err")
	}
	return []byte(*env.Ok), nil
}
