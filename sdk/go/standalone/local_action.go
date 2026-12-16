package standalone

import (
	"context"
	"crypto/rand"
	"errors"
	"strings"

	sdk "github.com/BjarneSeger/forskap/sdk/go"
)

// ActionError describes a single execution attempt. Standalone never retries.
type ActionError struct {
	Failure sdk.ActionFailure
}

func (e *ActionError) Error() string {
	switch e.Failure {
	case sdk.Retry:
		return "action was not committed"
	case sdk.Rejected:
		return "action rejected"
	default:
		return "action outcome is uncertain. Check the service before trying again"
	}
}

func (r *localRuntime) action(ctx context.Context, in invocation, data localRow) (commandReply, error) {
	a := in.Command.Action
	s := r.session
	submission := sdk.Submission{ID: rand.Text(), Account: s.Account, SubmittedAt: s.Now, Timezone: s.Timezone}
	payload := in.Args
	if a.Prepare != "" {
		input := sdk.PrepareInput[localRow, localRow]{Args: in.Args, Data: data, Settings: s.Settings, Submission: submission}
		var prepared sdk.PrepareResult[localRow]
		if err := r.call(ctx, "prepare", a.Prepare, input, &prepared); err != nil {
			return commandReply{}, err
		}
		if prepared.Payload == nil || strings.TrimSpace(prepared.Target) == "" {
			return commandReply{}, errors.New("expected action payload object and target")
		}
		payload = prepared.Payload
	}
	if r.private(payload) {
		return commandReply{}, errors.New("credentials are private to execution")
	}
	if s.beforeWrite != nil {
		if err := s.beforeWrite(); err != nil {
			return commandReply{}, err
		}
	}
	input := sdk.ExecuteInput[localRow]{Payload: payload, Submission: submission, Settings: s.Settings, Credentials: s.Credentials}
	var out sdk.ExecuteResult[localRow, any]
	if err := r.call(ctx, "execute", a.Execute, input, &out); err != nil {
		return commandReply{}, err
	}
	switch out.Failure {
	case sdk.Rejected, sdk.Retry:
		return commandReply{}, &ActionError{Failure: out.Failure}
	case "":
	default:
		return commandReply{}, &ActionError{Failure: sdk.Ambiguous}
	}
	reply, err := localResult(out.Result, in.Command.Result)
	if err != nil || out.Result == nil || r.private(out.Result) {
		return commandReply{}, &ActionError{Failure: sdk.Ambiguous}
	}
	if out.Credentials != nil && (s.Renew == nil || s.Renew(out.Credentials) != nil) {
		reply.Warnings = append(reply.Warnings, "Write succeeded but saving renewed credentials failed. Log in again.")
	}
	return reply, nil
}

func (r *localRuntime) private(value any) bool {
	switch value := value.(type) {
	case map[string]any:
		if _, ok := value["credentials"]; ok {
			return true
		}
		for _, c := range r.credentials {
			if _, ok := value[c.Name]; ok && (c.Secret || c.Stored) {
				return true
			}
		}
		for _, v := range value {
			if r.private(v) {
				return true
			}
		}
	case []any:
		for _, v := range value {
			if r.private(v) {
				return true
			}
		}
	}
	return false
}
