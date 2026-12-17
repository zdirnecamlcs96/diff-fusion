package kernel

import (
	"encoding/json"
	"os"
	"testing"
)

// TestPolicyVectors replays spec/vectors/policy-vectors.json (plan § 1.2):
// split diff, then resolve, each policy against diverged per-side bases.
func TestPolicyVectors(t *testing.T) {
	raw, err := os.ReadFile("../../../spec/vectors/policy-vectors.json")
	if err != nil {
		t.Fatalf("read vectors: %v", err)
	}
	var doc struct {
		Policy []struct {
			Name      string `json:"name"`
			Agreed    string `json:"agreed"`
			BaseA     string `json:"baseA"`
			A         string `json:"a"`
			BaseB     string `json:"baseB"`
			B         string `json:"b"`
			PolicyDoc string `json:"policyDoc"`
			Ctx       string `json:"ctx"`
			Changelog string `json:"changelog"`
			Expected  string `json:"expected"`
			IsErr     bool   `json:"isErr"`
		} `json:"policy"`
	}
	if err := json.Unmarshal(raw, &doc); err != nil {
		t.Fatalf("parse vectors: %v", err)
	}
	if len(doc.Policy) < 10 {
		t.Fatalf("expected at least 10 policy vectors, got %d", len(doc.Policy))
	}

	k, ctx := newKernel(t)
	for _, v := range doc.Policy {
		t.Run(v.Name, func(t *testing.T) {
			if v.IsErr {
				t.Fatalf("policy vectors are all success cases")
			}
			changelog, err := k.ThreeWayDiffSplit(ctx, []byte(v.Agreed), []byte(v.BaseA), []byte(v.A), []byte(v.BaseB), []byte(v.B))
			if err != nil {
				t.Fatalf("split diff: %v", err)
			}
			if string(changelog) != v.Changelog {
				t.Fatalf("changelog\n got %s\nwant %s", changelog, v.Changelog)
			}
			out, err := k.Resolve(ctx, []byte(v.Agreed), changelog, []byte(v.PolicyDoc), []byte(v.Ctx))
			if err != nil {
				t.Fatalf("resolve: %v", err)
			}
			if string(out) != v.Expected {
				t.Errorf("got %s\nwant %s", out, v.Expected)
			}
		})
	}
}
