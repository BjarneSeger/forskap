package standalone

import (
	"encoding/json"
	"slices"
	"testing"
	"time"

	sdk "github.com/BjarneSeger/forskap/sdk/go"
)

func localCommand(t *testing.T, p *sdk.Plugin) sdk.Command {
	t.Helper()
	m, err := p.Describe()
	if err != nil {
		t.Fatal(err)
	}
	return m.Commands[0]
}

func localSnapshot[T any](p *sdk.Plugin, name, key string, fetch func(sdk.FetchInput) []T) {
	sdk.RegisterResource[T](p, sdk.Resource{Name: name, Keys: []string{key}})
	job := sdk.Job{Name: name, Outputs: []sdk.Output{{Resource: name, Mode: "replace"}}}
	sdk.RegisterFetch(p, job, func(in sdk.FetchInput) (sdk.FetchResult[map[string][]T], error) {
		return sdk.FetchResult[map[string][]T]{Resources: map[string][]T{name: fetch(in)}}, nil
	})
}

func TestLocalTasks(t *testing.T) {
	type task struct {
		ID     string `json:"taskId"`
		Number int    `json:"taskNumber"`
	}
	type assignment struct {
		ID   string `json:"assignmentId"`
		Task string `json:"taskId"`
	}
	type data struct {
		Tasks       []task       `json:"tasks"`
		Assignments []assignment `json:"assignments"`
	}
	type result struct {
		IDs      []string `json:"ids"`
		Assigned []bool   `json:"booked"`
	}
	p := sdk.New(sdk.Manifest{})
	var calls []string

	tasks := []task{{"later", 2}, {"earlier", 1}}
	localSnapshot(p, "tasks", "taskId", func(in sdk.FetchInput) []task {
		if !in.Full || in.Account != "42" || in.Credentials["jwt"] != "token" || in.Settings["lang"] != "de" || string(in.Checkpoint) != "null" || string(in.Parent) != "null" {
			t.Fatal("invalid fetch input")
		}
		calls = append(calls, "tasks")
		return tasks
	})
	localSnapshot(p, "assignments", "assignmentId", func(in sdk.FetchInput) []assignment {
		calls = append(calls, "assignments")
		return []assignment{{"b", "earlier"}}
	})
	localSnapshot(p, "unused", "taskId", func(sdk.FetchInput) []task {
		t.Fatal("fetched unused job")
		return nil
	})
	sdk.RegisterQuery(p, sdk.Command{Handler: "list", Inputs: []sdk.Input{
		{Name: "tasks", Resource: "tasks", OrderBy: "taskNumber"},
		{Name: "assignments", Resource: "assignments"},
	}}, func(in sdk.QueryInput[struct{}, data]) (result, error) {
		calls = append(calls, "query")
		var out result
		for _, m := range in.Data.Tasks {
			out.IDs = append(out.IDs, m.ID)
			out.Assigned = append(out.Assigned, m.ID == in.Data.Assignments[0].Task)
		}
		return out, nil
	})
	s := localSession{Account: "42", Credentials: map[string]string{"jwt": "token"}, Settings: localRow{"lang": "de"}}
	for _, want := range []string{
		`{"booked":[true,false],"ids":["earlier","later"]}`,
		`{"booked":[false,true],"ids":["later","earlier"]}`,
	} {
		calls = nil
		reply, err := local(t.Context(), p, invocation{Command: localCommand(t, p)}, s)
		if err != nil || string(reply.Result) != want || !slices.Equal(calls, []string{"tasks", "assignments", "query"}) {
			t.Fatal(string(reply.Result), err, calls)
		}
		tasks = []task{{"later", 1}, {"earlier", 2}}
	}
}

