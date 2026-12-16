package standalone

import (
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"syscall"

	sdk "github.com/BjarneSeger/forskap/sdk/go"
	"github.com/zalando/go-keyring"
)

// Only nonsecret references live outside the keyring.
type state struct {
	LoginID string `json:"login_id"`
	Binding string `json:"binding,omitempty"`
	Schema  string `json:"schema"`
}

type login struct {
	Version     int               `json:"version"`
	Plugin      string            `json:"plugin"`
	Account     string            `json:"account"`
	Credentials map[string]string `json:"credentials"`
	Generation  string            `json:"generation"`
}

func idString() string {
	var b [16]byte
	rand.Read(b[:])
	return hex.EncodeToString(b[:])
}

func validID(s string) bool {
	_, err := hex.DecodeString(s)
	return len(s) == 32 && err == nil && strings.ToLower(s) == s
}

func stateDir() (string, error) {
	dir := os.Getenv("XDG_STATE_HOME")
	if !filepath.IsAbs(dir) {
		home, err := os.UserHomeDir()
		if err != nil {
			return "", err
		}
		dir = filepath.Join(home, ".local/state")
	}
	return filepath.Join(dir, "forskap", "standalone"), nil
}

func (a *app) path(ext string) string { return filepath.Join(a.dir, a.m.Name+ext) }

func lock(dir, name string) (*os.File, error) {
	if err := os.MkdirAll(dir, 0700); err != nil {
		return nil, err
	}
	f, err := os.OpenFile(filepath.Join(dir, name+".lock"), os.O_CREATE|os.O_RDWR, 0600)
	if err != nil {
		return nil, err
	}
	if err = syscall.Flock(int(f.Fd()), syscall.LOCK_EX); err != nil {
		closeQuietly(f)
		return nil, err
	}
	return f, nil
}

func schema(m sdk.Manifest) string {
	h := sha256.New()
	e := json.NewEncoder(h)
	// Keep the original fingerprint for the default login format.
	if c := m.Compatibility; c != nil && c.Login != 0 {
		_ = e.Encode(c.Login)
	}
	_ = e.Encode(m.Authenticate)
	origins := append([]string{}, m.Origins...)
	slices.Sort(origins)
	_ = e.Encode(origins)
	if len(m.Identity) > 0 {
		fields, _ := m.IdentityFields()
		_ = e.Encode(fields)
	}
	for _, f := range m.Credentials {
		f.Help = ""
		_ = e.Encode(f)
	}
	return hex.EncodeToString(h.Sum(nil))
}

func (a *app) state() (state, error) {
	data, err := os.ReadFile(a.path(".json"))
	if errors.Is(err, os.ErrNotExist) {
		return state{Schema: schema(a.m)}, nil
	}
	if err != nil {
		return state{}, err
	}
	var s state
	if json.Unmarshal(data, &s) != nil || !validID(s.LoginID) || s.Schema != schema(a.m) {
		return state{}, errors.New("invalid login state or changed plugin credentials or origins")
	}
	return s, nil
}

func (a *app) save(s state) error {
	f, err := os.CreateTemp(a.dir, ".link-")
	if err != nil {
		return err
	}
	defer func() { _ = os.Remove(f.Name()) }()
	err = json.NewEncoder(f).Encode(s)
	if closeErr := f.Close(); err == nil {
		err = closeErr
	}
	if err != nil {
		return err
	}
	return os.Rename(f.Name(), a.path(".json"))
}

const servicePrefix = "forskap.shared."

func (a *app) load(id string) (login, error) {
	if id == "" || len(a.m.Credentials) == 0 {
		return login{}, nil
	}
	text, err := keyring.Get(servicePrefix+id, "default")
	if errors.Is(err, keyring.ErrNotFound) {
		return login{}, nil
	}
	if err != nil {
		return login{}, errors.New("cannot read the OS keyring")
	}
	var l login
	if json.Unmarshal([]byte(text), &l) != nil || l.Version != 1 || l.Plugin != a.m.Name || !validID(l.Generation) || strings.TrimSpace(l.Account) == "" || !fieldsMatch(a.m, l.Credentials, a.m.Authenticate != "") {
		return login{}, errors.New("invalid saved login")
	}
	if a.m.Authenticate == "" && account(a.m, l.Credentials) != l.Account {
		return login{}, errors.New("saved login account mismatch")
	}
	return l, nil
}

// The daemon takes the same file lock. A renewal can only replace the
// generation the handler actually used.
func (a *app) update(id, generation string, next *login) error {
	f, err := lock(a.dir, id)
	if err != nil {
		return err
	}
	defer closeQuietly(f)
	current, err := a.load(id)
	if err != nil {
		return err
	}
	if current.Generation != generation {
		return errors.New("login changed while the request was in progress")
	}
	if next == nil {
		if current.Account == "" {
			return nil
		}
		if err := keyring.Delete(servicePrefix+id, "default"); err != nil {
			return errors.New("cannot delete the saved login")
		}
		return nil
	}
	if next.Account == "" || !fieldsMatch(a.m, next.Credentials, a.m.Authenticate != "") {
		return errors.New("invalid login result")
	}
	next.Generation = idString()
	next.Version = 1
	next.Plugin = a.m.Name
	data, err := json.Marshal(next)
	if err != nil {
		return err
	}
	if err = keyring.Set(servicePrefix+id, "default", string(data)); err != nil {
		return fmt.Errorf("cannot save the %s login in the OS keyring", a.m.Name)
	}
	return nil
}
