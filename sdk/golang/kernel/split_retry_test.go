package kernel

import (
	"context"
	"encoding/json"
	"reflect"
	"testing"
)

func resolveClean(t *testing.T, k *Kernel, ancestor, changelog []byte, policy string) []byte {
	t.Helper()
	out, err := k.Resolve(context.Background(), ancestor, changelog, []byte(policy), []byte(testMergeCtx))
	if err != nil {
		t.Fatal(err)
	}
	var res struct {
		Value     json.RawMessage   `json:"value"`
		Conflicts []json.RawMessage `json:"conflicts"`
	}
	if err := json.Unmarshal(out, &res); err != nil {
		t.Fatal(err)
	}
	if len(res.Conflicts) != 0 {
		t.Fatalf("unexpected conflicts: %s", out)
	}
	return res.Value
}

func assertSameJSON(t *testing.T, got []byte, want string) {
	t.Helper()
	var g, w any
	if err := json.Unmarshal(got, &g); err != nil {
		t.Fatal(err)
	}
	if err := json.Unmarshal([]byte(want), &w); err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(g, w) {
		t.Errorf("got %s want %s", got, want)
	}
}

func TestSplitDiffRetryAfterPartialPushMergesEachChangeOnce(t *testing.T) {
	for _, tc := range []struct {
		name, policy, agreed, a, b, editBBeforeRetry, want string
	}{
		{
			name:   "additive",
			policy: `{"fields":{"qty":{"kind":"additive"}}}`,
			agreed: `{"qty":10}`, a: `{"qty":12}`, b: `{"qty":13}`,
			want: `{"qty":15}`,
		},
		{
			name:   "append",
			policy: `{"fields":{"notes":{"kind":"append"}}}`,
			agreed: `{"notes":["x"]}`, a: `{"notes":["x","a1"]}`, b: `{"notes":["x","b1"]}`,
			want: `{"notes":["x","a1","b1"]}`,
		},
		{
			name:   "additive with edit before retry",
			policy: `{"fields":{"qty":{"kind":"additive"}}}`,
			agreed: `{"qty":10}`, a: `{"qty":12}`, b: `{"qty":13}`,
			editBBeforeRetry: `{"qty":14}`,
			want:             `{"qty":16}`,
		},
	} {
		t.Run(tc.name, func(t *testing.T) {
			k, ctx := newKernel(t)
			agreed, a, b := []byte(tc.agreed), []byte(tc.a), []byte(tc.b)
			baseA, baseB := agreed, agreed
			cycle := func() []byte {
				log, err := k.ThreeWayDiffSplit(ctx, agreed, baseA, a, baseB, b)
				if err != nil {
					t.Fatal(err)
				}
				return resolveClean(t, k, agreed, log, tc.policy)
			}
			merged := cycle()
			agreed, baseA, baseB = merged, a, b
			a, baseA = merged, merged
			if tc.editBBeforeRetry != "" {
				b = []byte(tc.editBBeforeRetry)
			}
			assertSameJSON(t, cycle(), tc.want)
		})
	}
}
