package standalone

import (
	"context"
	"encoding/json"
	"errors"
	"strings"
	"testing"
	"time"

	sdk "github.com/BjarneSeger/forskap/sdk/go"
)

type localReceipt struct {
	ID     uint64 `json:"id"`
	Detail any    `json:"detail,omitempty"`
}

type localExecution = sdk.ExecuteResult[localReceipt, struct{}]

func TestLocalImmediateAction(t *testing.T) {
	type menu struct {
		ID uint64 `json:"id"`
	}
	type data struct {
		Menus []menu `json:"menus"`
	}
	cmd := sdk.Command{
		Action: &sdk.Action{Version: 1, Prepare: "book", Execute: "book", Queue: true, Refresh: []string{"menus"}},
		Inputs: []sdk.Input{{Name: "menus", Resource: "menus"}},
	}
	s := localSession{Account: "42", Credentials: map[string]string{"jwt": "before"}, Now: time.Date(2026, 1, 1, 0, 0, 0, 0, time.UTC), Timezone: "Europe/Berlin"}
	const id = uint64(18446744073709551615)
	var calls []string
	var submitted sdk.Submission
	ctx, cancel := context.WithCancel(t.Context())
	defer cancel()
	p := sdk.New(sdk.Manifest{Credentials: []sdk.Credential{{Name: "jwt", Stored: true}}})
	localSnapshot(p, "menus", "id", func(sdk.FetchInput) []menu {
		calls = append(calls, "fetch")
		return []menu{{id}}
	})
	sdk.RegisterAction(p, cmd, func(in sdk.PrepareInput[localRow, data]) (sdk.PrepareResult[menu], error) {
		calls = append(calls, "prepare")
		submitted = in.Submission
		if submitted.ID == "" || submitted.Account != s.Account || submitted.Timezone != s.Timezone || !submitted.SubmittedAt.Equal(s.Now) {
			t.Fatal(submitted)
		}
		if in.Args["cancel"] == true {
			cancel()
		}
		return sdk.PrepareResult[menu]{Payload: in.Data.Menus[0], Target: "lunch"}, nil
	}, func(in sdk.ExecuteInput[menu]) (localExecution, error) {
		calls = append(calls, "execute")
		if submitted != in.Submission || in.Credentials["jwt"] != "before" || in.Payload.ID != id {
			t.Fatal("invalid execution input")
		}
		return localExecution{Result: localReceipt{ID: id}, Credentials: map[string]string{"jwt": "after"}}, nil
	})
	s.Renew = func(values map[string]string) error {
		calls = append(calls, "renew")
		if values["jwt"] != "after" {
			t.Fatal("missing renewal")
		}
		return errors.New("private renewal detail")
	}
	in := invocation{Command: localCommand(t, p), Offline: true}
	if _, err := local(ctx, p, in, s); err == nil || len(calls) != 0 {
		t.Fatal("accepted offline action", err, calls)
	}
	in.Offline = false
	reply, err := local(ctx, p, in, s)
	if err != nil || strings.Join(calls, ",") != "fetch,prepare,execute,renew" || string(reply.Result) != `{"id":18446744073709551615}` ||
		len(reply.Warnings) != 1 || strings.Contains(reply.Warnings[0], "private") {
		t.Fatal(err, calls, string(reply.Result), reply.Warnings)
	}
	calls = nil
	in.Args = localRow{"cancel": true}
	if _, err := local(ctx, p, in, s); !errors.Is(err, context.Canceled) || strings.Join(calls, ",") != "fetch,prepare" {
		t.Fatal(err, calls)
	}
}

func TestLocalActionFailures(t *testing.T) {
	for _, test := range []struct {
		name   string
		result localExecution
		err    error
		want   sdk.ActionFailure
	}{
		{"rejected", localExecution{Failure: sdk.Rejected}, nil, sdk.Rejected},
		{"retry", localExecution{Failure: sdk.Retry}, nil, sdk.Retry},
		{"ambiguous", localExecution{Failure: sdk.Ambiguous}, nil, sdk.Ambiguous},
		{"unknown", localExecution{Failure: "other"}, nil, sdk.Ambiguous},
		{"lost reply", localExecution{}, errors.New("private transport detail"), sdk.Ambiguous},
		{"invalid result", localExecution{Result: localReceipt{Detail: json.RawMessage("bad")}}, nil, sdk.Ambiguous},
		{"private result", localExecution{Result: localReceipt{Detail: []localRow{{"jwt": "private"}}}}, nil, sdk.Ambiguous},
	} {
		t.Run(test.name, func(t *testing.T) {
			p := sdk.New(sdk.Manifest{Credentials: []sdk.Credential{{Name: "jwt", Stored: true}}})
			cmd := sdk.Command{Action: &sdk.Action{Version: 1, Execute: "write", Queue: true, Idempotent: true}}
			calls := 0
			sdk.RegisterAction[struct{}, struct{}](p, cmd, nil, func(in sdk.ExecuteInput[localRow]) (localExecution, error) {
				calls++
				if in.Payload["target"] != "menu" {
					t.Fatal("expected arguments as payload")
				}
				return test.result, test.err
			})
			in := invocation{Command: localCommand(t, p), Args: localRow{"target": "menu"}}
			reply, err := local(t.Context(), p, in, localSession{})
			var problem *ActionError
			if !errors.As(err, &problem) || problem.Failure != test.want || strings.Contains(err.Error(), "private") || len(reply.Result) > 0 || calls != 1 {
				t.Fatal(err, calls)
			}
			in.Args["jwt"] = "private"
			if _, err := local(t.Context(), p, in, localSession{}); err == nil || calls != 1 {
				t.Fatal("accepted private payload")
			}
		})
	}
}
