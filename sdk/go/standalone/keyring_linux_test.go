package standalone

import (
	"os"
	"testing"

	sdk "github.com/BjarneSeger/forskap/sdk/go"
	"github.com/zalando/go-keyring"
)

// Called by forskapd's shared_interop test inside a private D-Bus session.
func TestSecretServicePeer(t *testing.T) {
	id := os.Getenv("FORSKAP_TEST_LOGIN_ID")
	if !validID(id) {
		t.Skip("requires isolated Secret Service")
	}
	dir, err := stateDir()
	if err != nil {
		t.Fatal(err)
	}
	a := app{dir: dir, m: sdk.Manifest{Name: "fixture", Authenticate: "login", Credentials: []sdk.Credential{{Name: "jwt", Secret: true, Stored: true}}}}
	l, err := a.load(id)
	if err != nil {
		t.Fatal(err)
	}
	switch os.Getenv("FORSKAP_TEST_STEP") {
	case "create", "deleted":
		if l.Account != "" {
			t.Fatal("expected an empty keyring")
		}
		if os.Getenv("FORSKAP_TEST_STEP") == "deleted" {
			return
		}
		if err := keyring.Set("legacy-"+id, "alice", "fixture-password"); err != nil {
			t.Fatal(err)
		}
		if value, err := readLegacy("legacy-"+id, "alice"); err != nil || value != "fixture-password" {
			t.Fatal("legacy entry unreadable", err)
		}
	case "rotate", "logout":
		if l.Account != "alice" || l.Credentials["jwt"] != "from-rust" {
			t.Fatal("unexpected Rust login")
		}
		if os.Getenv("FORSKAP_TEST_STEP") == "logout" {
			if err := a.update(id, l.Generation, nil); err != nil {
				t.Fatal(err)
			}
			return
		}
	default:
		t.Fatal("unknown step")
	}
	if err := a.update(id, l.Generation, &login{Account: "alice", Credentials: map[string]string{"jwt": "from-go"}}); err != nil {
		t.Fatal(err)
	}
}