func TestLocalSelection(t *testing.T) {
	type item struct {
		ID     uint64 `json:"id"`
		State  string `json:"state"`
		Points int    `json:"points"`
	}
	const lo, hi = uint64(18446744073709551613), uint64(18446744073709551614)
	calls := 0
	p := sdk.New(sdk.Manifest{})
	localSnapshot(p, "items", "id", func(sdk.FetchInput) []item {
		calls++
		return []item{{hi, "open", 3}, {lo, "open", 3}, {1, "closed", 5}, {2, "open", 1}}
	})
	in := invocation{Args: localRow{"state": "open", "min": "18446744073709551613", "ids": "[18446744073709551614,18446744073709551613,1]"}}
	in.Command.Inputs = []sdk.Input{
		{Name: "top", Resource: "items", Field: "id", OrderBy: "points", Descending: true, Limit: 1, Filters: []sdk.Filter{
			{Field: "state", Op: "eq", Value: "$args.state"}, {Field: "points", Op: "ge", Value: 2},
		}},
		{Name: "ids", Resource: "items", Field: "id", OrderBy: "id", Descending: true, Filters: []sdk.Filter{
			{Field: "id", Op: "in", Value: "$args.ids"}, {Field: "id", Op: "ge", Value: "$args.min"}, {Field: "id", Op: "le", Value: hi},
		}},
		{Name: "one", Resource: "items", Field: "state", Single: true, Filters: []sdk.Filter{{Field: "id", Op: "gt", Value: 0}, {Field: "id", Op: "lt", Value: 2}}},
		{Name: "missing", Resource: "items", Single: true, Filters: []sdk.Filter{{Field: "points", Op: "gt", Value: 5}}},
	}
	reply, err := local(t.Context(), p, in, localSession{})
	if err != nil || calls != 1 || string(reply.Result) != `{"ids":[18446744073709551614,18446744073709551613],"missing":null,"one":"closed","top":[18446744073709551613]}` {
		t.Fatal(string(reply.Result), err, calls)
	}
	for _, bad := range []string{"-1", "bad", "18446744073709551616", "1 2"} {
		in.Args["min"] = bad
		if _, err := local(t.Context(), p, in, localSession{}); err == nil {
			t.Errorf("accepted %q", bad)
		}
	}
}

func TestLocalForeach(t *testing.T) {
	type row struct {
		ID string `json:"id"`
	}
	p := sdk.New(sdk.Manifest{})
	var calls []string
	localSnapshot(p, "parents", "id", func(sdk.FetchInput) []row {
		calls = append(calls, "parents")
		return []row{{"b"}, {"a"}}
	})
	sdk.RegisterResource[row](p, sdk.Resource{Name: "children", Keys: []string{"id"}})
	sdk.RegisterFetch(p, sdk.Job{Name: "child", Foreach: "parents", Outputs: []sdk.Output{{Resource: "children", Mode: "replace"}}}, func(in sdk.FetchInput) (sdk.FetchResult[map[string][]row], error) {
		var parent row
		if err := json.Unmarshal(in.Parent, &parent); err != nil {
			t.Fatal(err)
		}
		calls = append(calls, parent.ID)
		return sdk.FetchResult[map[string][]row]{Resources: map[string][]row{"children": {{parent.ID + "1"}}}}, nil
	})
	in := invocation{Command: sdk.Command{Inputs: []sdk.Input{
		{Name: "first", Resource: "children", Single: true, Field: "id"},
		{Name: "parents", Resource: "parents", Field: "id"},
		{Name: "all", Resource: "children", Field: "id"},
	}}}
	reply, err := local(t.Context(), p, in, localSession{})
	if err != nil || !slices.Equal(calls, []string{"parents", "a", "b"}) || string(reply.Result) != `{"all":["a1","b1"],"first":"a1","parents":["a","b"]}` {
		t.Fatal(calls, string(reply.Result), err)
	}
}

