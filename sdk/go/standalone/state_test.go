package standalone

import (
	"encoding/json"
	"errors"
	"os"
	"strings"
	"testing"

	sdk "github.com/BjarneSeger/forskap/sdk/go"
	"github.com/zalando/go-keyring"
)

func TestStateAndStaleRenewal(t *testing.T) {
	keyring.MockInit()
	a := app{dir: t.TempDir(), m: sdk.Manifest{Name: "sample", Authenticate: "login", Credentials: []sdk.Credential{{Name: "jwt", Secret: true, Stored: true}}}}
	s, err := a.state()
	if err != nil {
		t.Fatal(err)
	}
	s.LoginID = idString()
	s.Binding = "pinned"
	if err := a.save(s); err != nil {
		t.Fatal(err)
	}
	fresh := func(token string) *login {
		return &login{Account: "alice", Credentials: map[string]string{"jwt": token}}
	}
	if err := a.update(s.LoginID, "", fresh("first-token")); err != nil {
		t.Fatal(err)
	}
	saved, err := a.load(s.LoginID)
	if err != nil || saved.Account != "alice" {
		t.Fatal("missing account", err)
	}
	if err := a.update(s.LoginID, saved.Generation, fresh("second-token")); err != nil {
		t.Fatal(err)
	}
	if err := a.update(s.LoginID, saved.Generation, fresh("late-token")); err == nil {
		t.Fatal("replaced a newer login")
	}
	current, err := a.load(s.LoginID)
	if err != nil || current.Credentials["jwt"] != "second-token" {
		t.Fatal("rotation failed", err)
	}
	if err := a.update(s.LoginID, current.Generation, nil); err != nil {
		t.Fatal(err)
	}
	if err := a.update(s.LoginID, current.Generation, fresh("late-token")); err == nil {
		t.Fatal("restored a logged-out session")
	}
	raw, err := os.ReadFile(a.path(".json"))
	if err != nil || strings.Contains(string(raw), "token") || strings.Contains(string(raw), "alice") {
		t.Fatal("secret or account on disk", err)
	}
	a.m.Compatibility = &sdk.Compatibility{Cache: 1, Queue: 2}
	if _, err := a.state(); err != nil {
		t.Fatal("cache or queue version invalidated login", err)
	}
	a.m.Compatibility.Login = 1
	if _, err := a.state(); err == nil {
		t.Fatal("accepted changed login format")
	}
	a.m.Compatibility = nil
	a.m.Origins = []string{"https://changed.example"}
	if _, err := a.state(); err == nil {
		t.Fatal("accepted changed origins")
	}
}

func TestPendingLinkBlocksExecution(t *testing.T) {
	a := app{dir: t.TempDir(), m: sdk.Manifest{Name: "sample"}}
	if err := a.save(state{LoginID: idString(), Schema: schema(a.m), Binding: pending}); err != nil {
		t.Fatal(err)
	}
	for _, direct := range []bool{false, true} {
		_, err := a.invoke(t.Context(), invocation{Standalone: direct})
		if err == nil || !strings.Contains(err.Error(), "link incomplete") {
			t.Fatalf("unexpected routing: %v", err)
		}
	}
}

func TestLogoutDuringPreparation(t *testing.T) {
	keyring.MockInit()
	p := sdk.New(sdk.Manifest{Name: "sample", Credentials: []sdk.Credential{{Name: "user"}}})
	a := app{dir: t.TempDir(), plugin: p}
	id := idString()
	initial := login{Account: "alice", Credentials: map[string]string{"user": "alice"}}
	cmd := sdk.Command{Path: []string{"submit"}, Action: &sdk.Action{Version: 1, Prepare: "prepare", Execute: "execute"}}
	sdk.RegisterAction(p, cmd, func(sdk.PrepareInput[struct{}, struct{}]) (sdk.PrepareResult[struct{}], error) {
		return sdk.PrepareResult[struct{}]{Target: "a"}, a.update(id, initial.Generation, nil)
	}, func(sdk.ExecuteInput[struct{}]) (sdk.ExecuteResult[struct{}, struct{}], error) {
		t.Fatal("executed after logout")
		return sdk.ExecuteResult[struct{}, struct{}]{}, errors.New("unexpected execution")
	})
	var err error
	a.m, err = p.Describe()
	if err != nil {
		t.Fatal(err)
	}
	if err = a.save(state{LoginID: id, Schema: schema(a.m)}); err != nil {
		t.Fatal(err)
	}
	if err = a.update(id, "", &initial); err != nil {
		t.Fatal(err)
	}
	_, err = a.invoke(t.Context(), invocation{Standalone: true, Command: a.m.Commands[0]})
	if err == nil || !strings.Contains(err.Error(), "login changed") {
		t.Fatalf("unexpected result: %v", err)
	}
}

func TestIdentityVectors(t *testing.T) {
	m := sdk.Manifest{Credentials: []sdk.Credential{{Name: "user"}, {Name: "password", Secret: true}, {Name: "tenant"}}}
	for _, fields := range [][]string{nil, {"tenant", "tenant"}, {"password"}, {"unknown"}} {
		m.Identity = fields
		if _, err := sdk.New(m).Describe(); err == nil {
			t.Fatalf("accepted %v", fields)
		}
	}
	m.Identity = []string{"tenant", "user"}
	raw, err := os.ReadFile("../testdata/identities.json")
	if err != nil {
		t.Fatal(err)
	}
	var cases []struct{ Tenant, User, ID string }
	if err = json.Unmarshal(raw, &cases); err != nil {
		t.Fatal(err)
	}
	for _, c := range cases {
		got := account(m, map[string]string{"tenant": c.Tenant, "user": c.User, "password": "secret"})
		if got != c.ID {
			t.Fatalf("got %q, want %q", got, c.ID)
		}
	}
}

func TestLinkRequiresSameDaemonBindingAndKey(t *testing.T) {
	s := state{Binding: "a", LoginID: "one"}
	info := linkInfo{Binding: "a", LoginID: "one", Guard: "pin"}
	if !matchesLink(s, info) {
		t.Fatal("expected current link")
	}
	for _, other := range []linkInfo{{}, {Binding: "b", LoginID: "one", Guard: "pin"}, {Binding: "a", LoginID: "two", Guard: "pin"}} {
		if matchesLink(s, other) {
			t.Fatal("accepted different daemon or key")
		}
	}
}
