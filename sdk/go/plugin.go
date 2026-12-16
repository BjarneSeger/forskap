package forskap

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
)

type FetchInput struct {
	Account     string            `json:"account"`
	Credentials map[string]string `json:"credentials"`
	Settings    map[string]any    `json:"settings"`
	Now         string            `json:"now"`
	Timezone    string            `json:"timezone"`
	First       Date              `json:"first"`
	Last        Date              `json:"last"`
	Full        bool              `json:"full"`
	LastSuccess uint64            `json:"last_success"`
	Checkpoint  json.RawMessage   `json:"checkpoint"`
	Parent      json.RawMessage   `json:"parent"`
}

// R is a struct with a slice of rows per output resource.
type FetchResult[R any] struct {
	Resources  R              `json:"resources"`
	Deletes    map[string]any `json:"deletes,omitempty"`
	Checkpoint any            `json:"checkpoint"`
}

type QueryInput[A, D any] struct {
	Args     A              `json:"args"`
	Data     D              `json:"data"`
	Settings map[string]any `json:"settings"`
}

const maxMessage = 8 << 20

type handler func(json.RawMessage) (any, error)

type Plugin struct {
	manifest Manifest
	handlers map[route]handler
	legacy   handler
	err      error
}

type route struct{ operation, name string }

func New(m Manifest) *Plugin {
	m.Protocol = Protocol
	commands := m.Commands
	m.Commands = nil
	p := &Plugin{manifest: m, handlers: make(map[route]handler)}
	for _, c := range commands {
		p.addCommand(c)
	}
	return p
}

func (p *Plugin) addCommand(c Command) {
	if c.SchemaVersion == 0 {
		c.SchemaVersion = 1
	}
	p.manifest.Commands = append(p.manifest.Commands, c)
}

// RegisterResource derives the schema, treating supplied Fields as overrides.
func RegisterResource[T any](p *Plugin, r Resource) {
	fields, err := Fields[T](r.Fields)
	if err != nil {
		p.err = err
		return
	}
	r.Fields = fields
	p.manifest.Resources = append(p.manifest.Resources, r)
}

func RegisterFetch[R any](p *Plugin, j Job, fetch func(FetchInput) (FetchResult[R], error)) {
	if j.Handler == "" {
		j.Handler = j.Name
	}
	if err := checkOutputs[R](j); err != nil {
		p.err = err
		return
	}
	p.register("fetch", j.Handler, typed(fetch))
	p.manifest.Jobs = append(p.manifest.Jobs, j)
}

func RegisterQuery[A, D, R any](p *Plugin, c Command, query func(QueryInput[A, D]) (R, error)) {
	p.register("query", c.Handler, typed(query))
	registerResult[R](p, c)
}

func registerResult[R any](p *Plugin, c Command) {
	fields, err := Fields[R](c.Result)
	if err != nil {
		p.err = err
		return
	}
	c.Result = fields
	p.addCommand(c)
}

func RegisterAuthenticate[I, O any](p *Plugin, name string, authenticate func(I) (O, error)) {
	if current := p.manifest.Authenticate; current != "" && current != name {
		p.err = errors.New("conflicting authentication handlers")
		return
	}
	p.manifest.Authenticate = name
	p.register("authenticate", name, typed(authenticate))
}

// RegisterLegacy accepts unversioned provider requests during migration.
func RegisterLegacy[I, O any](p *Plugin, handle func(I) (O, error)) {
	p.legacy = typed(handle)
}

func (p *Plugin) register(operation, name string, h handler) {
	key := route{operation, name}
	if h == nil {
		p.err = fmt.Errorf("nil %s handler %q", operation, name)
		return
	}
	if name == "" || p.handlers[key] != nil {
		p.err = fmt.Errorf("empty or duplicate %s handler %q", operation, name)
		return
	}
	p.handlers[key] = h
}

func typed[I, O any](f func(I) (O, error)) handler {
	if f == nil {
		return nil
	}
	return func(raw json.RawMessage) (any, error) {
		var in I
		d := json.NewDecoder(bytes.NewReader(raw))
		d.UseNumber()
		if err := d.Decode(&in); err != nil {
			return nil, errors.New("invalid handler input")
		}
		result, err := f(in)
		if err != nil {
			return nil, err
		}
		return result, nil
	}
}

