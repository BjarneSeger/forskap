package example

import (
	"encoding/json"
	"testing"

	forskap "github.com/BjarneSeger/forskap/sdk/go"
)

func TestBacklog(t *testing.T) {
	p := New(nil)
	desc, err := p.Dispatch([]byte(`{"protocol":"v0","operation":"describe"}`))
	if err != nil {
		t.Fatal(err)
	}
	m := desc.(forskap.Manifest)
	if len(m.Credentials) != 0 || len(m.Origins) != 0 || m.Commands[2].Result["points"] != "int64" {
		t.Fatal(m)
	}
	fetched, err := p.Dispatch([]byte(`{"protocol":"v0","operation":"fetch","handler":"items","input":{}}`))
	if err != nil {
		t.Fatal(err)
	}
	rows := fetched.(forskap.FetchResult[data]).Resources
	request, err := json.Marshal(map[string]any{
		"protocol": "v0", "operation": "query", "handler": "stats", "input": map[string]any{"data": rows},
	})
	if err != nil {
		t.Fatal(err)
	}
	if got, err := p.Dispatch(request); err != nil || got != (totals{Count: 5, Points: 19}) {
		t.Fatal(got, err)
	}
}
