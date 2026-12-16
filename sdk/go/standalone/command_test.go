package standalone

import (
	"bytes"
	"context"
	"encoding/json"
	"reflect"
	"strings"
	"testing"

	sdk "github.com/BjarneSeger/forskap/sdk/go"
)

// Mirrors the parser fixture in forskap-cli/tests/plugins.rs.
func frontendManifest() sdk.Manifest {
	week, one := "1w", "1"
	return sdk.Manifest{Name: "demo", Version: "1", About: "Example plugin", Commands: []sdk.Command{
		{Path: []string{"get", "rows"}, About: "List rows", Inputs: []sdk.Input{{Name: "rows"}},
			Arguments: []sdk.Argument{
				{Name: "range", Value: "RANGE", Default: &week, Suggestions: []string{"1w", "2w"}},
				{Name: "full", Long: "full", Conflicts: "limit"},
				{Name: "limit", Long: "limit", Value: "N"},
				{Name: "key", Long: "key", Value: "KEY", Completion: "rows.key"},
			}},
		{Path: []string{"get", "articles"}, Arguments: []sdk.Argument{
			{Name: "category", Long: "type", Value: "TYPE", Suggestions: []string{"snack", "drink", "side-dish"}, Completion: "articles.category"},
		}},
		{Path: []string{"add", "order"}, Action: &sdk.Action{Queue: true}, Arguments: []sdk.Argument{
			{Name: "article", Value: "ARTICLE", Required: true, Help: "Article name or ID"},
			{Name: "amount", Long: "amount", Value: "N", Default: &one, Help: "Quantity to order"},
			{Name: "date", Long: "date", Value: "DATE"},
		}},
		{Path: []string{"send"}, Action: &sdk.Action{}, Arguments: []sdk.Argument{
			{Name: "id", Value: "ID", Conflicts: "all"},
			{Name: "all", Long: "all"},
			{Name: "user", Long: "userid", Value: "USER", Required: true},
		}},
	}}
}

