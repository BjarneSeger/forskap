package forskap

import (
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"strings"
	"testing"
)

func TestActionDispatch(t *testing.T) {
	type args struct {
		Item string `json:"item"`
	}
	type rows struct {
		IDs []uint64 `json:"ids"`
	}
	type payload struct {
		ID uint64 `json:"id"`
	}
	type result struct {
		Name string `json:"name"`
	}
	p := New(Manifest{
		Commands:    []Command{{Path: []string{"list"}}},
		Credentials: []Credential{{Name: "password", Secret: true}, {Name: "token", Secret: true, Stored: true}},
	})
	RegisterAuthenticate(p, "login", func(in AuthenticateInput) (AuthenticateResult, error) {
		if in.Credentials["password"] != "test" || in.Settings["region"] != "eu" {
			t.Fatal("missing login input")
		}
		return AuthenticateResult{"alex", map[string]string{"token": "first"}}, nil
	})
	c := Command{SchemaVersion: 2, Path: []string{"add"}, Action: &Action{
		Prepare: "add", Execute: "add", Version: 3, Queue: true, Refresh: []string{"list"}, Upsert: []string{"ids"},
	}}
	var submitted Submission
	RegisterAction(p, c, func(in PrepareInput[args, rows]) (PrepareResult[payload], error) {
		submitted = in.Submission
		if submitted.ID != "op" || submitted.Account != "alex" || submitted.Timezone != "Europe/Berlin" ||
			submitted.SubmittedAt.Unix() != 1 || in.Settings["region"] != "eu" {
			t.Fatal("invalid submission or settings")
		}
		return PrepareResult[payload]{payload{in.Data.IDs[0]}, in.Args.Item}, nil
	}, func(in ExecuteInput[payload]) (ExecuteResult[result, rows], error) {
		if in.Submission != submitted || in.Credentials["token"] != "fresh" || in.Settings["region"] != "eu" {
			t.Fatal("invalid execution input")
		}
		return ExecuteResult[result, rows]{Result: result{"ok"}, Resources: &rows{[]uint64{in.Payload.ID}}, Credentials: map[string]string{"token": "renewed"}}, nil
	})
	desc := invoke(t, p, `{"protocol":"v0","operation":"describe"}`)
	for _, fragment := range []string{`"authenticate":"login"`, `"stored":true`, `"schema_version":1`, `"schema_version":2`, `"version":3`, `"queue":true`, `"result":{"name":"string"}`} {
		if !strings.Contains(desc, fragment) {
			t.Fatalf("missing %s in %s", fragment, desc)
		}
	}
	const context = `"settings":{"region":"eu"},"submission":{"id":"op","account":"alex","submitted_at":"1970-01-01T00:00:01Z","timezone":"Europe/Berlin"}`
	for _, tc := range []struct{ request, want string }{
		{`{"protocol":"v0","operation":"authenticate","handler":"login","input":{"credentials":{"password":"test"},"settings":{"region":"eu"}}}`,
			`{"result":{"account":"alex","credentials":{"token":"first"}}}`},
		{`{"protocol":"v0","operation":"prepare","handler":"add","input":{"args":{"item":"one"},"data":{"ids":[9007199254740993]},` + context + `}}`,
			`{"result":{"payload":{"id":9007199254740993},"target":"one"}}`},
		{`{"protocol":"v0","operation":"execute","handler":"add","input":{"payload":{"id":9007199254740993},"credentials":{"token":"fresh"},` + context + `}}`,
			`{"result":{"result":{"name":"ok"},"resources":{"ids":[9007199254740993]},"credentials":{"token":"renewed"}}}`},
	} {
		if got := invoke(t, p, tc.request); got != tc.want {
			t.Errorf("got %s, want %s", got, tc.want)
		}
	}
}

func TestOptionalPreparation(t *testing.T) {
	execute := func(in ExecuteInput[struct{}]) (ExecuteResult[struct{}, struct{}], error) {
		return ExecuteResult[struct{}, struct{}]{Failure: Rejected}, nil
	}
	p := New(Manifest{})
	RegisterAction[struct{}, struct{}](p, Command{Action: &Action{Execute: "save", Version: 1}}, nil, execute)
	reply := invoke(t, p, `{"protocol":"v0","operation":"execute","handler":"save","input":{"payload":{}}}`)
	if reply != `{"result":{"result":{},"failure":"rejected"}}` {
		t.Fatal(reply)
	}
	for _, action := range []*Action{nil, {Execute: "save"}, {Version: 1}, {Execute: "save", Version: 1, Prepare: "missing"}} {
		p := New(Manifest{})
		RegisterAction[struct{}, struct{}](p, Command{Action: action}, nil, execute)
		if _, err := p.Dispatch(json.RawMessage(`{"protocol":"v0","operation":"describe"}`)); err == nil {
			t.Errorf("accepted invalid action %+v", action)
		}
	}
}

type hostReplies []string

func (r *hostReplies) RoundTrip(req *http.Request) (*http.Response, error) {
	data := (*r)[0]
	*r = (*r)[1:]
	return decodeResponse(req, []byte(data))
}

func TestNotConnected(t *testing.T) {
	const connect = `{"error":"connect","not_connected":true}`
	for _, tc := range []struct {
		replies hostReplies
		want    bool
	}{
		{hostReplies{connect}, true},
		{hostReplies{`{"error":"connect"}`}, false},
		{hostReplies{`{"error":"lost","not_connected":false}`}, false},
		{hostReplies{`{"error":"lost","not_connected":true,"status":200}`}, false},
		{hostReplies{`{"status":307,"headers":{"location":["/next"]}}`, connect}, false},
	} {
		client := http.Client{Transport: &tc.replies}
		_, err := client.Post("https://example.invalid/write", "application/json", strings.NewReader("{}"))
		if err == nil || len(tc.replies) != 0 || errors.Is(fmt.Errorf("POST: %w", err), ErrNotConnected) != tc.want {
			t.Errorf("unexpected connection classification %v, want %v", err, tc.want)
		}
	}
}
