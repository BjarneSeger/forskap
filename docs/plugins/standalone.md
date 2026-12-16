# Standalone Go CLIs

**Experimental v0 implementation.** [Plugin design](design.md) · [Go SDK](../../sdk/go/README.md)

Ship a native CLI and an ordinary Wasm plugin from one Go definition.
Users can start with `example list` and keep that command after enabling
background sync. The daemon also exposes `forskap example list`,
search and public Varlink calls.

## Try the prototype

Build the [example CLI](../../sdk/go/README.md#standalone-cli) with Go 1.27.
The example includes native and embedded build recipes.
Use the matching daemon build for linking. The prototype uses the existing
Varlink IDL. The [RC invocation contract](design.md#rc-invocation-contract)
will change structured output for both backends. Direct execution always
returns a result. Only the daemon can return a queue receipt.

- The native frontend supports static completion, full replacement snapshots,
  one level of dependent jobs, date windows, immediate writes, and the sample
  widgets. Local settings use manifest defaults and the system time zone.
  Incremental jobs, persisted caches and queued writes require forskapd.
- Shared credentials and legacy import require Linux Secret Service. The
  frontend stores nonsecret link metadata in the XDG state directory under
  `forskap/standalone`. While linked, login and logout go through the daemon.
  Direct reads and writes can use the shared entry during an outage.
- If a link reply is lost, repeat `integration enable` to recover an approved
  binding or use `integration disable` to detach. A pending link blocks
  execution. Detaching requires the original binding. If the daemon is gone
  or the credential schema changed, use `integration reset` to start with a
  fresh private login. The old daemon and keyring entry remain untouched.
- The private `link_info` action returns a guard that covers artifact revision,
  installation, login, binding and permissions. Public `InvokePlugin` accepts
  that guard in the existing revision field, so the daemon checks the reviewed
  state again at dispatch. Plain artifact revisions still work for other clients.

## One command tree

Use Go 1.27 for the standalone frontend. Keep Cobra, [cli-kit](https://github.com/mittwald/cli-kit)
and the [Go Varlink client](../../clients/go/README.md) out of the Wasm
entry point. A separate SDK package is sufficient. There is no requirement
to preserve Go 1.24 for new SDK releases.

Both entry points construct the same plugin with an injected HTTP transport.
The Wasm entry point still calls `Serve()` and answers the native build-time
`describe` request. The standalone entry point uses `Describe()` to build
the Cobra tree. Build the Wasm file first when embedding it in the native
executable. Keep the two entry points in separate Go packages to avoid a
circular build.

- Derive paths, arguments, defaults, conflicts, suggestions and widgets from
  the manifest. Check collisions with Cobra's built-ins and SDK commands.
- Parse once. Both backends return structured results and warnings to the
  same renderer. Use cli-kit for tables, structured output and terminal
  behavior. Keep warnings on stderr.
- Compare JSON and YAML as data, including large integer values. Human
  output should preserve the same fields, units and meaning. Layout,
  wrapping and colors may differ. Test the supported label expressions
  against the Rust renderer before promising template compatibility.

## Execution

Choose a backend before accessing credentials or executing a handler.
Local help and static completion must work without the daemon. Never
prompt, authenticate or contact the upstream service for completion.

| Situation | Prototype behavior |
|---|---|
| Linked, compatible plugin | Check the link, path, command schema version and read/write kind. Match the revision from `DescribePlugin` and invoke with the corresponding account guard. |
| Independent standalone installation | Run locally until the user enables integration. A matching namespace alone cannot select an account. |
| Disabled, removed or incompatible linked plugin, invalid link or login required | Explain the problem. Do not switch backends or accounts. |
| Missing coverage, stale data or failed refresh | Preserve daemon warnings and refresh semantics. |
| Linked daemon unavailable | Stop and suggest `--standalone` before dispatch. Never fall back silently. |
| Explicit standalone mode | Use the same linked login for direct network access. Reject cached-only reads and queued writes. |
| Explicit daemon requirement | Fail if a compatible plugin is unavailable. |

Persist the link independently of the discovery hint. Use `DescribePlugin`
directly. `ListPlugins` hides disabled plugins. Shared login does not make
the backends interchangeable. Direct requests bypass cache and queue
ordering, and a local write can leave the daemon's cache stale. Never
resubmit a write locally after a daemon invocation, even after a timeout.
Report an uncertain outcome and preserve queued receipts.

Local execution resolves only the jobs needed for the command. Fetch each
required scope once per invocation, apply declared filters and projections,
then run the same query or prepare and execute handlers. Keep results and
cookies in memory. Start with full snapshots and immediate actions. Reject
unsupported job strategies clearly. The daemon owns persistent caching,
background sync, checkpoints and durable queues.

## Discovery and installation

Show one hint per user and plugin after a successful interactive standalone
command when a reachable daemon can link or install the plugin. Suppress it
for a disabled plugin.
Write it to stderr and remember it in user state across boots and upgrades.
Skip scripts, structured output, completion, help and forced standalone mode.

```text
Enable background sync and offline access with example integration enable.
```

The explicit command hands the embedded artifact to `forskap plugin install`
via a private temporary file. Inherit the terminal, omit `--yes` and remove
the file afterwards. Let forskap show the digest, grants and confirmation.
Keep an existing compatible installation. Leave replacements, upgrades and
re-enabling disabled plugins to explicit management commands. Recheck the
installed descriptor, then confirm the login link described below. An
installation alone never authorizes access to an existing standalone login.
Cancelling the link leaves standalone use intact.

Delegation gives users the familiar forskap prompt. A native process running
as the user can already invoke the admin interface. The prompt alone cannot
enforce approval against a malicious native binary.

## One login per linked installation

Import from a legacy CLI once, through either the standalone CLI or
forskap. Once linked, both hosts use the same OS keyring entry. No second
import is needed. A user who only installs the Wasm plugin can keep using
the [daemon's existing credential storage](../../forskapd/src/secrets.rs).

- Give the login an opaque, host-generated ID. Bind it explicitly to the
  approved installation, credential schema, service origins and account.
  Keep the mapping and keyring lookups in the hosts. A plugin name, an
  embedded artifact or a newly installed plugin cannot claim an entry.
- During `integration enable`, show which account and installation will
  share the login. If only one side has credentials, offer to share that
  entry. If neither does, the next login creates the shared entry. If
  both do, require an explicit choice and preserve the unselected entry.
  Never merge tokens or pick the latest login. Explain any account change.
- A linked login, logout or token renewal affects both clients. Serialize
  changes across processes and check the entry generation before saving
  a renewal. A late response cannot restore a logged-out session. Drop
  stale cookies on change. On unlink or uninstall, default to detaching
  the daemon. Confirm separately before deleting the login for both clients.
- Keep cache and queue ownership scoped to the installation and account.
  Suspend pending writes on mismatch. The same check applies before
  returning cached reads, even when no network request is needed.
  Reject stale link or account state before dispatching a write. Keep
  nonsecret binding state available for cached reads without unlocking
  the keyring.
- Public Varlink 1.4 pins the artifact revision, which does not establish
  the active account. Prototype an opaque expected binding checked during
  invocation. Use the admin interface to create and revoke links. Never
  expose keyring identifiers or secret values through public discovery.

Test a versioned shared payload with a stable account and the fields the
host normally persists. For authenticated plugins this can be a renewable
token. Do not retain the password solely to support sharing. Check reads,
writes, rotation and deletion in both directions. Linux can use the
Secret Service `service` and `username` attributes. On macOS, check protected
Keychain access and encoding before assuming Go and Rust see the same item.
If sharing is unavailable, explain the limitation and keep the selected
backend. Never create an independent fallback login.

## Explicit legacy import

The commands `demo auth login --from legacy-tool` and
`forskap auth login demo --from legacy-tool` select the same recipe.
Selection starts review. It grants no access by itself. Only an interactive
import can read a legacy entry. Never probe during discovery, installation,
sync, completion or a regular login.

The plugin manifest may propose an exact legacy keyring service, an account
selector and a mapping to declared login fields. The host resolves these
declarations. Allow a literal account, interactive user input or an account
chosen from an earlier approved lookup. Exclude wildcards, enumeration,
arbitrary files, shell commands and forskap-managed credential stores.
Handle migration of existing forskap entries through the host's link flow.

### Example review after selecting the account

```text
Import an existing demo login?

Source       OS keyring · legacy-tool · account demo-user
Destination  demo · userid, password
Network      https://example.test
Access       The standalone CLI and forskapd will share this login.
             The demo plugin can use it during background sync.

[Preview]  [Import]  [Cancel]

Preview
  userid     demo-user (selected account)
  password   present · hidden
  No data has been sent to the plugin or service.
```

1. The host draws the review from the resolved service, account, destination
   and effective grants. Escape untrusted text. State whether sharing is
   active or will require linking later. Default to cancel. Ask before
   reading each source, including any lookup to discover the account.
2. Preview authorizes a local read only. Show the account, exact mapping
   and presence of each value. Mask imported values regardless of plugin
   labels or secrecy flags. Never invoke Wasm or contact the service for
   preview. Keep the reviewed values in memory until confirmation or
   cancellation. Never pass them through logs, arguments or temporary files.
3. Only import releases the approved fields to the normal login flow.
   Recheck the destination installation, revision, effective grants and
   binding first. A changed destination requires another review. Cancel on
   a locked, missing or ambiguous source. Never overwrite an existing
   login without a separate confirmation. Leave the legacy entry untouched.
   Never repeat an import automatically.
4. Report whether the login has been verified.

## Measurements and checks

Linux, Go 1.27, `-trimpath`, 30 warm process starts on one development host.
The example runs entirely on fixture data. Timings exclude compilation,
installation, keyring access and network requests.

| Example binary | Size | Median help | Median direct list |
|---|---:|---:|---:|
| Native | 9.87 MB | 2.75 ms | 3.17 ms |
| Embedded | 17.02 MB | 2.81 ms | 3.21 ms |

Embedding added 7.15 MB with little change to median startup. The main
maintenance cost is keeping the Go selector, date windows and widget
formatting aligned with Rust. Treat the fixture comparisons as regression
tests. The native label parser supports field paths, `count` and `unescaped`.
Run from the repository root on Linux. The optional keyring check needs
bubblewrap, dbus-run-session, gdbus and `/usr/libexec/oo7-daemon`. It uses
a separate home, D-Bus session, network namespace and private /run and /tmp.

```sh
cargo build --workspace --locked
go -C plugins/example/cmd/example test ./...
FORSKAP_SMOKE=1 go -C sdk/go/standalone test -race -count=1 ./...
cargo test -p forskapd --lib secret_service_interop -- --ignored

```
