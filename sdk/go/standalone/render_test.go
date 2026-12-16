package standalone

import (
	"bytes"
	"encoding/json"
	"reflect"
	"strings"
	"testing"

	sdk "github.com/BjarneSeger/forskap/sdk/go"
	"github.com/goccy/go-yaml"
	"github.com/mittwald/cli-kit/format"
)

func TestFrontendStructuredResults(t *testing.T) {
	raw := json.RawMessage(`{"rows":[{"id":18446744073709551615,"name":"0012","active":false,"due":null}],"note":"two\nlines"}`)
	spec := sdk.Command{Widgets: []sdk.Widget{{Kind: "summary", Label: "{missing}"}}}
	var want any
	if err := yaml.Unmarshal(raw, &want); err != nil {
		t.Fatal(err)
	}
	for _, output := range []format.Format{format.JSON, format.YAML} {
		var out bytes.Buffer
		if err := render(&out, output, spec, raw); err != nil {
			t.Fatal(err)
		}
		if output == format.JSON && !json.Valid(out.Bytes()) {
			t.Fatalf("invalid JSON: %q", out.String())
		}
		var got any
		if err := yaml.Unmarshal(out.Bytes(), &got); err != nil || !reflect.DeepEqual(got, want) || !strings.Contains(out.String(), "18446744073709551615") {
			t.Fatalf("got %s, error %v", out.String(), err)
		}
	}
}

// Cases shared with forskap-cli/src/widgets.rs.
func TestFrontendWidgetLabels(t *testing.T) {
	spec := sdk.Command{Widgets: []sdk.Widget{{
		Kind: "section", Label: "{team.name} <{team.jobs | count}>",
		Children: []sdk.Widget{
			{Kind: "message", Label: "Welcome {team.name | unescaped}{absent}"},
			{Kind: "details", Field: "owner", Columns: []sdk.Column{
				{Label: "{team.name} ID", Field: "id"}, {Label: "Enabled", Field: "enabled"},
			}},
		},
	}}}
	raw := json.RawMessage(`{"team":{"name":"A&B","jobs":[1,2]},"owner":{"id":18446744073709551615,"enabled":false},"absent":null}`)
	var out bytes.Buffer
	if err := render(&out, format.Text, spec, raw); err != nil {
		t.Fatal(err)
	}
	if want := "A&B <2>\nWelcome A&B\nA&B ID: 18446744073709551615\nEnabled: false\n"; out.String() != want {
		t.Fatalf("got %q", out.String())
	}
}

func TestFrontendDailyMetrics(t *testing.T) {
	spec := sdk.Command{Widgets: []sdk.Widget{
		{Kind: "table", Field: "days", Columns: []sdk.Column{
			{Label: "DATE", Field: "date", Format: "date"},
			{Label: "WORKED", Field: "worked", Format: "duration"},
			{Label: "TARGET", Field: "target", Format: "duration"},
		}},
		{Kind: "summary", Label: "Deviation", Field: "deviation", Format: "signed_duration"},
	}}
	for _, tc := range []struct{ data, want string }{
		{`{"days":[{"date":"2026-03-01T00:00:00+01:00","worked":"08:01","target":"08:00"},{"date":"2026-03-02","worked":null}],"deviation":"-01:10"}`, "DATE        WORKED  TARGET\n2026-03-01   08:01   08:00\n2026-03-02       ?       ?\nDeviation: -01:10\n"},
		{`{"days":[],"deviation":-9223372036854775808}`, "(no rows)\nDeviation: -2562047:47\n"},
		{`{"days":[],"deviation":90060000000000}`, "(no rows)\nDeviation: +25:01\n"},
	} {
		var out bytes.Buffer
		if err := render(&out, format.Text, spec, json.RawMessage(tc.data)); err != nil || out.String() != tc.want {
			t.Errorf("got %q, error %v", out.String(), err)
		}
	}
}

func TestFrontendNarrowTablesKeepAllFields(t *testing.T) {
	view := widgetView{width: 9, data: []any{
		map[string]any{"status": "ok", "job": "one"},
		map[string]any{"status": "error", "job": "two"},
	}}
	widgets := []sdk.Widget{{Kind: "table", Columns: []sdk.Column{
		{Label: "STATE", Field: "status", Format: "state"},
		{Label: "JOB", Field: "job"},
	}}}
	if err := view.stack(widgets, 0); err != nil {
		t.Fatal(err)
	}
	if want := "STATE: ok\nJOB: one\n\nSTATE:\nerror\nJOB: two\n"; view.text.String() != want {
		t.Fatalf("got %q", view.text.String())
	}
}

func TestFrontendReceiptsAndSummaries(t *testing.T) {
	spec := sdk.Command{Action: &sdk.Action{Queue: true}, Widgets: []sdk.Widget{{Kind: "summary", Label: "Order {orderId}: {amount} × {article}"}}}
	for _, tc := range []struct{ data, want string }{
		{`{"orderId":12,"amount":3,"article":"tea\n\u001b"}`, "Order 12: 3 × tea  \n"},
		{`{"queued":true,"id":"action-1","orderId":1,"amount":1,"article":"tea"}`, "Order 1: 1 × tea\n"},
	} {
		var out bytes.Buffer
		if err := render(&out, format.Text, spec, json.RawMessage(tc.data)); err != nil || out.String() != tc.want {
			t.Errorf("got %q, error %v", out.String(), err)
		}
	}
}

func TestFrontendInvalidWidgets(t *testing.T) {
	data := json.RawMessage(`{"x":"` + strings.Repeat("x", 4096) + `","list":[]}`)
	for _, label := range []string{"{x", "{missing}", "{x.missing}", "{x}\\", "{{ call label }}", "{x * 100000000}", "{x | count}", "{x | unknown}", "{list}", "a{x}"} {
		var out bytes.Buffer
		spec := sdk.Command{Widgets: []sdk.Widget{{Kind: "message", Label: "start"}, {Kind: "summary", Label: label}}}
		if err := render(&out, format.Text, spec, data); err == nil || out.Len() != 0 {
			t.Errorf("invalid label %q: output %q, error %v", label, out.String(), err)
		}
	}
}
