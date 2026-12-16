package standalone

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"strings"

	sdk "github.com/BjarneSeger/forskap/sdk/go"
	"github.com/spf13/cobra"
	"golang.org/x/term"
)

func fieldsMatch(m sdk.Manifest, values map[string]string, stored bool) bool {
	n := 0
	for _, c := range m.Credentials {
		if c.Stored == stored {
			if strings.TrimSpace(values[c.Name]) == "" {
				return false
			}
			n++
		}
	}
	return n > 0 && len(values) == n
}

func account(m sdk.Manifest, credentials map[string]string) string {
	fields, err := m.IdentityFields()
	if err != nil {
		return ""
	}
	if len(fields) == 1 {
		return credentials[fields[0]]
	}
	if len(fields) > 1 {
		escape := strings.NewReplacer("%", "%25", ",", "%2C", "=", "%3D")
		for i, k := range fields {
			fields[i] = k + "=" + escape.Replace(credentials[k])
		}
		return strings.Join(fields, ",")
	}
	// Token-only accounts use the daemon's SHA-256 of compact JSON.
	var buf bytes.Buffer
	enc := json.NewEncoder(&buf)
	enc.SetEscapeHTML(false)
	_ = enc.Encode(credentials)
	return fmt.Sprintf("%x", sha256.Sum256(bytes.TrimSpace(buf.Bytes())))
}

func (a *app) authenticate(ctx context.Context, values map[string]string) (login, error) {
	if !fieldsMatch(a.m, values, false) {
		return login{}, errors.New("expected exactly the declared login fields")
	}
	if a.m.Authenticate == "" {
		return login{Account: account(a.m, values), Credentials: values}, nil
	}
	var verified sdk.AuthenticateResult
	r := localRuntime{plugin: a.plugin}
	err := r.call(ctx, "authenticate", a.m.Authenticate, sdk.AuthenticateInput{Credentials: values, Settings: a.settings()}, &verified)
	if err != nil {
		return login{}, err
	}
	if strings.TrimSpace(verified.Account) == "" || !fieldsMatch(a.m, verified.Credentials, true) {
		return login{}, errors.New("invalid plugin authentication result")
	}
	return login{Account: verified.Account, Credentials: verified.Credentials}, nil
}

func (a *app) promptCredentials() (map[string]string, error) {
	values := map[string]string{}
	for _, f := range a.m.Credentials {
		if f.Stored {
			continue
		}
		label := plain(f.Help) + " "
		if !f.Secret {
			value, err := question(label)
			if err != nil {
				return nil, err
			}
			values[f.Name] = value
			continue
		}
		if !interactive() {
			return nil, errors.New("login requires a terminal or --credentials-stdin")
		}
		fmt.Fprint(os.Stderr, label)
		value, err := term.ReadPassword(int(os.Stdin.Fd()))
		fmt.Fprintln(os.Stderr)
		if err != nil {
			return nil, err
		}
		values[f.Name] = string(value)
	}
	return values, nil
}

func (a *app) auth() *cobra.Command {
	group := &cobra.Command{Use: "auth", Short: "Manage the OS keyring login"}
	var recipe string
	var stdin bool
	loginCmd := a.management("login", "Save a login in the OS keyring", func(ctx context.Context, s state) error {
		return a.changeLogin(ctx, s, false, stdin, recipe)
	})
	loginCmd.Flags().BoolVar(&stdin, "credentials-stdin", false, "Read a JSON credentials object from stdin")
	if len(a.m.Imports) > 0 {
		names := []string{}
		for _, r := range a.m.Imports {
			names = append(names, r.Name)
		}
		loginCmd.Flags().StringVar(&recipe, "from", "", "Review and import from "+strings.Join(names, ", "))
		loginCmd.PreRunE = func(c *cobra.Command, _ []string) error {
			if c.Flags().Changed("from") && recipe == "" {
				return errors.New("expected an import recipe")
			}
			return nil
		}
		loginCmd.MarkFlagsMutuallyExclusive("from", "credentials-stdin")
	}
	group.AddCommand(loginCmd, a.management("logout", "Remove the active login", func(ctx context.Context, s state) error {
		return a.changeLogin(ctx, s, true, false, "")
	}))
	return group
}

func (a *app) changeLogin(ctx context.Context, s state, logout, stdin bool, recipe string) error {
	if recipe != "" && !interactive() {
		return errors.New("import requires an interactive terminal")
	}
	var info linkInfo
	var current login
	var err error
	shared := s.Binding != ""
	if shared {
		c, err := dial(ctx)
		if err != nil {
			return err
		}
		defer closeQuietly(c)
		info, err = a.inspect(ctx, c, nil)
		if err != nil {
			return err
		}
		if info.Binding != s.Binding {
			return errors.New("integration changed, check integration status")
		}
		if err = a.destination(ctx, info); err != nil {
			return err
		}
		fmt.Fprintln(os.Stderr, "This changes the shared login for the standalone CLI and forskapd.")
	} else {
		current, err = a.load(s.LoginID)
		if err != nil {
			return err
		}
		info.Account = current.Account
	}
	if logout {
		if shared {
			if err = confirm("Log out both clients?"); err != nil {
				return err
			}
			_, err = a.manage(ctx, "logout", map[string]string{"guard": info.Guard})
			return err
		}
		if current.Account == "" {
			return nil
		}
		return a.update(s.LoginID, current.Generation, nil)
	}
	if info.Account != "" {
		if err = confirm(fmt.Sprintf("Replace the login for %q?", info.Account)); err != nil {
			return err
		}
	}
	var values map[string]string
	switch {
	case recipe != "":
		values, err = importCredentials(a.m, recipe, shared)
	case stdin:
		if json.NewDecoder(os.Stdin).Decode(&values) != nil {
			return errors.New("invalid credentials JSON")
		}
	default:
		values, err = a.promptCredentials()
	}
	if err != nil {
		return err
	}
	if !fieldsMatch(a.m, values, false) {
		return errors.New("invalid credential fields")
	}
	if shared {
		_, err = a.manage(ctx, "login", map[string]any{"guard": info.Guard, "credentials": values})
	} else {
		next, e := a.authenticate(ctx, values)
		if e != nil {
			return errors.New("plugin login failed")
		}
		if s.LoginID == "" {
			s.LoginID = idString()
			if err = a.save(s); err != nil {
				return err
			}
		}
		err = a.update(s.LoginID, current.Generation, &next)
	}
	if err != nil {
		if recipe != "" {
			return errors.New("import login failed, check the destination before retrying")
		}
		return err
	}
	if a.m.Authenticate == "" {
		fmt.Fprintln(os.Stderr, "Login saved. Credentials will be checked on first use.")
	} else {
		fmt.Fprintln(os.Stderr, "Login verified and saved.")
	}
	return nil
}
