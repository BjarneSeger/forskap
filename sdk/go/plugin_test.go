package forskap

import (
	"bytes"
	"encoding/json"
	"errors"
	"maps"
	"math"
	"net/http"
	"strings"
	"testing"
	"time"
)

type minutes int64

func (minutes) MarshalJSON() ([]byte, error) { return []byte(`"00:00"`), nil }

func TestFields(t *testing.T) {
	type state string
	type row struct {
		ID      uint64        `json:"id"`
		Status  state         `json:"state"`
		Flag    bool          `json:"flag,omitempty"`
		Start   time.Time     `json:"start"`
		Day     Date          `json:"day"`
		Elapsed time.Duration `json:"elapsed"`
		Count   *int64        `json:"count,omitempty"`
		Ratio   float64
		Tags    []string
		Child   struct{ Name string }
		Raw     json.RawMessage
		Text    int      `json:",string"`
		Balance *minutes `json:"balance"`
		Hidden  string   `json:"-"`
		private string
	}
	if raw, err := json.Marshal(row{private: "ignored"}); err != nil || bytes.Contains(raw, []byte("ignored")) {
		t.Fatalf("private field in JSON: %s (%v)", raw, err)
	}
	want := map[string]string{
		"id": "uint64", "state": "string", "flag": "bool?", "start": "timestamp", "day": "date",
		"elapsed": "duration", "count": "int64?", "Ratio": "float64", "Tags": "list",
		"Child": "record", "Raw": "json", "Text": "string", "balance": "string?",
	}
	got, err := Fields[row](map[string]string{"balance": "string"})
	if err != nil || !maps.Equal(got, want) {
		t.Fatal(got, err)
	}
	for _, override := range []map[string]string{nil, {"balance": "typo"}, {"balance": "string", "typo": "string"}} {
		if _, err := Fields[row](override); err == nil {
			t.Fatal("expected invalid schema", override)
		}
	}
	p := New(Manifest{})
	RegisterResource[struct{ Broken chan int }](p, Resource{Name: "bad"})
	if _, err := p.Dispatch([]byte(`{"protocol":"v0","operation":"describe"}`)); err == nil {
		t.Fatal("described unsupported field")
	}
}

func invoke(t *testing.T, p *Plugin, request string) string {
	t.Helper()
	var out bytes.Buffer
	if err := run(strings.NewReader(request), &out, p.Dispatch); err != nil {
		t.Fatal(err)
	}
	if !json.Valid(out.Bytes()) {
		t.Fatal("invalid reply")
	}
	return strings.TrimSpace(out.String())
}

func TestDispatch(t *testing.T) {
	type record struct {
		ID uint64 `json:"id"`
	}
	type rows struct {
		Items []record `json:"items"`
	}
	p := New(Manifest{Name: "test"})
	RegisterResource[record](p, Resource{Name: "items", Keys: []string{"id"}})
	RegisterFetch(p, Job{Name: "items"}, func(in FetchInput) (FetchResult[rows], error) {
		if in.LastSuccess != math.MaxUint64 || in.Settings["size"] != json.Number("9007199254740993") {
			t.Fatal("lossy input")
		}
		return FetchResult[rows]{Resources: rows{[]record{{in.LastSuccess}}}, Checkpoint: in.Checkpoint}, nil
	})
	RegisterQuery(p, Command{Handler: "items"}, func(in QueryInput[struct{}, rows]) (record, error) {
		return in.Data.Items[0], nil
	})
	RegisterAuthenticate(p, "login", func(record) (record, error) { return record{}, errors.New("login failed") })
	RegisterLegacy(p, func(r record) (record, error) { return r, nil })
	for _, tc := range []struct{ request, want string }{
		{
			`{"protocol":"v0","operation":"fetch","handler":"items","input":{
				"last_success":18446744073709551615,"checkpoint":9007199254740993,"settings":{"size":9007199254740993}
			}}`,
			`{"result":{"resources":{"items":[{"id":18446744073709551615}]},"checkpoint":9007199254740993}}`,
		},
		{
			`{"protocol":"v0","operation":"query","handler":"items","input":{"data":{"items":[{"id":42}]}}}`,
			`{"result":{"id":42}}`,
		},
		{
			`{"protocol":"v0","operation":"authenticate","handler":"login","input":{}}`,
			`{"error":"login failed"}`,
		},
		{`{"id":1}`, `{"result":{"id":1}}`},
	} {
		if got := invoke(t, p, tc.request); got != tc.want {
			t.Errorf("got %s, want %s", got, tc.want)
		}
	}
	for _, bad := range []string{
		`{}{}`, `null`, `{"protocol":"v1","operation":"describe"}`, `{"operation":"fetch"}`,
		`{"protocol":"v0","operation":"query","handler":"unknown","input":{}}`,
		`{"protocol":"v0","operation":"fetch","handler":"items","input":null}`,
		`{"protocol":"v0","operation":"fetch","handler":"items","input":{"last_success":"secret"}}`,
	} {
		if got := invoke(t, p, bad); !strings.HasPrefix(got, `{"error":`) || strings.Contains(got, "secret") {
			t.Fatal(got)
		}
	}
}

