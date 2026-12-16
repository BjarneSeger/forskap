# forskap

<img src="forskap-cli/packaging/icons/hicolor/scalable/apps/org.thehoster.forskap.svg" alt="" width="96">

A cached GitLab CLI with time-tracking helpers. Formerly `gitlab-trackr` / `tt` —
see [Upgrading from gitlab-trackr](#upgrading-from-gitlab-trackr).

Ever wanted / had to use gitlabs timetracking, but never quite managed to integrate
it into you workflow? Then this is the repo for you! We have:

- [A background daemon that handles auth and caching](forskapd/README.md)
- [A cli to communicate with it and to remind you to track](forskap-cli/README.md)
- [A ready-to-import Go binding for the daemon's varlink interface](clients/go/README.md)

# Quickstart

## 1. Install

Install the `forskap-utils` package (deb, rpm and arch packages plus prebuilt
binaries are on the releases tab). It ships the `forskapd` daemon, the `forskap`
CLI, shell completions, and systemd user units.

On macOS, install with [Homebrew](https://brew.sh). This repository is its own tap:

```sh
brew tap bjarneseger/forskap https://github.com/BjarneSeger/forskap
brew install forskap
```

Starting with the first release after 0.12.0, the formula installs that release's
prebuilt binaries (macOS on Apple silicon, Linux amd64 and arm64) and the shell
completions. Intel Macs are not supported by the formula: it refuses to install there
and points to `brew install --HEAD`, which builds `main` from source.

What each release brings is in the [changelog](CHANGELOG.md). Releases after 1.1.0 are
immutable and attested, so the [GitHub CLI](https://cli.github.com) can check a
download: that it is the file of that release, and that this repository's release
workflow built it.

```sh
gh release verify-asset <tag> <file> --repo BjarneSeger/forskap
gh attestation verify <file> --repo BjarneSeger/forskap
```

## 2. Start the daemon

The daemon is a systemd user unit — enable and start it:

```sh
systemctl enable --now --user forskapd.service
```

With Homebrew it is a service of your user as well, so start it without `sudo`. On
macOS that is a launchd agent, logging to `~/Library/Logs/forskapd.log`:

```sh
brew services start forskap
```

## 3. Log in

```sh
forskap auth login --host gitlab.com
```

forskap needs GitLab 18.4 or newer.

This walks you through creating a personal access token with the appropriate scopes.
Paste it back to the prompt and you are logged in — the token is stored in your
platform's keystore (Secret Service/keyring on Linux, Keychain on macOS), never in a
file.

The suggested scopes include `self_rotate`: with it the daemon replaces the token by a
fresh one shortly before it expires, so a short expiry doesn't mean logging in again
([details](forskapd/README.md#token-rotation)). `forskap auth status` shows when the
token expires and when the daemon rotates it — or why it doesn't, and what a failed
attempt came to.

The daemon keeps working offline: reads serve the local cache, and time you log
while GitLab is unreachable is queued and posted once it reconnects.

## 4. Get reminded to track

```sh
forskap time hook YOUR_SHELL >> YOUR_SHELL_RC    # bash, zsh, fish or nu
```

The hook fires a prompt at regular intervals asking what you were working on, with a
list of your assigned issues to pick from.

## 5. Everyday use

```sh
forskap issue list              # your assigned issues, straight from the cache
forskap mr list                 # your open merge requests
forskap issue view 42           # what the cache knows about issue #42
forskap issue open 42           # open it in the browser (and count the open)
forskap mr close 7 -p team/api  # close merge request !7 of that project
forskap issue create Fix the login -p team/api   # file an issue, assigned to you
forskap search oauth token      # cached search; issues/MRs you open often rank first
forskap epic open 5             # open epic &5 in the browser (GitLab Premium and up)
forskap time log 42 1h30m       # log time on issue #42
forskap time log '!42' 1h30m    # ... on merge request !42 (or: forskap time log 42 1h30m --mr)
forskap time history            # what you tracked recently (including queued entries)
forskap activity --days 30      # what you did on GitLab: pushes, comments, opened and merged items
forskap queue list              # writes waiting to be sent, and the ones that failed for good; `retry`/`dismiss` those
forskap sync refresh            # drop the cache and fetch again; a terminal sees how far that is
forskap sync jobs               # what the background sync runs now, next, and what failed
forskap status                  # is anything not working? daemon, login, sync, failed writes
```

`forskap issue` and `forskap mr` share their verbs (`list`, `view`, `open`, `close`, `assign`,
`unassign`) and take the number shown in GitLab. The project is looked up in the
cache; when a number exists in several projects, name one with `-p`, as full path
or numeric ID. `forskap issue create <title> -p <project>` files a new issue
(`--label`, `--epic`, `--no-assign`); it always names its project, and unlike the
other writes it is not queued while GitLab is unreachable: it fails, so nothing is
created behind your back later. On a terminal with `$VISUAL` or `$EDITOR` set, its
description is written in that editor, starting from one of the project's issue
templates (`.gitlab/issue_templates/`, cached by the daemon) if it has any:
`--template <name>` names one up front, `--no-edit` skips the editor,
`--description <text>` gives the text as is. `forskap epic` has `view` and `open`; epics belong to a group, so an
ambiguous number takes `-g`. Commands that print data take `-o json` or `-o yaml`.
On a terminal the text output colours state words, headings, item numbers, paths
and confirmations and dims URLs, timestamps and hints; `--color always|never`
overrules that, and `NO_COLOR` is honoured.
`forskap sync jobs`, `forskap queue list` and `forskap status` take `-w`/`--watch [SECS]`
to redraw their text view every SECS seconds (2 by default) until Ctrl-C; while the
daemon is away the watch shows the error and keeps trying.

`forskap sync jobs` puts the jobs that are done for good (a fetched avatar per
project) on one line per kind, and does the same for the jobs GitLab refuses for good
(`unavailable`: a project's merge requests or boards switched off, epics without GitLab
Premium; the daemon asks again once a day); `-a`/`--all` lists each, with GitLab's
answer. A running job says how far it is: `for 8s · 400/1000 (full)` is 400 of the
1000 rows GitLab announced, in a full run rather than a delta; `400/?` where GitLab
announced no total. A job whose turn has come and that still doesn't run says what it
waits for: `needs a session` (why there is none stands above the table),
`after the pause` of a rate limit, `after project/7/issues` (one job per project at a
time), `when a slot is free`; `in 40s (startup)` is a job the daemon's start spreads
out.

A write made while GitLab is away is queued, and the command says so: `queued 1h on
#42` instead of `logged 1h on #42`, with a line that it is not sent yet.
`forskap queue list` shows what waits, oldest first, each write with what it waits
for — `waits for a GitLab session` (why there is none stands above the list),
`after an earlier write to it`, `failed 3 times: …; next try in 4m` — above the
writes that failed for good. `-o json` is one object, `{"queued": […], "failures":
[…]}` (it was the array of failures before 1.3), with `paused_until` while a rate
limit holds the queue.

`forskap sync refresh` replies once the daemon has fetched the assigned lists and
the history again. Where it couldn't, a second line says what is missing and why —
`not synced again: no GitLab session: …`, a rate limit's pause, the job whose fetch
failed, or `still syncing …` when the refill takes longer than the daemon waits —
so a cleared cache is not taken for a fresh one.

`forskap status` is the first thing to run when forskap seems off. It checks that the
daemon answers (and runs the CLI's version), that it is logged in to GitLab, that no
sync job fails, hangs or is left waiting, and that no queued write failed for good.
Each check comes out `ok`, `warning` or `error`; the exit status is non-zero only when
one is an error, so a script or a shell prompt can call it too. Without a GitLab
session it says how the daemon stands: since when, whether it gets one by itself —
it reconnects to a GitLab it can't reach, and waits for a keychain that is locked,
as one is when the daemon starts before you log in — what its attempts came to and
when the next one comes. Those two are warnings; what takes a `forskap auth login`
is an error.

## Experimental source plugins

[Build and inspect a Go plugin](forskap-cli/README.md#local-plugins-experimental-v0) locally with the CLI. Start the daemon to install it.
Try the [example](plugins/example/internal/example/plugin.go) without credentials.
The [v0 design](docs/plugins/design.md) and [Go SDK](sdk/go/README.md)
describe how to add a source. See [distribution](docs/plugins/distribution.md) for
local and OCI updates. Varlink 1.4 exposes discovery and invocation.
The [standalone prototype](sdk/go/README.md#standalone-cli) builds a native
Go CLI from the same commands and can link it to forskapd later.

## Config

The CLI config lives at the path shown by `forskap config path`; get an annotated default
with `forskap config template`. The daemon reads its own config — see
[forskapd/README.md](forskapd/README.md#configuration).

# Scripting and integrating

Script `forskap` itself, or talk to the daemon's varlink socket directly — the interface
is documented in [the interface docs](forskapd/docs/varlink_interface.md) and
available as the [`forskap-api`](forskap-api/README.md) Rust crate or the
[Go binding](clients/go/README.md).

To try a client without an account, or in CI, `forskapd --dry-run` serves a demo
account from a temporary directory and touches nothing real (no keychain, no GitLab,
not your daemon's data); it prints its socket's address for `FORSKAPD_SOCKET`
([details](forskapd/README.md#dry-run)).

## Noctalia launcher

[`forskap/`](forskap/README.md) is a
[noctalia-shell](https://noctalia.dev) launcher provider: type `/gl <query>` to find a
project, `/gl i <query>`, `mr`, `e`, `g` or `all` to search issues, merge requests, epics,
groups or everything through `forskap search`, and activate a result to open it in the
browser via `forskap issue open` / `forskap mr open` / `forskap epic open` — which also counts
the open, so the things you visit most float to the top (and `/gl` on its own lists them).
Results show the avatar of their project. This repository doubles as a noctalia plugin
source (`catalog.toml`):

```sh
noctalia msg plugins source add forskap git https://github.com/BjarneSeger/forskap
noctalia msg plugins enable thehoster/forskap
```

## GNOME Shell, KRunner, COSMIC and rofi

`forskap integration search-provider` serves the same search to GNOME Shell's overview search, to
KRunner (Plasma 6) over D-Bus and to COSMIC's launcher as a
[pop-launcher](https://github.com/pop-os/launcher) plugin. The session bus starts the D-Bus
service on demand and it exits again when idle; COSMIC's launcher runs the plugin while it is
open. Picking a result opens it in the browser and counts the open like `forskap issue open`.
Plain text finds projects (`api`); `i oauth`, `mr oauth`, `e`, `g`, `#42` or `!42` pick
another kind and `all oauth` searches everything. Results show the avatar of their
project, where it has one.

The deb/rpm/arch package installs the registration files (the plugin under
`/etc/pop-launcher/plugins/forskap`). From a `cargo install`, write them yourself — GNOME
Shell only reads providers from `$XDG_DATA_DIRS`, so this needs root (`sudo` does not search
`~/.cargo/bin`, hence the explicit path):

```sh
sudo "$(which forskap)" integration search-provider install            # /usr/local/share, /etc/pop-launcher
forskap integration search-provider install --prefix ~/.local/share    # KRunner and COSMIC only, no root
```

Then reload the bus (`busctl --user call org.freedesktop.DBus /org/freedesktop/DBus
org.freedesktop.DBus ReloadConfig`), log out and in for GNOME Shell, `kquitapp6 krunner`
for Plasma, or `pkill cosmic-launcher` for COSMIC (its session restarts the launcher). To
answer only searches that start with a word, like the `/gl` prefix, set
`search_provider.trigger_word = "gl"` in `forskap config path` (KRunner reads it at startup;
`install` writes it into the COSMIC plugin, where `gl …` then shows GitLab results alone and
`?` lists `gl`, so run `install` again after changing it).

rofi needs no files, only a mode that runs the provider:

```sh
rofi -show forskap -modes "forskap:forskap integration search-provider rofi --"
```

or, in `config.rasi`, `modes: "drun,run,forskap:forskap integration search-provider rofi --";`
(and `display-forskap: "GitLab";` for the prompt). The closing `--` keeps typed text like `-h`
from being read as an option. It lists every project and the frequently opened items, which
rofi filters as you type; Ctrl+Enter (or Enter, when no row matches) searches the typed text
instead, read as above (`i oauth`, `#42`), except that plain text searches everything: the
projects are all listed already. Avatars show with `show-icons: true`. The trigger word
doesn't apply.

# Upgrading from gitlab-trackr

The project was renamed: `gitlab-trackrd` is now `forskapd`, `tt` is `forskap`, the
package is `forskap-utils` (it replaces `gitlab-trackr-utils`).

Config, cache, queued writes and the login move over on the first start. What is left
to do by hand:

```sh
systemctl disable --now --user gitlab-trackrd.service gitlab-trackrd.socket
systemctl enable --now --user forskapd.socket
```

- The package keeps a `tt` symlink, so installed shell hooks keep working; re-run
  `forskap time hook YOUR_SHELL` to get the new snippet.
- After a `cargo install`, run `forskap integration search-provider install` again; it
  removes the old registration files.
- noctalia: add the source again and enable `thehoster/forskap`.
- Varlink clients: the interface is now `org.thehoster.forskapd`, the Go module
  `github.com/BjarneSeger/forskap/clients/go`.
- `GITLAB_TRACKRD_SOCKET` and `GITLAB_TRACKRD_LOG` are still read; prefer
  `FORSKAPD_SOCKET` and `FORSKAPD_LOG`.

# License

The daemon, the CLI and the noctalia plugin are licensed under
[GPL-3.0-only](LICENSE). The [`forskap-api`](forskap-api/README.md) crate and the
[Go binding](clients/go/README.md) are licensed under either Apache-2.0 or MIT, at
your option; both directories carry the two license texts.
