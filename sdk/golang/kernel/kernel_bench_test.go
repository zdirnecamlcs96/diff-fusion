package kernel

import (
	"context"
	"encoding/json"
	"fmt"
	"testing"
)

// Plan § 5.1/5.3 kernel benchmarks: go test -bench . -run '^$' ./kernel
// Records have the same shape as benches/data.rs (top-level ints plus a
// keyed `lines` array); every 10th record is edited on each side.

func benchRecord(i, fields, items int) map[string]any {
	r := map[string]any{"qty": i, "note": "n"}
	if items > 0 {
		lines := make([]any, items)
		for k := range lines {
			lines[k] = map[string]any{"id": fmt.Sprintf("L%d", k), "sku": fmt.Sprintf("s%d", k), "qty": k}
		}
		r["lines"] = lines
	}
	for j := 0; len(r) < fields; j++ {
		r[fmt.Sprintf("f%d", j)] = (i*31 + j) % 1000
	}
	return r
}

func mustJSON(b *testing.B, v any) []byte {
	out, err := json.Marshal(v)
	if err != nil {
		b.Fatal(err)
	}
	return out
}

func benchKernel(b *testing.B) (*Kernel, context.Context) {
	ctx := context.Background()
	k, err := New(ctx)
	if err != nil {
		b.Fatal(err)
	}
	b.Cleanup(func() { k.Close(ctx) })
	return k, ctx
}

func benchSplit(b *testing.B, fields, changed int) {
	k, ctx := benchKernel(b)
	base := benchRecord(1, fields, 0)
	edited := benchRecord(1, fields, 0)
	for j := 0; j < changed; j++ {
		edited[fmt.Sprintf("f%d", j)] = -1
	}
	doc, a := mustJSON(b, base), mustJSON(b, edited)
	b.ResetTimer()
	for b.Loop() {
		if _, err := k.ThreeWayDiffSplit(ctx, doc, doc, a, doc, doc); err != nil {
			b.Fatal(err)
		}
	}
}

func BenchmarkKernelSmall(b *testing.B) { benchSplit(b, 5, 1) }
func BenchmarkKernelWide(b *testing.B)  { benchSplit(b, 500, 10) }

func BenchmarkDecideBatch1000(b *testing.B) {
	k, ctx := benchKernel(b)
	items := make([]any, 1000)
	for i := range items {
		base := benchRecord(i, 50, 20)
		a, bb := benchRecord(i, 50, 20), benchRecord(i, 50, 20)
		if i%10 == 0 {
			a["f0"] = -1
			bb["note"] = fmt.Sprintf("b%d", i)
		}
		items[i] = map[string]any{"canonical_id": fmt.Sprintf("r%d", i), "agreed": base, "base_a": base, "a": a, "base_b": base, "b": bb}
	}
	in := mustJSON(b, items)
	policies := []byte(`{"default":{"kind":"owned_by","system":"sys_a"},"fields":{"qty":{"kind":"additive"},"note":{"kind":"owned_by","system":"sys_b"},"lines":{"kind":"set_by_key","identity":["sku"],"a_anchor":"id","b_anchor":"id"}}}`)
	mctx := []byte(`{"system_a":"sys_a","system_b":"sys_b"}`)
	b.ResetTimer()
	for b.Loop() {
		if _, err := k.DecideBatch(ctx, in, policies, mctx); err != nil {
			b.Fatal(err)
		}
	}
}
