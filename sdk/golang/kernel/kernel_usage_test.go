package kernel

import (
	"context"
	"encoding/json"
	"strings"
	"sync"
	"testing"
)

const (
	usageLineID = "line_2000-01-01T00:00:00.000Z_ab"
	usageA      = `{"memo":"","qty":2,"details":{"channel":"web","ref":"r1"},"lines":{"line_2000-01-01T00:00:00.000Z_ab":{"name":"tea","note":"","count":3,"price":1.5,"tag":null}}}`
	usageB      = `{"memo":"from b","qty":2,"details":{"channel":"shop","ref":"r1"},"lines":{"line_2000-01-01T00:00:00.000Z_ab":{"name":"tea","note":"hot","count":4,"price":1.5,"tag":null}}}`
	usageFields = `"fields":{"memo":{"kind":"owned_by","system":"sys_a"},"details.channel":{"kind":"owned_by","system":"sys_b"},"lines.line_2000-01-01T00:00:00\\.000Z_ab.note":{"kind":"owned_by","system":"sys_a"}}`
	usagePolicy = `{` + usageFields + `,"default":{"kind":"owned_by","system":"sys_a"}}`
)

type usageResult struct {
	value, conflicts string
}

func resolveFromEmpty(k *Kernel, a, b, policy string) (usageResult, error) {
	ctx := context.Background()
	log, err := k.ThreeWayDiff(ctx, []byte(`{}`), []byte(a), []byte(b))
	if err != nil {
		return usageResult{}, err
	}
	out, err := k.Resolve(ctx, []byte(`{}`), log, []byte(policy), []byte(testMergeCtx))
	if err != nil {
		return usageResult{}, err
	}
	var res struct{ Value, Conflicts json.RawMessage }
	err = json.Unmarshal(out, &res)
	return usageResult{string(res.Value), string(res.Conflicts)}, err
}

func decideFromEmpty(k *Kernel, a, b, policy string) (usageResult, error) {
	items := `[{"canonical_id":"r","agreed":{},"base_a":{},"a":` + a + `,"base_b":{},"b":` + b + `}]`
	out, err := k.DecideBatch(context.Background(), []byte(items), []byte(policy), []byte(testMergeCtx))
	if err != nil {
		return usageResult{}, err
	}
	var res []struct {
		AgreedNew json.RawMessage `json:"agreed_new"`
		Conflicts json.RawMessage `json:"conflicts"`
	}
	if err := json.Unmarshal(out, &res); err != nil {
		return usageResult{}, err
	}
	return usageResult{string(res[0].AgreedNew), string(res[0].Conflicts)}, nil
}

func changes(t *testing.T, k *Kernel, ancestor, a, b string) map[string]string {
	t.Helper()
	out, err := k.ThreeWayDiff(context.Background(), []byte(ancestor), []byte(a), []byte(b))
	if err != nil {
		t.Fatal(err)
	}
	var log struct {
		Changes []struct {
			Path     string          `json:"path"`
			NewFromA json.RawMessage `json:"new_from_a"`
		} `json:"changes"`
	}
	if err := json.Unmarshal(out, &log); err != nil {
		t.Fatal(err)
	}
	paths := map[string]string{}
	for _, c := range log.Changes {
		paths[c.Path] = string(c.NewFromA)
	}
	if len(paths) != len(log.Changes) {
		t.Fatalf("repeated change path: %s", out)
	}
	return paths
}

func TestEmptyAncestorReportsOneChangePerTopLevelKey(t *testing.T) {
	k, _ := newKernel(t)
	got := changes(t, k, `{}`, usageA, usageB)
	if len(got) != 4 {
		t.Fatalf("want 4 changes, got %v", got)
	}
	for _, path := range []string{"memo", "qty", "details", "lines"} {
		if _, ok := got[path]; !ok {
			t.Errorf("no change at %q: %v", path, got)
		}
	}
	if !strings.Contains(got["lines"], usageLineID) {
		t.Errorf("want the whole line map at lines, got %s", got["lines"])
	}
}

func TestDottedMapKeyIsEscapedInChangePath(t *testing.T) {
	k, _ := newKernel(t)
	got := changes(t, k, usageA, usageA, usageB)
	want := `lines.line_2000-01-01T00:00:00\.000Z_ab.count`
	if _, ok := got[want]; !ok {
		t.Errorf("no change at %s: %v", want, got)
	}
}

