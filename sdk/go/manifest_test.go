package forskap

import "testing"

func TestValidateImports(t *testing.T) {
	m := Manifest{Credentials: []Credential{{Name: "userid"}, {Name: "password", Secret: true}, {Name: "token", Stored: true, Secret: true}}}
	r := CredentialImport{Name: "legacy", Service: "example.cli", ValueField: "password", AccountField: "userid"}
	for _, account := range []string{"", "dev+test@example.com"} {
		r.Account = account
		m.Imports = []CredentialImport{r}
		if err := m.ValidateImports(); err != nil {
			t.Fatal(err)
		}
	}
	r.Account = ""
	r.Lookup = &KeyringEntry{Service: "legacy-user", Account: "default"}
	m.Imports = []CredentialImport{r}
	if err := m.ValidateImports(); err != nil {
		t.Fatal(err)
	}
	for name, change := range map[string]func(*CredentialImport){
		"wildcard":          func(r *CredentialImport) { r.Service = "legacy*" },
		"shell":             func(r *CredentialImport) { r.Service = "$(cmd)" },
		"file":              func(r *CredentialImport) { r.Service = "/tmp/key" },
		"reserved":          func(r *CredentialImport) { r.Service = "Forskapd.plugin.id" },
		"reserved lookup":   func(r *CredentialImport) { r.Lookup.Service = "gitlab-trackrd" },
		"wildcard lookup":   func(r *CredentialImport) { r.Lookup.Account = "?" },
		"ambiguous":         func(r *CredentialImport) { r.Account = "default" },
		"missing field":     func(r *CredentialImport) { r.AccountField = "" },
		"stored output":     func(r *CredentialImport) { r.ValueField = "token" },
		"secret as account": func(r *CredentialImport) { r.ValueField, r.AccountField = "userid", "password" },
	} {
		t.Run(name, func(t *testing.T) {
			bad, lookup := r, *r.Lookup
			bad.Lookup = &lookup
			change(&bad)
			m.Imports = []CredentialImport{bad}
			if m.ValidateImports() == nil {
				t.Fatal("accepted invalid import")
			}
		})
	}
	m.Imports = []CredentialImport{r, r}
	if m.ValidateImports() == nil {
		t.Fatal("accepted duplicate recipe")
	}
	m.Imports = []CredentialImport{r}
	m.Credentials[2].Name = "password"
	if m.ValidateImports() == nil {
		t.Fatal("accepted a stored output shadowing a login field")
	}
}
