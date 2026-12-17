package kernel

import (
	"context"
	"encoding/json"
	"os"
	"path/filepath"
	"testing"
)

// Plan § 4.3: decide-batch vectors pass in Go.
func TestDecideBatchVectors(t *testing.T) {
	raw, err := os.ReadFile(filepath.Join("..", "..", "..", "spec", "vectors", "decide-batch-vectors.json"))
	if err != nil {
		t.Fatal(err)
	}
	var doc struct {
		DecideBatch []struct {
			Name      string `json:"name"`
			Items     string `json:"items"`
			PolicyDoc string `json:"policyDoc"`
			Ctx       string `json:"ctx"`
			Expected  string `json:"expected"`
			IsErr     bool   `json:"isErr"`
		} `json:"decideBatch"`
	}
	if err := json.Unmarshal(raw, &doc); err != nil {
		t.Fatal(err)
	}
	if len(doc.DecideBatch) < 5 {
		t.Fatalf("expected >= 5 decide-batch vectors, got %d", len(doc.DecideBatch))
	}
	ctx := context.Background()
	k, err := New(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer k.Close(ctx)
	for _, v := range doc.DecideBatch {
		got, err := k.DecideBatch(ctx, []byte(v.Items), []byte(v.PolicyDoc), []byte(v.Ctx))
		if v.IsErr {
			if err == nil {
				t.Errorf("%s: expected error, got %s", v.Name, got)
			}
			continue
		}
		if err != nil {
			t.Errorf("%s: %v", v.Name, err)
			continue
		}
		if string(got) != v.Expected {
			t.Errorf("%s:\n got  %s\n want %s", v.Name, got, v.Expected)
		}
	}
}
