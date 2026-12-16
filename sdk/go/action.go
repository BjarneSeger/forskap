package forskap

import (
	"errors"
	"time"
)

type AuthenticateInput struct {
	Credentials map[string]string `json:"credentials"`
	Settings    map[string]any    `json:"settings"`
}

type AuthenticateResult struct {
	Account     string            `json:"account"`
	Credentials map[string]string `json:"credentials"`
}

// Submission stays fixed across attempts, including offline replay.
type Submission struct {
	ID          string    `json:"id"`
	Account     string    `json:"account"`
	SubmittedAt time.Time `json:"submitted_at"`
	Timezone    string    `json:"timezone"`
}

type PrepareInput[A, D any] struct {
	Args       A              `json:"args"`
	Data       D              `json:"data"`
	Settings   map[string]any `json:"settings"`
	Submission Submission     `json:"submission"`
}

type PrepareResult[P any] struct {
	Payload P      `json:"payload"`
	Target  string `json:"target"`
}

type ExecuteInput[P any] struct {
	Payload     P                 `json:"payload"`
	Settings    map[string]any    `json:"settings"`
	Submission  Submission        `json:"submission"`
	Credentials map[string]string `json:"credentials"`
}

type ActionFailure string

const (
	// Retry requires certainty that the write did not commit.
	Retry     ActionFailure = "retry"
	Rejected  ActionFailure = "rejected"
	Ambiguous ActionFailure = "ambiguous"
)

// R is the public result. U holds slices of rows for declared upserts.
type ExecuteResult[R, U any] struct {
	Result      R                 `json:"result"`
	Resources   *U                `json:"resources,omitempty"`
	Credentials map[string]string `json:"credentials,omitempty"`
	Failure     ActionFailure     `json:"failure,omitempty"`
}

// RegisterAction binds a network-free preparation and an execution to the same
// payload type. Omit preparation with RegisterAction[struct{}, struct{}](p, c, nil, execute).
func RegisterAction[A, D, P, R, U any](p *Plugin, c Command,
	prepare func(PrepareInput[A, D]) (PrepareResult[P], error),
	execute func(ExecuteInput[P]) (ExecuteResult[R, U], error),
) {
	a := c.Action
	if a == nil || a.Version == 0 || execute == nil || c.Handler != "" {
		p.err = errors.New("expected a versioned action with an execute handler and no query")
		return
	}
	if (a.Prepare != "") != (prepare != nil) {
		p.err = errors.New("action preparation requires both a name and a handler")
		return
	}
	if prepare != nil {
		p.register("prepare", a.Prepare, typed(prepare))
	}
	p.register("execute", a.Execute, typed(execute))
	registerResult[R](p, c)
}
