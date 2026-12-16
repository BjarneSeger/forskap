# Go plugin SDK

[Example plugin](../../plugins/example/internal/example/plugin.go) · [Design](../../docs/plugins/design.md)

## Start a separate plugin repository

Use Go 1.24 or newer and a checkout of the SDK. From an empty directory,
copy the example and point Go at the checkout. The example's own `go.mod`
uses a relative path inside the forskap repository.

```sh
repo=/absolute/path/to/forskap
go mod init example.org/my-plugin
go mod edit -require=github.com/BjarneSeger/forskap/sdk/go@v0.1.0-rc.1 \
  -replace=github.com/BjarneSeger/forskap/sdk/go="$repo/sdk/go"
cp -R "$repo/plugins/example/internal" .
sed 's|github.com/BjarneSeger/forskap/plugins/example|example.org/my-plugin|' \
  "$repo/plugins/example/main.go" > main.go
go mod tidy
go test ./...
forskap plugin build
forskap plugin inspect example.wasm -o json
```

Set `Manifest.Name` and a full SemVer `Version` such as `0.1.0`.
Use optional [compatibility markers](../../docs/plugins/distribution.md#state-compatibility)
to declare which state survives a major bump or a minor bump before 1.0.
The name becomes the CLI namespace and default file name. Use `-o FILE`
for repeat builds. In CI, check out a pinned SDK revision and set the
replacement path there.

Once the [RC module tags](../../docs/plugins/release.md) are available,
omit the local replacements and pin `sdk/go` and `sdk/go/standalone` to
`v0.1.0-rc.1`. The standalone module requires `clients/go` at `v1.4.0-rc.1`.

**Build trusted sources only.** The CLI compiles and runs the Go command
natively, including `init`, with your permissions to obtain the v0
`describe` result. Keep declarations identical on native and WASI targets.
Both builds disable cgo. Create a `package main`, call `forskap.New`, then
call `p.Serve()` once from `main`. Send logs to stderr. Keep startup free
of logins and network requests. Return errors safe to display.

## Account identity

For direct login, set `Manifest.Identity` to the nonsecret input fields that
identify one account, for example `[]string{"tenant", "user"}`. This is
required for multiple visible fields. One visible field is implicit.
An authentication handler supplies its own canonical account ID.

## Declarations and handlers

Use `p.Describe()` in native tests to check handler registration. It returns
the plain manifest and an error. For
[static packaging](../../forskap-cli/README.md#local-plugins-experimental-v0),
encode that manifest directly as JSON. The CLI checks references, schemas
and WASI exports. The daemon checks imports at installation.

- `RegisterResource[T]` derives the record schema from exported fields and
  JSON tags. Pointers, `omitempty` and `omitzero` are optional. Use `Date`
  for YYYY-MM-DD, `time.Time` for RFC 3339 and `time.Duration` for signed
  nanoseconds. Override custom encodings by JSON name in `Resource.Fields`.
- `RegisterFetch` binds a job to a handler. Return a struct with a slice
  per resource in `FetchResult.Resources`. Each slice's JSON name must
  match its `Output.Resource`. Return a non-nil empty slice without
  `omitempty` for an empty snapshot. Return an error if any page fails.
- Commands in `Manifest.Commands` return the host's resolved inputs.
  `RegisterQuery` adds a Go query with typed arguments, data and result.
  The host resolves filters, ordering and limits before calling it.
  Set `Command.AccountArg` to an argument name to check that a caller's
  requested account matches the active login. Leave it empty for ordinary
  filters, even if they share a name with a credential.
- Widget and column labels use a subset of MiniJinja with single braces.
  Use `{owner.name}` for scalar fields and `{items | count}` for list sizes.
  Labels read the command result. The CLI allows 64 templated labels per
  view and 4096 bytes per label before and after rendering.

Run handlers or `p.Dispatch` in native tests. Inject a fixture HTTP client.
In WASI, `forskap.Transport{}` uses `forskap_v1.http_exchange`. The host
checks origins on each redirect and manages v0 cookies per account. Legacy
providers can still use a Go cookie jar. HTTP bodies are limited to 4 MiB,
JSON messages to 8 MiB and error text to 4 KiB.

## Authentication and actions

`RegisterAuthenticate` sets the login handler. Read the prompted fields
from `AuthenticateInput.Credentials`. Return the verified account and only
the fields marked `Stored` in `AuthenticateResult`. The host supplies these
credentials to fetch and execute. Return renewed values privately in
`ExecuteResult.Credentials`. Keep secrets out of payloads, rows and errors.

`RegisterAction` binds preparation and execution to one payload type.
`Command.SchemaVersion` defaults to 1. Set `Action.Version` explicitly and
bump it for incompatible payload changes.

- Prepare once without HTTP. Resolve cached IDs and dates using `Submission`.
  Return an object payload and a stable target for ordering. If arguments
  already form the payload, omit `Action.Prepare` and pass a nil handler.
- Execute with the current credentials. Return the public result and any
  upserts in `Resources`. Declare resource names in `Action.Upsert` and
  follow-up job names in `Action.Refresh`.
- Enable `Action.Queue` for offline submission. Return `Retry` only when
  the write definitely did not commit. For a single POST, check
  `errors.Is(err, forskap.ErrNotConnected)`. The transport suppresses this
  signal after redirects. Use `Rejected` for a definitive refusal and
  `Ambiguous` for a lost response. Execution errors default to ambiguous.
  Set `Idempotent` only when repetition is safe.

## Example

Run these commands from the repository root. Only installation needs a
daemon. The fixture needs no credentials or HTTP grants.

```sh
export GOPROXY=off GOWORK=off
(cd sdk/go && go test ./...)
(cd plugins/example && go test ./...)
(cd plugins/example && forskap plugin build . -o /tmp/example.wasm)
forskap plugin inspect /tmp/example.wasm
forskap plugin install /tmp/example.wasm
```

After the first sync, `forskap example list` shows gamma and delta.
Try `forskap example list --state closed`, `forskap example get item alpha`
and `forskap example stats` (5 items, 19 points).

## Standalone CLI

With Go 1.27, run these from `plugins/example`. The first build needs only
Go. The embedded build also needs `forskap` on PATH or in `FORSKAP`.

```sh
just standalone
./example list -o json
just standalone-embedded
./example integration enable
./example list --refresh
./example list --offline
./example integration status
./example integration disable
```

Start a matching forskapd before enabling integration. The native CLI hands
installation to forskap for approval and asks separately before linking.
The plain binary can link an installed plugin. Once linked, a daemon outage
stops execution. Use `--standalone` explicitly to bypass the cache and queue,
or `--require-daemon` in scripts. Direct writes can leave cached reads stale.

The [native entry point](../../plugins/example/cmd/example/main.go) passes
the same factory to `standalone.Run` that the Wasm entry point calls with
`sdk.Transport{}`. Use the supplied HTTP transport. Keep native dependencies
in the separate command module and repeat the SDK and client replacements
in its `go.mod`. Go does not inherit local replacements from dependencies.

Linked clients share a single login through Linux Secret Service. Linked
login and logout require a reachable daemon. See [standalone integration](../../docs/plugins/standalone.md)
for supported operations, legacy imports and test commands.
