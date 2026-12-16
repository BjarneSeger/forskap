# forskap-cli
A CLI for GitLab and installed plugins, served from the cache of `forskapd`.

Besides issues, merge requests and search, forskap integrates time tracking into your
workflow by regularly asking you what you worked on, in the terminal.

# Setup

## Installation
Prebuilt binaries are available in the releases and packages are built for debian,
rpm and arch.
After installing the package, make sure to enable the systemd socket:

```sh
systemctl enable --now --user forskapd.socket
```

On macOS, install with [Homebrew](https://brew.sh) from the tap in this repository
(daemon included) and run the daemon as a service. Starting with the first release
after 0.12.0, the formula installs prebuilt binaries for macOS on Apple silicon and
Linux (amd64, arm64); Intel Macs are not supported by the formula:

```sh
brew tap bjarneseger/forskap https://github.com/BjarneSeger/forskap
brew install forskap
brew services start forskap
```

Then run

```sh
forskap time hook <SHELL>
```

to get the snippet to add to your respective shellrc. After that, you will be asked
after 30 minutes when the next cli prompt should appear what you are working on, 
with a list of assigned issues.

### Local plugins (experimental v0)

From the repository root, build the [example plugin](../plugins/example/internal/example/plugin.go)
with upstream Go. Build and file inspection work without `forskapd`.

**Build trusted sources only.** The CLI runs the Go program natively with
your permissions to get its manifest, including any package initialization.
It then compiles for `wasip1/wasm` and embeds the validated manifest.

```sh
(cd plugins/example && forskap plugin build . -o /tmp/example.wasm)
forskap plugin inspect /tmp/example.wasm
```

If you already have a raw WASI command exporting `_start()` and `memory`,
package it with a plain v0 manifest. The [Go SDK](../sdk/go/README.md)
returns one from `p.Describe()`. The `inspect -o json` report wraps the
manifest in `descriptor` alongside the artifact's `revision`. Packaging and
file inspection execute no plugin code and need neither Go nor a daemon.

```sh
forskap plugin package raw.wasm --manifest manifest.json -o /tmp/example.wasm
forskap plugin inspect /tmp/example.wasm -o json
```

Build defaults to the current Go package. Both commands that produce Wasm
default to `NAME.wasm` in the current directory and refuse to overwrite it
unless you specify `-o FILE`.

Start `forskapd` to install, inspect by name and use the plugin.

```sh
forskap plugin install /tmp/example.wasm
forskap plugin list
forskap plugin inspect example -o json
forskap example --help
forskap example list
```

Installation shows the digest, network origins and credential fields,
including the previous grants on replacement. Review any
[state compatibility changes](../docs/plugins/distribution.md#state-compatibility)
before confirming. With `--yes`, incompatible data stays isolated and old
writes stay suspended. You may need to log in again. Use this flag only
for trusted artifacts and grants. Enabled commands appear in help and
completion immediately.

The example needs no credentials. For plugins that do, use
`forskap auth login NAME` to enter the declared credentials. For scripts,
`forskap auth login NAME --credentials-stdin` reads one JSON object keyed by
credential name from stdin. The daemon stores credentials in the OS keychain.
Use `forskap auth logout NAME` to clear them. Omitting the plugin selects GitLab.

- `forskap plugin disable example` suspends the plugin. Resume with
  `forskap plugin enable example`.
- `forskap plugin update example` reviews the configured file or OCI
  artifact. `forskap plugin rollback example` restores the previous build.
  See [distribution](../docs/plugins/distribution.md) for automatic updates.
- `forskap plugin remove example` asks separately about deleting cached
  data, credentials and queued actions. With `--yes`, it keeps data and
  credentials unless you specify `--purge` or `--credentials`. If actions
  remain, also specify `--queue keep` or `--queue discard`.
- `forskap sync jobs` and `forskap status` show plugin jobs and failures in
  text mode. Unfiltered `forskap search QUERY` includes matching plugin
  records. JSON and YAML add a `plugins` array only when there are hits.

### Completions
Out of the box, completions are installed for fish, zsh, bash and nushell
(0.108 or newer). They are dynamic: the shell asks `forskap` on every Tab, so
besides commands and flags it completes what the daemon has cached — issue and
merge request numbers (the item you last logged time on, then your assigned
ones, then the ones you opened before), epic numbers (the ones you opened
before), and project and group paths for `--project` and `--group`. fish, zsh
and nushell show the title and project or group next to each number; bash only
the numbers. Plugins can suggest values and complete fields from their cache.
Without a running daemon you still get built-in commands and flags.

If you didn't install the package, register them from your shell's rc file:

```sh
source <(COMPLETE=bash forskap)     # ~/.bashrc
source <(COMPLETE=zsh forskap)      # ~/.zshrc, after compinit
COMPLETE=fish forskap | source      # ~/.config/fish/config.fish
```

Nushell can't source a command's output at startup, so there the script is
saved once (and again after an update of `forskap`):

```nu
COMPLETE=nushell forskap | save -f ($nu.user-autoload-dirs | first | path join forskap.nu)
```

In nushell this takes precedence over an external completer such as carapace,
which keeps completing everything else.

For carapace in any other shell, the package ships a spec that makes it ask
`forskap` as well, through carapace's `jj` bridge (tested with carapace 1.8).
carapace reads no system-wide specs, so link it from
`/usr/share/carapace/specs/forskap.yaml` to
`~/.config/carapace/specs/forskap.yaml`, or skip the file and run
`carapace --choice forskap/jj@bridge`. carapace sorts the candidates by name
instead of keeping the order above.

### Ambiguous numbers
`forskap issue` / `forskap mr` and `forskap time log` take the number alone and find
the project themselves. If the number exists in several projects, a picker
lists them by project and title; Esc cancels. When not run from a terminal (scripts,
pipes, launchers) this stays an error asking for `--project`.

`forskap epic` does the same across groups, with `--group`.

### Is it working?
`forskap status` checks the whole setup in one go: whether the daemon answers
on its socket and runs the same version as the CLI, whether it is logged in to
GitLab (and how long the token lasts), whether sync jobs fail, hang or are left
waiting, and whether queued writes failed for good. Each check is `ok`,
`warning` or `error` — or `skipped`, when the daemon can't be reached at all —
with a line on what to do. `-o json` gives the same as a document with the
numbers behind it, and `-w` keeps redrawing it.

A sync job GitLab refuses for good — a project with its merge requests or boards
switched off, epics without GitLab Premium — is no failure: the daemon calls it
unavailable once GitLab refused it three times in a row (epics: once), asks again
once a day, and `forskap status` only notes it under an `ok` sync check (`-o json`
lists it under `unavailable`). Against a daemon older than this, such jobs still
count as failing, the epics excepted.

Without a session the session check says how the daemon stands — `No session for
3m; 5 attempts, the latest failed: …; next in 32s.` — and whether there is anything
to do: a GitLab it can't reach and a keychain that is still locked (the daemon
started before the login) end by themselves and are warnings. With one it says when
the token is rotated or why not, and warns while a rotated token hasn't reached the
keychain. The queue check notes how many writes wait to be sent.

The exit status is non-zero only when a check is an error: an unreachable or
stuck daemon, a login that needs `forskap auth login`, a sync job that hangs.
Warnings, like a sync job GitLab keeps failing or a rate limit pause, exit zero,
so `forskap status >/dev/null || …` in a script or prompt fires only when
something is broken.

### Colour
On a terminal the text output colours by role: state words (`opened`, `merged`, a
sync job's `running`, a check's `warning`, …), headings and titles, item numbers
(`#42`, `!7`, `&5`), project and group paths, the verb of a confirmation
(`logged`, `closed`, `wrote`), an activity's verb, warnings (a rate-limit pause, a
token about to expire); URLs, timestamps, labels and hints are dimmed.
Only the escape codes are added: pipes, scripts and launchers get the same text
plain, and `--output json` is never coloured. `--color always` or `--color never` overrules that on any command;
`NO_COLOR` turns it off and `CLICOLOR_FORCE` on.

## Config
The config lives at `$XDG_CONFIG_HOME/` or `$HOME/.config/` under
`forskap/config.toml` (on macOS: `~/Library/Application Support/forskap/config.toml`).
You can run `forskap config path` to see what it 
resolves to on your system. To get a sample config, run

```sh
forskap config template
# Save the default config
# forskap config template > $(forskap config path)
```
