// Package forskap declares and serves v0 source plugins.
package forskap

import (
	"errors"
	"maps"
	"slices"
	"strings"
)

const Protocol = "v0"

type Manifest struct {
	Protocol      string             `json:"protocol"`
	Name          string             `json:"name"`
	Version       string             `json:"version"`
	Compatibility *Compatibility     `json:"compatibility,omitempty"`
	About         string             `json:"about"`
	Origins       []string           `json:"origins,omitempty"`
	Credentials   []Credential       `json:"credentials,omitempty"`
	Identity      []string           `json:"identity,omitempty"`
	Imports       []CredentialImport `json:"imports,omitempty"`
	Authenticate  string             `json:"authenticate,omitempty"`
	Resources     []Resource         `json:"resources,omitempty"`
	Jobs          []Job              `json:"jobs,omitempty"`
	Commands      []Command          `json:"commands,omitempty"`
	Settings      map[string]Setting `json:"settings,omitempty"`
}

// Compatibility identifies persisted formats across major releases (minor before 1.0).
// Equal, nonzero Cache and Queue values allow reuse. Change Login when the
// verifier changes the meaning of credentials without changing their fields.
type Compatibility struct {
	Cache uint32 `json:"cache,omitempty"`
	Queue uint32 `json:"queue,omitempty"`
	Login uint32 `json:"login,omitempty"`
}

// IdentityFields returns the canonical field order for a direct login.
func (m Manifest) IdentityFields() ([]string, error) {
	visible := map[string]bool{}
	for _, field := range m.Credentials {
		if !field.Secret && !field.Stored {
			visible[field.Name] = true
		}
	}
	fields := slices.Clone(m.Identity)
	if len(fields) == 0 && m.Authenticate == "" {
		if len(visible) > 1 {
			return nil, errors.New("declare identity for multiple nonsecret login fields")
		}
		for name := range visible {
			fields = append(fields, name)
		}
	}
	for _, name := range fields {
		if m.Authenticate != "" || !visible[name] {
			return nil, errors.New("identity requires distinct nonsecret direct login fields")
		}
		delete(visible, name)
	}
	slices.Sort(fields)
	return fields, nil
}

type Credential struct {
	Name   string `json:"name"`
	Help   string `json:"help"`
	Secret bool   `json:"secret,omitempty"`
	Stored bool   `json:"stored,omitempty"`
}

// CredentialImport reads one secret. An empty Account prompts for an ID,
// optionally discovered through a separately approved Lookup.
type CredentialImport struct {
	Name         string        `json:"name"`
	Service      string        `json:"service"`
	Account      string        `json:"account,omitempty"`
	Lookup       *KeyringEntry `json:"lookup,omitempty"`
	AccountField string        `json:"account_field,omitempty"`
	ValueField   string        `json:"value_field"`
}

type KeyringEntry struct {
	Service string `json:"service"`
	Account string `json:"account"`
}

func importName(s, extra string) bool {
	if len(s) == 0 || len(s) > 256 {
		return false
	}
	for i, c := range s {
		alphanumeric := c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' || c >= '0' && c <= '9'
		if !alphanumeric && (i == 0 || !strings.ContainsRune("-_"+extra, c)) {
			return false
		}
	}
	return true
}

func importService(s string) bool {
	name := strings.ToLower(s)
	return importName(s, ".") && !strings.Contains(name, "forskap") && !strings.Contains(name, "gitlab-trackrd")
}

func ValidImportAccount(s string) bool { return importName(s, ".@+") }

func (m Manifest) ValidateImports() error {
	if len(m.Imports) == 0 {
		return nil
	}
	invalid := errors.New("invalid keyring import recipe or login field mapping")
	credentials := make(map[string]bool)
	inputs := make(map[string]bool)
	for _, c := range m.Credentials {
		if !importName(c.Name, "") || credentials[c.Name] {
			return invalid
		}
		credentials[c.Name] = true
		if !c.Stored {
			inputs[c.Name] = c.Secret
		}
	}
	seen := make(map[string]bool)
	for _, r := range m.Imports {
		if !importName(r.Name, "") || seen[r.Name] || !importService(r.Service) ||
			r.Account != "" && (!ValidImportAccount(r.Account) || r.Lookup != nil) {
			return invalid
		}
		seen[r.Name] = true
		if l := r.Lookup; l != nil && (!importService(l.Service) || !ValidImportAccount(l.Account)) {
			return invalid
		}
		// A non-secret value could become the public account ID.
		fields := map[string]bool{r.ValueField: true}
		if r.AccountField != "" {
			fields[r.AccountField] = false
		}
		if r.AccountField == r.ValueField || !maps.Equal(fields, inputs) {
			return invalid
		}
	}
	return nil
}

