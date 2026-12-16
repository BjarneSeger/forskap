package standalone

import (
	"bufio"
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"time"

	client "github.com/BjarneSeger/forskap/clients/go"
	"github.com/spf13/cobra"
	"golang.org/x/term"
)

func interactive() bool {
	return term.IsTerminal(int(os.Stdin.Fd())) && term.IsTerminal(int(os.Stderr.Fd()))
}

func question(prompt string) (string, error) {
	if !interactive() {
		return "", errors.New("an interactive terminal is required")
	}
	fmt.Fprint(os.Stderr, prompt+" ")
	line, err := bufio.NewReader(os.Stdin).ReadString('\n')
	return strings.TrimSpace(line), err
}

func confirm(prompt string) error {
	answer, err := question(prompt + " [y/N]")
	if err != nil {
		return err
	}
	if strings.EqualFold(answer, "y") || strings.EqualFold(answer, "yes") {
		return nil
	}
	return errors.New("cancelled")
}

func missing(err error) bool {
	var e *client.PluginError
	return errors.As(err, &e) && e.Code == client.PluginUnknownPlugin
}

func (a *app) hint(ctx context.Context) {
	path := a.path(".hint")
	if _, err := os.Stat(path); !errors.Is(err, os.ErrNotExist) {
		return
	}
	ctx, cancel := context.WithTimeout(ctx, 250*time.Millisecond)
	defer cancel()
	c, err := dial(ctx)
	if err != nil {
		return
	}
	defer closeQuietly(c)
	info, err := a.inspect(ctx, c, nil)
	if err != nil {
		if !missing(err) || len(a.artifact) == 0 {
			return
		}
	} else if info.Binding != "" || a.destination(ctx, info) != nil {
		return
	}
	if os.MkdirAll(a.dir, 0700) != nil {
		return
	}
	f, err := os.OpenFile(path, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0600)
	if err != nil {
		return
	}
	if err := f.Close(); err != nil {
		return
	}
	fmt.Fprintf(os.Stderr, "Enable background sync and offline access with %s integration enable.\n", a.m.Name)
}

func (a *app) install(ctx context.Context) (err error) {
	if len(a.artifact) == 0 {
		return errors.New("install the Wasm plugin with forskap plugin install first")
	}
	dir, err := os.MkdirTemp("", "forskap-")
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, os.RemoveAll(dir)) }()
	path := filepath.Join(dir, a.m.Name+".wasm")
	if err := os.WriteFile(path, a.artifact, 0600); err != nil {
		return err
	}
	cmd := exec.CommandContext(ctx, "forskap", "plugin", "install", path)
	cmd.Stdin, cmd.Stdout, cmd.Stderr = os.Stdin, os.Stdout, os.Stderr
	return cmd.Run()
}

type operation func(context.Context, state) error

func (a *app) management(name, about string, fn operation) *cobra.Command {
	return a.lockedCommand(name, about, func(ctx context.Context) error {
		s, err := a.state()
		if err != nil {
			return err
		}
		return fn(ctx, s)
	})
}

func (a *app) lockedCommand(name, about string, fn func(context.Context) error) *cobra.Command {
	return &cobra.Command{Use: name, Short: about, Args: cobra.NoArgs, RunE: func(c *cobra.Command, _ []string) error {
		for _, flag := range []string{"offline", "refresh", "standalone", "require-daemon"} {
			if c.Flags().Changed(flag) {
				return fmt.Errorf("--%s applies only to plugin commands", flag)
			}
		}
		f, err := lock(a.dir, "plugin-"+a.m.Name)
		if err != nil {
			return err
		}
		defer closeQuietly(f)
		return fn(c.Context())
	}}
}

// Recovery must work even when the previous schema cannot be loaded.
func (a *app) reset(context.Context) error {
	if err := confirm("Start with a fresh private login? The previous login and any daemon link will remain untouched."); err != nil {
		return err
	}
	return a.save(state{LoginID: idString(), Schema: schema(a.m)})
}

func (a *app) integration() *cobra.Command {
	group := &cobra.Command{Use: "integration", Short: "Manage background sync with forskapd"}
	group.AddCommand(a.management("enable", "Link to the installed plugin", a.enable),
		a.lockedCommand("reset", "Recover with a fresh private login", a.reset),
		a.management("disable", "Detach forskapd and retain the standalone login", a.disable),
		a.management("status", "Show the current connection", a.status))
	return group
}