func TestReplyErrors(t *testing.T) {
	p := New(Manifest{})
	RegisterAuthenticate(p, "bad", func(struct{}) (float64, error) { return math.Inf(1), nil })
	if got := invoke(t, p, `{"protocol":"v0","operation":"authenticate","handler":"bad","input":{}}`); got != `{"error":"cannot encode plugin result"}` {
		t.Fatal(got)
	}
	RegisterAuthenticate(p, "bad", func(struct{}) (string, error) { return "", nil })
	if _, err := p.Dispatch([]byte(`{"protocol":"v0","operation":"describe"}`)); err == nil {
		t.Fatal("accepted duplicate handler")
	}
}

func TestNativeTransport(t *testing.T) {
	if _, err := (Transport{}).RoundTrip(&http.Request{}); err == nil {
		t.Fatal("native transport must reject HTTP")
	}
}

func TestLimits(t *testing.T) {
	p := New(Manifest{})
	RegisterLegacy(p, func(in struct{ Fail bool }) (string, error) {
		if in.Fail {
			return "", errors.New(strings.Repeat("x", 4097))
		}
		return strings.Repeat("x", maxMessage), nil
	})
	for _, tc := range []struct{ request, reason string }{
		{strings.Repeat(" ", maxMessage) + "{}", "request exceeds"},
		{`{}`, "result exceeds"},
		{`{"Fail":true}`, "error exceeds"},
	} {
		got := invoke(t, p, tc.request)
		if !strings.Contains(got, tc.reason) || len(got) > 100 {
			t.Errorf("expected short error containing %q", tc.reason)
		}
	}
}

func TestDescribeChecksDeclaredHandlers(t *testing.T) {
	for _, tc := range []struct {
		manifest Manifest
		want     string
	}{
		{Manifest{Authenticate: "login"}, "authenticate"},
		{Manifest{Jobs: []Job{{Name: "sync", Handler: "rows"}}}, "fetch"},
		{Manifest{Commands: []Command{{Handler: "total"}}}, "query"},
		{Manifest{Commands: []Command{{Action: &Action{Prepare: "resolve", Execute: "save"}}}}, "prepare"},
		{Manifest{Commands: []Command{{Action: &Action{Execute: "save"}}}}, "execute"},
	} {
		p := New(tc.manifest)
		if _, err := p.Describe(); err == nil || !strings.Contains(err.Error(), tc.want) {
			t.Errorf("missing %s handler: %v", tc.want, err)
		}
	}
	p := New(Manifest{})
	RegisterQuery[struct{}, struct{}, struct{}](p, Command{Handler: "list"}, nil)
	if _, err := p.Describe(); err == nil || !strings.Contains(err.Error(), "nil query") {
		t.Errorf("nil handler: %v", err)
	}
}

func TestDescribeFetchOutputs(t *testing.T) {
	type rows struct {
		Items []struct{} `json:"items"`
	}
	fetch := func(FetchInput) (FetchResult[rows], error) {
		t.Fatal("describe executed a handler")
		return FetchResult[rows]{}, nil
	}
	p := New(Manifest{Name: "demo"})
	RegisterFetch(p, Job{Name: "sync", Outputs: []Output{{Resource: "items"}}}, fetch)
	m, err := p.Describe()
	if err != nil || m.Name != "demo" || m.Jobs[0].Handler != "sync" {
		t.Fatalf("unexpected description: %+v, %v", m, err)
	}
	data, err := json.Marshal(m)
	if err != nil || invoke(t, p, `{"protocol":"v0","operation":"describe"}`) != `{"result":`+string(data)+`}` {
		t.Fatal("native manifest differs from the protocol result")
	}
	RegisterFetch(p, Job{Name: "other", Outputs: []Output{{Resource: "items"}, {Resource: "missing"}}}, fetch)
	if _, err := p.Describe(); err == nil || !strings.Contains(err.Error(), "missing") {
		t.Errorf("wrong output: %v", err)
	}
}
