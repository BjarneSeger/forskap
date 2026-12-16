package standalone

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/cookiejar"
	"os"
	"slices"
	"time"

	sdk "github.com/BjarneSeger/forskap/sdk/go"
	"github.com/spf13/cobra"
	"golang.org/x/term"
)

// Read-only handles and completed RPCs have no buffered writes to flush.
func closeQuietly(c io.Closer) { _ = c.Close() }

type app struct {
	m        sdk.Manifest
	plugin   *sdk.Plugin
	dir      string
	artifact []byte
}

// Option configures the native CLI.
type Option func(*app)

// WithArtifact offers the embedded Wasm module during integration enable.
func WithArtifact(wasm []byte) Option { return func(a *app) { a.artifact = wasm } }

// Run builds the CLI from the same factory used by the Wasm entry point.
func Run(factory func(http.RoundTripper) *sdk.Plugin, opts ...Option) error {
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Minute)
	defer cancel()
	jar, _ := cookiejar.New(nil)
	t := &transport{ctx: ctx, jar: jar}
	a := &app{plugin: factory(t)}
	m, err := a.plugin.Describe()
	if err != nil {
		return err
	}
	a.m = m
	t.origins = m.Origins
	for _, opt := range opts {
		opt(a)
	}
	root, err := command(m, a.invoke)
	if err != nil {
		return err
	}
	root.AddCommand(a.integration())
	if len(m.Credentials) > 0 {
		root.AddCommand(a.auth())
	}
	root.PersistentPreRunE = func(c *cobra.Command, args []string) error {
		dir, err := stateDir()
		a.dir = dir
		return err
	}
	return root.ExecuteContext(ctx)
}

// Native plugins run as the user. Restrict the injected transport to the
// declared origins, including on redirects.
type transport struct {
	ctx     context.Context
	origins []string
	jar     http.CookieJar
}

func (t *transport) RoundTrip(req *http.Request) (*http.Response, error) {
	u := req.URL
	if u.Scheme != "https" || u.User != nil || !slices.Contains(t.origins, "https://"+u.Host) || req.Host != "" && req.Host != u.Host {
		if req.Body != nil {
			closeQuietly(req.Body)
		}
		return nil, errors.New("request outside the plugin's declared HTTPS origins")
	}
	r := req.Clone(t.ctx)
	for _, c := range t.jar.Cookies(u) {
		r.AddCookie(c)
	}
	resp, err := http.DefaultTransport.RoundTrip(r)
	if err == nil {
		t.jar.SetCookies(u, resp.Cookies())
	}
	return resp, err
}

func (a *app) settings() map[string]any {
	settings := map[string]any{}
	for k, v := range a.m.Settings {
		settings[k] = v.Default
	}
	return settings
}

func (a *app) invoke(ctx context.Context, in invocation) (commandReply, error) {
	s, err := a.state()
	if err != nil {
		return commandReply{}, err
	}
	if s.Binding == pending {
		return commandReply{}, errors.New("link incomplete, run integration enable to recover or integration disable to detach")
	}
	if s.Binding != "" && !in.Standalone {
		return a.remote(ctx, s, in)
	}
	if in.RequireDaemon || in.Offline {
		return commandReply{}, fmt.Errorf("enable integration with %s integration enable first", a.m.Name)
	}
	l, err := a.load(s.LoginID)
	if err != nil {
		return commandReply{}, err
	}
	if len(a.m.Credentials) > 0 && l.Account == "" {
		return commandReply{}, fmt.Errorf("login required, run %s auth login", a.m.Name)
	}
	session := localSession{Account: l.Account, Credentials: l.Credentials, Settings: a.settings(), Now: time.Now()}
	session.beforeWrite = func() error {
		if latest, err := a.state(); err != nil || latest != s {
			return errors.New("integration changed during preparation")
		}
		if current, err := a.load(s.LoginID); err != nil || current.Generation != l.Generation {
			return errors.New("login changed or became unavailable during preparation")
		}
		return nil
	}
	session.Renew = func(values map[string]string) error {
		if a.m.Authenticate == "" || l.Account == "" {
			return errors.New("unexpected credential renewal")
		}
		next := login{Account: l.Account, Credentials: values}
		return a.update(s.LoginID, l.Generation, &next)
	}
	reply, err := local(ctx, a.plugin, in, session)
	if err == nil && s.Binding == "" && !in.Standalone && in.Output == "text" && interactive() && term.IsTerminal(int(os.Stdout.Fd())) {
		a.hint(ctx)
	}
	return reply, err
}
