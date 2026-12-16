package standalone

import (
	"errors"
	"strings"
	"testing"

	sdk "github.com/BjarneSeger/forskap/sdk/go"
)

func importManifest() sdk.Manifest {
	return sdk.Manifest{
		Name: "demo", Origins: []string{"https://example.test"},
		Credentials: []sdk.Credential{{Name: "userid"}, {Name: "password", Secret: true}},
		Imports: []sdk.CredentialImport{{
			Name: "legacy-tool", Service: "legacy-tool",
			Lookup:       &sdk.KeyringEntry{Service: "legacy-tool-userid", Account: "default"},
			AccountField: "userid", ValueField: "password",
		}},
	}
}

func TestImportConsent(t *testing.T) {
	for _, tc := range []struct {
		input    string
		reads    int
		approved bool
	}{
		{"\n", 0, false},
		{"lookup\n\n", 1, false},
		{"manual\n*\nimport\n", 0, false},
		{"manual\ndemo\nimport\n", 1, true},
		{"lookup\npreview\n", 2, false},
		{"lookup\npreview\nimport\n", 2, true},
	} {
		t.Run(tc.input, func(t *testing.T) {
			var output strings.Builder
			calls := 0
			read := func(service, account string) (string, error) {
				calls++
				switch {
				case service == "legacy-tool-userid" && account == "default":
					return "demo", nil
				case service == "legacy-tool" && account == "demo":
					return "private-value", nil
				default:
					t.Fatal("unexpected keyring read")
					return "", nil
				}
			}
			values, err := reviewImport(importManifest(), "legacy-tool", true, strings.NewReader(tc.input), &output, read)
			if calls != tc.reads || (err == nil) != tc.approved || (values != nil) != tc.approved {
				t.Fatalf("unexpected result after %d reads", calls)
			}
			if tc.approved && (values["userid"] != "demo" || values["password"] != "private-value" || len(values) != 2) {
				t.Fatal("incorrect mapping")
			}
			if strings.Contains(output.String(), "private-value") {
				t.Fatal("secret shown during review")
			}
			if strings.Contains(tc.input, "preview") {
				for _, text := range []string{"demo", "password  present, hidden", "background sync", "https://example.test"} {
					if !strings.Contains(output.String(), text) {
						t.Errorf("missing %q", text)
					}
				}
			}
		})
	}
}

func TestImportReadFailure(t *testing.T) {
	m := importManifest()
	m.Imports[0].Lookup = nil
	m.Imports[0].Account = "demo"
	var out strings.Builder
	calls := 0
	read := func(service, account string) (string, error) {
		calls++
		return "", errors.New("locked, private-detail")
	}
	for _, name := range []string{"unknown", "legacy-tool"} {
		values, err := reviewImport(m, name, false, strings.NewReader("import\n"), &out, read)
		if values != nil || err == nil || strings.Contains(err.Error()+out.String(), "private-detail") {
			t.Fatal("expected redacted read failure")
		}
	}
	if calls != 1 {
		t.Fatal("unexpected keyring reads")
	}
}