func (a *app) status(ctx context.Context, s state) error {
	if s.Binding == "" {
		fmt.Println("Standalone")
		return nil
	}
	info, err := a.manage(ctx, "link_info", struct{}{})
	if err != nil {
		return err
	}
	if !matchesLink(s, info) {
		return errors.New("link changed or incomplete, check integration enable or disable")
	}
	fmt.Printf("Linked to %s (%s), account %q\n", a.m.Name, info.Revision, info.Account)
	return nil
}

func (a *app) enable(ctx context.Context, s state) error {
	if !interactive() {
		return errors.New("linking requires an interactive terminal")
	}
	if runtime.GOOS != "linux" && len(a.m.Credentials) != 0 {
		return errors.New("shared login requires Linux Secret Service")
	}
	c, err := dial(ctx)
	if err != nil {
		return err
	}
	defer closeQuietly(c)
	info, err := a.inspect(ctx, c, nil)
	if missing(err) && s.Binding == "" {
		if err := a.install(ctx); err != nil {
			return err
		}
		info, err = a.inspect(ctx, c, nil)
	}
	if err != nil {
		return err
	}
	if err = a.destination(ctx, info); err != nil {
		return err
	}
	if info.Binding != "" {
		if s.Binding == info.Binding {
			return a.status(ctx, s)
		}
		if s.Binding == pending && info.LoginID == s.LoginID {
			s.Binding = info.Binding
			return a.save(s)
		}
		return errors.New("the plugin already has a different link")
	}
	if s.Binding != "" {
		return errors.New("previous link is inactive, run integration disable first")
	}
	l, err := a.load(s.LoginID)
	if err != nil {
		return err
	}
	fmt.Fprintf(os.Stderr, "Link %s to forskapd (%s)?\nNetwork %q\n", a.m.Name, info.Revision, info.Network)
	prefer, account := "none", ""
	switch {
	case l.Account != "" && info.Account != "":
		fmt.Fprintf(os.Stderr, "Standalone account %q, daemon account %q. The other login will be retained.\n", l.Account, info.Account)
		prefer, err = question("Which login should both clients use? [standalone/daemon/cancel]")
		if err != nil {
			return err
		}
		if prefer != "daemon" && prefer != "standalone" {
			return errors.New("cancelled")
		}
	case l.Account != "":
		prefer = "standalone"
	case info.Account != "":
		prefer = "daemon"
	}
	if prefer == "standalone" {
		account = l.Account
	}
	if prefer == "daemon" {
		account = info.Account
	}
	if len(a.m.Credentials) > 0 {
		if account != "" {
			fmt.Fprintf(os.Stderr, "Both clients and background sync will use account %q.\n", account)
		} else {
			fmt.Fprintln(os.Stderr, "Both clients and background sync will share the next login.")
		}
	}
	if err = confirm("Enable integration?"); err != nil {
		return err
	}
	if prefer == "daemon" || s.LoginID == "" {
		s.LoginID = idString()
	}
	// Record intent first. If the reply is lost, never silently run locally.
	s.Binding = pending
	if err = a.save(s); err != nil {
		return err
	}
	linked, err := a.manage(ctx, "link", map[string]string{"guard": info.Guard, "login_id": s.LoginID, "prefer": prefer, "account": account})
	if err != nil {
		return fmt.Errorf("link incomplete, check integration status: %w", err)
	}
	if !matchesLink(s, linked) || linked.Account != account {
		return errors.New("unexpected link response")
	}
	s.Binding = linked.Binding
	return a.save(s)
}

const pending = "link-in-progress"

func (a *app) disable(ctx context.Context, s state) error {
	if s.Binding == "" {
		return nil
	}
	info, err := a.manage(ctx, "link_info", struct{}{})
	if err != nil && !missing(err) {
		return err
	}
	if !matchesLink(s, info) {
		return errors.New("no matching link on this daemon, select the original daemon or use integration reset for a fresh login")
	}
	if err = confirm("Detach forskapd and retain the standalone login?"); err != nil {
		return err
	}
	if _, err = a.manage(ctx, "unlink", map[string]string{"guard": info.Guard}); err != nil {
		return err
	}
	s.Binding = ""
	return a.save(s)
}

func matchesLink(s state, info linkInfo) bool {
	return info.Guard != "" && info.Binding != "" && info.LoginID == s.LoginID && (s.Binding == pending || s.Binding == info.Binding)
}