type Setting struct {
	Help    string `json:"help"`
	Default any    `json:"default"`
}

type Resource struct {
	Name    string            `json:"name"`
	Keys    []string          `json:"keys,omitempty"`
	Fields  map[string]string `json:"fields"`
	Version uint32            `json:"version"`
	Search  []string          `json:"search,omitempty"`
}

type Job struct {
	Name                string   `json:"name"`
	Handler             string   `json:"handler"`
	IntervalSecs        uint64   `json:"interval_secs"`
	StaleAfterSecs      uint64   `json:"stale_after_secs,omitempty"`
	RetentionSecs       uint64   `json:"retention_secs,omitempty"`
	FullIntervalSecs    uint64   `json:"full_interval_secs,omitempty"`
	WindowDays          uint32   `json:"window_days,omitempty"`
	RecentDays          uint32   `json:"recent_days,omitempty"`
	HistoryIntervalSecs uint64   `json:"history_interval_secs,omitempty"`
	MaxDays             uint32   `json:"max_days,omitempty"`
	Foreach             string   `json:"foreach,omitempty"`
	Outputs             []Output `json:"outputs"`
}

type Output struct {
	Resource  string `json:"resource"`
	Mode      string `json:"mode"`
	DateField string `json:"date_field,omitempty"`
}

type Command struct {
	SchemaVersion uint32            `json:"schema_version"`
	Action        *Action           `json:"action,omitempty"`
	Path          []string          `json:"path"`
	About         string            `json:"about"`
	Arguments     []Argument        `json:"arguments,omitempty"`
	Handler       string            `json:"handler,omitempty"`
	Inputs        []Input           `json:"inputs,omitempty"`
	AccountArg    string            `json:"account_arg"`
	RangeArg      string            `json:"range_arg,omitempty"`
	Widgets       []Widget          `json:"widgets,omitempty"`
	Result        map[string]string `json:"result,omitempty"`
}

type Action struct {
	Prepare    string   `json:"prepare,omitempty"`
	Execute    string   `json:"execute"`
	Version    uint32   `json:"version"`
	Queue      bool     `json:"queue,omitempty"`
	Idempotent bool     `json:"idempotent,omitempty"`
	Refresh    []string `json:"refresh,omitempty"`
	Upsert     []string `json:"upsert,omitempty"`
}

type Argument struct {
	Name        string   `json:"name"`
	Long        string   `json:"long,omitempty"`
	Help        string   `json:"help"`
	Value       string   `json:"value,omitempty"`
	Default     *string  `json:"default,omitempty"`
	Required    bool     `json:"required,omitempty"`
	Conflicts   string   `json:"conflicts,omitempty"`
	Suggestions []string `json:"suggestions,omitempty"`
	Completion  string   `json:"completion,omitempty"`
}

type Input struct {
	Name       string   `json:"name"`
	Resource   string   `json:"resource"`
	Single     bool     `json:"single,omitempty"`
	Field      string   `json:"field,omitempty"`
	Filters    []Filter `json:"filters,omitempty"`
	OrderBy    string   `json:"order_by,omitempty"`
	Descending bool     `json:"descending,omitempty"`
	Limit      uint32   `json:"limit,omitempty"`
}

type Filter struct {
	Field string `json:"field"`
	Op    string `json:"op"`
	Value any    `json:"value"`
}

type Widget struct {
	Kind     string   `json:"kind"`
	Label    string   `json:"label,omitempty"`
	Field    string   `json:"field,omitempty"`
	Format   string   `json:"format,omitempty"`
	Columns  []Column `json:"columns,omitempty"`
	Children []Widget `json:"children,omitempty"`
}

type Column struct {
	Label  string `json:"label"`
	Field  string `json:"field"`
	Format string `json:"format,omitempty"`
}