func TestResolveAndDecideBatchAgreeFromEmptyAncestor(t *testing.T) {
	k, _ := newKernel(t)
	for _, tc := range []struct {
		name, a, b, policy string
		clean              bool
	}{
		{"default owner", usageA, usageB, usagePolicy, true},
		{"sides swapped", usageB, usageA, usagePolicy, true},
		{"no default", usageA, usageB, `{` + usageFields + `}`, false},
	} {
		resolved, err := resolveFromEmpty(k, tc.a, tc.b, tc.policy)
		if err != nil {
			t.Fatal(err)
		}
		decided, err := decideFromEmpty(k, tc.a, tc.b, tc.policy)
		if err != nil {
			t.Fatal(err)
		}
		if resolved.conflicts != decided.conflicts {
			t.Errorf("%s: conflicts differ\n%s\n%s", tc.name, resolved.conflicts, decided.conflicts)
		}
		if tc.clean {
			if resolved.conflicts != `[]` {
				t.Errorf("%s: want conflicts [], got %s", tc.name, resolved.conflicts)
			}
			if resolved.value != decided.value {
				t.Errorf("%s: values differ\n%s\n%s", tc.name, resolved.value, decided.value)
			}
		} else if resolved.conflicts == `[]` || decided.value != "" {
			t.Errorf("%s: want conflicts and no agreed_new, got %s and %s", tc.name, resolved.conflicts, decided.value)
		}
	}
}

func TestOwnerEmptyStringWins(t *testing.T) {
	k, ctx := newKernel(t)
	res, err := resolveFromEmpty(k, usageA, usageB, usagePolicy)
	if err != nil {
		t.Fatal(err)
	}
	var value map[string]any
	if err := json.Unmarshal([]byte(res.value), &value); err != nil {
		t.Fatal(err)
	}
	if value["memo"] != "" {
		t.Errorf("top-level memo: want empty string, got %s", res.value)
	}
	ancestor := strings.Replace(usageA, `"note":""`, `"note":"old"`, 1)
	log, err := k.ThreeWayDiff(ctx, []byte(ancestor), []byte(usageA), []byte(usageB))
	if err != nil {
		t.Fatal(err)
	}
	out, err := k.Resolve(ctx, []byte(ancestor), log, []byte(usagePolicy), []byte(testMergeCtx))
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(string(out), `"note":""`) {
		t.Errorf("line note: want empty string, got %s", out)
	}
}

func TestEditByNonOwnerLosesAndIsReported(t *testing.T) {
	k, ctx := newKernel(t)
	const held, edit = `{"memo":"old"}`, `{"memo":"edit"}`
	items := `[{"canonical_id":"r","agreed":` + held + `,"base_a":` + held + `,"a":` + held + `,"base_b":` + held + `,"b":` + edit + `}]`
	out, err := k.DecideBatch(ctx, []byte(items), []byte(usagePolicy), []byte(testMergeCtx))
	if err != nil {
		t.Fatal(err)
	}
	var res []struct {
		Changelog struct {
			Changes json.RawMessage `json:"changes"`
		} `json:"changelog"`
		Resolved  json.RawMessage `json:"resolved"`
		Conflicts json.RawMessage `json:"conflicts"`
		PushA     json.RawMessage `json:"push_a"`
		PushB     json.RawMessage `json:"push_b"`
	}
	if err := json.Unmarshal(out, &res); err != nil {
		t.Fatal(err)
	}
	for name, pair := range map[string][2]string{
		"changelog": {string(res[0].Changelog.Changes), `[{"path":"memo","old_value":"old","new_from_b":"edit","source":"b"}]`},
		"resolved":  {string(res[0].Resolved), `[{"path":"memo","value":"old"}]`},
		"conflicts": {string(res[0].Conflicts), `[]`},
		"push_a":    {string(res[0].PushA), ``},
		"push_b":    {string(res[0].PushB), `[{"path":"memo","value":"old"}]`},
	} {
		if pair[0] != pair[1] {
			t.Errorf("%s: want %s, got %s", name, pair[1], pair[0])
		}
	}
}

func TestPathWithoutPolicyIsConflict(t *testing.T) {
	k, _ := newKernel(t)
	res, err := resolveFromEmpty(k, `{"extra":1}`, `{}`, `{`+usageFields+`}`)
	if err != nil {
		t.Fatal(err)
	}
	var conflicts []struct{ Path, Reason string }
	if err := json.Unmarshal([]byte(res.conflicts), &conflicts); err != nil {
		t.Fatal(err)
	}
	if len(conflicts) != 1 || conflicts[0].Path != "extra" || conflicts[0].Reason != "no policy declared for path 'extra'" {
		t.Errorf("got %s", res.conflicts)
	}
}

func TestPooledKernelsMatchSingleGoroutine(t *testing.T) {
	pool := make(chan *Kernel, 4)
	for range cap(pool) {
		k, _ := newKernel(t)
		pool <- k
	}
	inputs := [][2]string{{usageA, usageB}, {usageB, usageA}, {usageA, `{}`}, {`{}`, usageB}}
	want := make([]usageResult, len(inputs))
	single, _ := newKernel(t)
	for i, in := range inputs {
		var err error
		if want[i], err = decideFromEmpty(single, in[0], in[1], usagePolicy); err != nil {
			t.Fatal(err)
		}
	}
	var wg sync.WaitGroup
	for g := range 16 {
		wg.Go(func() {
			for i, in := range inputs {
				k := <-pool
				got, err := decideFromEmpty(k, in[0], in[1], usagePolicy)
				pool <- k
				if err != nil || got != want[i] {
					t.Errorf("goroutine %d input %d: %v\n got %v\n want %v", g, i, err, got, want[i])
				}
			}
		})
	}
	wg.Wait()
}