// Describe checks handler registration and returns the plain v0 manifest.
// The CLI validates the full schema when building or packaging.
func (p *Plugin) Describe() (Manifest, error) {
	if p.err != nil {
		return Manifest{}, p.err
	}
	require := func(operation, name string) error {
		if p.handlers[route{operation, name}] == nil {
			return fmt.Errorf("no registered %s handler %q", operation, name)
		}
		return nil
	}
	m := p.manifest
	for _, j := range m.Jobs {
		if max(j.MaxDays, j.WindowDays, j.RecentDays) > 3660 {
			return Manifest{}, fmt.Errorf("sync window for %s exceeds 3660 days", j.Name)
		}
	}
	if _, err := m.IdentityFields(); err != nil {
		return Manifest{}, err
	}
	if err := m.ValidateImports(); err != nil {
		return Manifest{}, err
	}
	if m.Authenticate != "" {
		if err := require("authenticate", m.Authenticate); err != nil {
			return Manifest{}, err
		}
	}
	for _, j := range m.Jobs {
		if err := require("fetch", j.Handler); err != nil {
			return Manifest{}, fmt.Errorf("job %q: %w", j.Name, err)
		}
	}
	for _, c := range m.Commands {
		if c.Handler != "" {
			if err := require("query", c.Handler); err != nil {
				return Manifest{}, fmt.Errorf("command %v: %w", c.Path, err)
			}
		}
		if a := c.Action; a != nil {
			if a.Prepare != "" {
				if err := require("prepare", a.Prepare); err != nil {
					return Manifest{}, fmt.Errorf("command %v: %w", c.Path, err)
				}
			}
			if err := require("execute", a.Execute); err != nil {
				return Manifest{}, fmt.Errorf("command %v: %w", c.Path, err)
			}
		}
	}
	return m, nil
}

// Dispatch runs one invocation without requiring WASI.
func (p *Plugin) Dispatch(raw json.RawMessage) (any, error) {
	if p.err != nil {
		return nil, p.err
	}
	var req struct {
		Protocol  string          `json:"protocol"`
		Operation string          `json:"operation"`
		Handler   string          `json:"handler"`
		Input     json.RawMessage `json:"input"`
	}
	raw = bytes.TrimSpace(raw)
	if len(raw) == 0 || raw[0] != '{' || json.Unmarshal(raw, &req) != nil {
		return nil, errors.New("invalid plugin request")
	}
	if p.legacy != nil && req.Protocol == "" && req.Operation == "" && req.Handler == "" && req.Input == nil {
		return p.legacy(raw)
	}
	if req.Protocol != Protocol {
		return nil, errors.New("unsupported plugin protocol")
	}
	if req.Operation == "describe" {
		return p.Describe()
	}
	h := p.handlers[route{req.Operation, req.Handler}]
	if h == nil {
		return nil, errors.New("unknown plugin operation or handler")
	}
	if len(req.Input) == 0 || req.Input[0] != '{' {
		return nil, errors.New("expected a plugin input object")
	}
	return h(req.Input)
}

func (p *Plugin) Serve() { serve(p.Dispatch) }

// Serve handles one JSON invocation. Handler errors should be safe to display.
func Serve[I, O any](handle func(I) (O, error)) {
	serve(typed(handle))
}

func serve(handle handler) {
	if err := run(os.Stdin, os.Stdout, handle); err != nil {
		os.Exit(1)
	}
}

func run(in io.Reader, out io.Writer, handle handler) error {
	raw, err := io.ReadAll(io.LimitReader(in, maxMessage+1))
	if err != nil {
		return err
	}
	var result any
	switch {
	case len(raw) > maxMessage:
		err = errors.New("plugin request exceeds 8 MiB")
	case json.Valid(raw):
		result, err = handle(raw)
	default:
		err = errors.New("invalid JSON request")
	}
	if err == nil {
		data, marshalErr := json.Marshal(map[string]any{"result": result})
		switch {
		case marshalErr != nil:
			err = errors.New("cannot encode plugin result")
		case len(data) > maxMessage:
			err = errors.New("plugin result exceeds 8 MiB")
		default:
			_, err = out.Write(data)
			return err
		}
	}
	if len(err.Error()) > 4096 {
		err = errors.New("plugin error exceeds 4 KiB")
	}
	return json.NewEncoder(out).Encode(map[string]string{"error": err.Error()})
}