func runFrontend(t *testing.T, args ...string) (string, string, []invocation, error) {
	t.Helper()
	var calls []invocation
	root, err := command(frontendManifest(), func(ctx context.Context, in invocation) (commandReply, error) {
		if ctx != t.Context() {
			t.Fatal("lost command context")
		}
		calls = append(calls, in)
		return commandReply{Result: json.RawMessage(`{"rows":[1]}`), Warnings: []string{"stale data"}}, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	var out, stderr bytes.Buffer
	root.SetOut(&out)
	root.SetErr(&stderr)
	root.SetArgs(args)
	err = root.ExecuteContext(t.Context())
	return out.String(), stderr.String(), calls, err
}

func TestFrontendInvocation(t *testing.T) {
	m := frontendManifest()
	for _, tc := range []struct {
		args string
		want invocation
	}{
		{"get rows", invocation{Command: m.Commands[0], Output: "text", Args: map[string]any{"range": "1w", "full": false}}},
		{"--require-daemon get rows 2w --offline --full -o json", invocation{Command: m.Commands[0], Output: "json", RequireDaemon: true, Offline: true, Args: map[string]any{"range": "2w", "full": true}}},
		{"-o yaml get rows --refresh --limit 3", invocation{Command: m.Commands[0], Output: "yaml", Refresh: true, Args: map[string]any{"range": "1w", "full": false, "limit": "3"}}},
		{"get articles --type custom", invocation{Command: m.Commands[1], Output: "text", Args: map[string]any{"category": "custom"}}},
		{"add order 45 --standalone", invocation{Command: m.Commands[2], Output: "text", Standalone: true, Args: map[string]any{"article": "45", "amount": "1"}}},
		{"add order --amount 3 tea --offline", invocation{Command: m.Commands[2], Output: "text", Offline: true, Args: map[string]any{"article": "tea", "amount": "3"}}},
	} {
		t.Run(tc.args, func(t *testing.T) {
			out, stderr, calls, err := runFrontend(t, strings.Fields(tc.args)...)
			if err != nil || !reflect.DeepEqual(calls, []invocation{tc.want}) {
				t.Fatalf("got %+v, %v", calls, err)
			}
			if stderr != "warning: stale data\n" || strings.Contains(out, "stale") != (tc.want.Output != "text") || !strings.Contains(out, "rows") {
				t.Fatalf("stdout %q, stderr %q", out, stderr)
			}
		})
	}
}

func TestFrontendHelpAndCompletionStayLocal(t *testing.T) {
	for _, tc := range []struct {
		args []string
		want []string
	}{
		{[]string{"--help"}, []string{"Example plugin", "completion", "--standalone", "--require-daemon", "--output"}},
		{[]string{"add", "order", "--help"}, []string{"add order ARTICLE", "Article name or ID", "--amount N", "Quantity to order", "default 1"}},
		{[]string{"help", "get", "rows"}, []string{"[RANGE]", "1w", "--refresh", "--offline"}},
		{[]string{"__complete", "get", "rows", ""}, []string{"1w", "2w", ":4"}},
		{[]string{"__complete", "get", "articles", "--type", "s"}, []string{"snack", "side-dish", ":4"}},
		{[]string{"__complete", "get", "rows", "--key", ""}, []string{":4"}},
		{[]string{"__complete", "get", "rows", "-o", ""}, []string{"text", "json", "yaml", ":4"}},
		{[]string{"completion", "bash"}, []string{"__complete"}},
	} {
		out, _, calls, err := runFrontend(t, tc.args...)
		if err != nil || len(calls) != 0 {
			t.Fatalf("%v: calls %v, error %v", tc.args, calls, err)
		}
		for _, want := range tc.want {
			if !strings.Contains(out, want) {
				t.Errorf("%v missing %q in %q", tc.args, want, out)
			}
		}
	}
}

func TestFrontendRejectsBeforeDispatch(t *testing.T) {
	for _, args := range []string{
		"get rows --standalone --require-daemon", "get rows --standalone --offline",
		"get rows --refresh --offline", "get rows --limit 10 --full", "get rows -o csv",
		"get missing", "get rows 1w 2w", "add order", "add order coffee --refresh", "send --all",
		"send 2 --all --userid demo", "send --userid demo --offline", "get articles --offline",
	} {
		_, _, calls, err := runFrontend(t, strings.Fields(args)...)
		if err == nil || len(calls) != 0 {
			t.Errorf("%s: calls %v, error %v", args, calls, err)
		}
	}
}

func TestFrontendRejectsManifestCollisions(t *testing.T) {
	leaf := sdk.Command{Path: []string{"get", "rows"}}
	group := sdk.Command{Path: []string{"get"}}
	for _, commands := range [][]sdk.Command{
		{{}}, {leaf, leaf}, {leaf, group}, {group, leaf},
	} {
		if _, err := command(sdk.Manifest{Name: "demo", Commands: commands}, nil); err == nil {
			t.Errorf("accepted paths %+v", commands)
		}
	}
	for _, name := range []string{"help", "completion", "auth", "integration", "__complete", "two words", "-bad"} {
		if _, err := command(sdk.Manifest{Name: "demo", Commands: []sdk.Command{{Path: []string{name}}}}, nil); err == nil {
			t.Errorf("accepted command %q", name)
		}
	}
	for _, args := range [][]sdk.Argument{
		{{Name: "a", Long: "output"}}, {{Name: "standalone", Value: "A"}}, {{Name: "a", Long: "help"}},
		{{Name: "a", Long: "x"}, {Name: "b", Long: "x"}}, {{Name: "a", Long: "x"}, {Name: "a", Long: "y"}},
		{{Name: "a", Value: "A"}, {Name: "b", Value: "B", Required: true}}, {{Name: "a", Long: "a", Conflicts: "unknown"}},
	} {
		leaf.Arguments = args
		if _, err := command(sdk.Manifest{Name: "demo", Commands: []sdk.Command{leaf}}, nil); err == nil {
			t.Errorf("accepted arguments %+v", args)
		}
	}
}
