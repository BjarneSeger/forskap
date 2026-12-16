package standalone

import (
	"bufio"
	"errors"
	"fmt"
	"io"
	"os"
	"runtime"
	"strings"
	"unicode/utf8"

	sdk "github.com/BjarneSeger/forskap/sdk/go"
	"golang.org/x/term"
)

var (
	errImportCancelled = errors.New("import cancelled")
	errImportSource    = errors.New("legacy keyring entry missing, locked, ambiguous or unreadable")
)

func importCredentials(m sdk.Manifest, recipe string, shared bool) (map[string]string, error) {
	if runtime.GOOS != "linux" {
		return nil, errors.New("legacy import requires Linux Secret Service")
	}
	if !term.IsTerminal(int(os.Stdin.Fd())) || !term.IsTerminal(int(os.Stderr.Fd())) {
		return nil, errors.New("import requires an interactive terminal")
	}
	return reviewImport(m, recipe, shared, os.Stdin, os.Stderr, readLegacy)
}

func reviewImport(m sdk.Manifest, recipe string, shared bool, in io.Reader, out io.Writer, read func(string, string) (string, error)) (map[string]string, error) {
	if err := m.ValidateImports(); err != nil {
		return nil, err
	}
	var r sdk.CredentialImport
	for _, candidate := range m.Imports {
		if candidate.Name == recipe {
			r = candidate
			break
		}
	}
	if r.Name == "" {
		return nil, errors.New("unknown keyring import recipe")
	}

	scanner := bufio.NewScanner(in)
	var review strings.Builder
	ask := func(prompt string) string {
		_, err := fmt.Fprint(out, review.String(), prompt, " ")
		review.Reset()
		if err != nil || !scanner.Scan() {
			return ""
		}
		return scanner.Text()
	}
	fmt.Fprintf(&review, "Import into %q from the OS keyring?\n", m.Name)
	if shared {
		review.WriteString("The standalone CLI and forskapd will share this login, including background sync.\n")
	} else {
		review.WriteString("Standalone only. Sharing with forskapd requires linking later.\n")
	}
	fmt.Fprintf(&review, "Network  %q\n", m.Origins)

	account := r.Account
	if l := r.Lookup; l != nil {
		fmt.Fprintf(&review, "Lookup   %q, account %q\n", l.Service, l.Account)
		switch ask("Type lookup to read and display the account, or manual to enter it [cancel]") {
		case "lookup":
			value, err := read(l.Service, l.Account)
			if err != nil || !sdk.ValidImportAccount(value) {
				return nil, errImportSource
			}
			account = value
		case "manual":
		default:
			return nil, errImportCancelled
		}
	}
	if account == "" {
		account = ask("Enter the keyring account [cancel]")
		if !sdk.ValidImportAccount(account) {
			return nil, errImportCancelled
		}
	}
	fmt.Fprintf(&review, "Source   %q, account %q\n", r.Service, account)
	if r.AccountField != "" {
		fmt.Fprintf(&review, "Selected account -> %s\n", r.AccountField)
	}
	fmt.Fprintf(&review, "Keyring secret -> %s\n", r.ValueField)
	action := ask("Type preview for a local read or import to log in [cancel]")
	if action != "preview" && action != "import" {
		return nil, errImportCancelled
	}
	value, err := read(r.Service, account)
	if err != nil || strings.TrimSpace(value) == "" || !utf8.ValidString(value) {
		return nil, errImportSource
	}
	if action == "preview" {
		if r.AccountField != "" {
			fmt.Fprintf(&review, "%s  %q (selected account)\n", r.AccountField, account)
		}
		fmt.Fprintf(&review, "%s  present, hidden\nNo data has been sent to the plugin or service.\n", r.ValueField)
		if ask("Type import to log in [cancel]") != "import" {
			return nil, errImportCancelled
		}
	}
	fields := map[string]string{r.ValueField: value}
	if r.AccountField != "" {
		fields[r.AccountField] = account
	}
	return fields, nil
}
