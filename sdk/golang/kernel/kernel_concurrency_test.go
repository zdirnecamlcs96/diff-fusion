package kernel

import (
	"context"
	"fmt"
	"sync"
	"testing"
)

const testMergeCtx = `{"system_a":"sys_a","system_b":"sys_b"}`

func TestNewConcurrent(t *testing.T) {
	ctx := context.Background()
	var wg sync.WaitGroup
	for range 8 {
		wg.Go(func() {
			k, err := New(ctx)
			if err != nil {
				t.Error(err)
				return
			}
			defer k.Close(ctx)
			if _, err := k.ThreeWayDiff(ctx, []byte(`{}`), []byte(`{"qty":1}`), []byte(`{}`)); err != nil {
				t.Error(err)
			}
		})
	}
	wg.Wait()
}

func concurrencyInputs(i int) (ancestor, a, b []byte) {
	return []byte(`{"qty":1,"note":"n"}`),
		[]byte(fmt.Sprintf(`{"qty":%d,"note":"n"}`, i+2)),
		[]byte(fmt.Sprintf(`{"qty":1,"note":"b%d"}`, i))
}

func assertConcurrentCallsMatchSingle(t *testing.T, kernelFor func() *Kernel) {
	t.Helper()
	const goroutines, calls = 16, 200
	single, ctx := newKernel(t)
	want := make([]string, goroutines*calls)
	for i := range want {
		ancestor, a, b := concurrencyInputs(i)
		out, err := single.ThreeWayDiff(ctx, ancestor, a, b)
		if err != nil {
			t.Fatal(err)
		}
		want[i] = string(out)
	}
	var wg sync.WaitGroup
	for g := range goroutines {
		k := kernelFor()
		wg.Go(func() {
			for i := g * calls; i < (g+1)*calls; i++ {
				ancestor, a, b := concurrencyInputs(i)
				out, err := k.ThreeWayDiff(ctx, ancestor, a, b)
				if err != nil {
					t.Errorf("input %d: %v", i, err)
					return
				}
				if string(out) != want[i] {
					t.Errorf("input %d: got %s want %s", i, out, want[i])
					return
				}
			}
		})
	}
	wg.Wait()
}

func TestSharedKernelConcurrentCalls(t *testing.T) {
	shared, _ := newKernel(t)
	assertConcurrentCallsMatchSingle(t, func() *Kernel { return shared })
}

func TestKernelPerGoroutineConcurrentCalls(t *testing.T) {
	assertConcurrentCallsMatchSingle(t, func() *Kernel {
		k, _ := newKernel(t)
		return k
	})
}