func TestLocalDailyMetrics(t *testing.T) {
	type day struct {
		Date time.Time `json:"date"`
	}
	type balance struct {
		Value string `json:"balance"`
	}
	type sheet struct {
		Days    []day     `json:"days"`
		Balance []balance `json:"balance"`
	}
	p := sdk.New(sdk.Manifest{})
	sdk.RegisterResource[day](p, sdk.Resource{Name: "days", Keys: []string{"date"}})
	sdk.RegisterResource[balance](p, sdk.Resource{Name: "balance"})
	job := sdk.Job{Name: "sheet", WindowDays: 7, MaxDays: 366, Outputs: []sdk.Output{
		{Resource: "days", Mode: "replace", DateField: "date"}, {Resource: "balance", Mode: "replace"},
	}}
	calls := 0
	sdk.RegisterFetch(p, job, func(in sdk.FetchInput) (sdk.FetchResult[sheet], error) {
		calls++
		if in.First != "2026-03-24" || in.Last != "2026-03-30" || !in.Full {
			t.Fatal(in.First, in.Last)
		}
		start, _ := time.Parse(time.RFC3339, "2026-03-30T00:00:00+02:00")
		return sdk.FetchResult[sheet]{Resources: sheet{[]day{{start}}, []balance{{"01:23"}}}}, nil
	})
	s := localSession{Account: "alice", Timezone: "Europe/Berlin", Now: time.Date(2026, 3, 29, 22, 30, 0, 0, time.UTC)}
	in := invocation{Command: sdk.Command{AccountArg: "userid", RangeArg: "range", Inputs: []sdk.Input{
		{Name: "days", Resource: "days", OrderBy: "date"}, {Name: "deviation", Resource: "balance", Field: "balance", Single: true},
	}}}
	for _, arg := range []string{"1w", "7", "7d", "2026-03-24"} {
		in.Args = localRow{"range": arg, "userid": "alice"}
		reply, err := local(t.Context(), p, in, s)
		if err != nil || string(reply.Result) != `{"days":[{"date":"2026-03-30T00:00:00+02:00"}],"deviation":"01:23"}` {
			t.Fatal(string(reply.Result), err)
		}
	}
	for _, args := range []localRow{{"range": "0"}, {"range": "367d"}, {"range": "2026-03-31"}, {"range": "bogus"}, {"userid": "bob"}} {
		in.Args = args
		if _, err := local(t.Context(), p, in, s); err == nil {
			t.Fatal("accepted", args)
		}
	}
	if calls != 4 {
		t.Fatal(calls)
	}
}

func TestLocalInvalidSnapshot(t *testing.T) {
	type row struct {
		ID string `json:"id"`
	}
	for _, test := range []struct {
		mode    string
		rows    []row
		fetches int
	}{
		{"changes", nil, 0},
		{"upsert", nil, 0},
		{"replace", nil, 1},
		{"replace", []row{{"same"}, {"same"}}, 1},
	} {
		p := sdk.New(sdk.Manifest{})
		sdk.RegisterResource[row](p, sdk.Resource{Name: "items", Keys: []string{"id"}})
		calls := 0
		job := sdk.Job{Name: "items", Outputs: []sdk.Output{{Resource: "items", Mode: test.mode}}}
		sdk.RegisterFetch(p, job, func(sdk.FetchInput) (sdk.FetchResult[map[string][]row], error) {
			calls++
			return sdk.FetchResult[map[string][]row]{Resources: map[string][]row{"items": test.rows}}, nil
		})
		in := invocation{Command: sdk.Command{Inputs: []sdk.Input{{Name: "items", Resource: "items"}}}}
		if _, err := local(t.Context(), p, in, localSession{}); err == nil || calls != test.fetches {
			t.Errorf("%s: %v, %d fetches", test.mode, err, calls)
		}
	}
}

func TestLocalOptionalTimestamp(t *testing.T) {
	type event struct {
		ID   string     `json:"id"`
		Time *time.Time `json:"time,omitempty"`
	}
	p := sdk.New(sdk.Manifest{})
	localSnapshot(p, "events", "id", func(sdk.FetchInput) []event {
		early, _ := time.Parse(time.RFC3339, "2026-03-30T01:00:00+02:00")
		late, _ := time.Parse(time.RFC3339, "2026-03-30T00:00:00Z")
		return []event{{"a", &late}, {"b", nil}, {"c", &early}}
	})
	in := invocation{Command: sdk.Command{Inputs: []sdk.Input{
		{Name: "ids", Resource: "events", Field: "id", OrderBy: "time"},
		{Name: "match", Resource: "events", Field: "id", Filters: []sdk.Filter{{Field: "time", Op: "eq", Value: "2026-03-29T23:00:00Z"}}},
		{Name: "before", Resource: "events", Field: "id", Filters: []sdk.Filter{{Field: "time", Op: "lt", Value: "2026-03-29T23:00:00Z"}}},
	}}}
	reply, err := local(t.Context(), p, in, localSession{})
	if err != nil || string(reply.Result) != `{"before":[],"ids":["b","c","a"],"match":["c"]}` {
		t.Fatal(string(reply.Result), err)
	}
}
