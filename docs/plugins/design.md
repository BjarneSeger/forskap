# Wasm source plugins for forskap

**Plugin ABI · v0** · [Standalone Go CLIs](standalone.md)

A Go developer can ship a Wasm file with background sync, offline reads,
CLI help, structured output and Varlink calls without rebuilding forskap.

The eventual target is a GitLab plugin covering roughly 80–90% of today's
behavior. Accept simpler cache reconciliation where necessary. Keep GitLab
native during the prototype and use its sync and queue behavior as references.

## What authors declare

The upstream Go SDK collects declarations from code into one versioned
manifest. Authors can keep integrations and views in separate files. The
manifest is language independent so a future Rust SDK can produce it too.

| Declaration | What the author supplies |
|---|---|
| Plugin | Identity, version, namespace, configuration with defaults and descriptions, requested grants |
| Resource | Versioned record schema, scalar key fields, optional indexes and scope |
| Sync job | Schedule, scope, inputs, fetch handler, outputs and update strategies, optional checkpoint type |
| Command | Nested path, help, arguments, flags, defaults, conflicts, inputs, result schema, query or action |
| Integration | Search fields, completion values and scope, picker labels, URL or open action, presentation |

Derive schemas from serialized field names and types. Start with strings,
booleans, signed and unsigned 64-bit integers, finite floats, enums, dates,
timestamps, durations, optional values, lists and records. Preserve integer
precision through JSON. Use ISO dates, RFC 3339 timestamps and signed integer
nanoseconds for SDK durations. Keep service-specific strings where an existing
public result requires them.

Validate references, keys, dependencies, argument types and template fields
during build and again on installation. Resource selection supports equality,
membership, ordered ranges, sort and limit, with references to arguments and
host context. The host resolves inputs before a handler runs. A handler sees
only those values and has no cache query API.

## Build and execution

`forskap plugin build` runs the trusted Go command natively with a v0
`describe` request, then cross-compiles it for `wasip1/wasm`. The native
program has the builder's permissions. Keep declarations independent of
the target platform.

`forskap plugin package` accepts a raw module and a plain JSON manifest.
The [artifact library](../../forskap-plugin/src/lib.rs) validates both and
appends the `forskap.manifest` custom section. Packaging, file inspection
and installation read Wasm statically. Only installation needs the daemon.
Keep upstream source preparation and publishing in a plugin-owned justfile.

Reuse the [Wasmtime host](../../forskapd/src/wasm.rs) and
[Go transport](../../sdk/go/provider.go). Cache compiled modules by digest.
Each invocation gets a fresh instance, bounded memory, fuel and time. A JSON
request on stdin selects the protocol version, operation, handler and typed
input. Return one JSON result or structured error on stdout. Reserve stdout
for the protocol. Keep transport details behind the SDK.

| Operation | Input | Result |
|---|---|---|
| Authenticate | Scoped login fields | Verified identity and any credentials for host storage |
| Fetch | Scope, time, full or incremental mode, previous success, optional checkpoint | Resource batches, coverage and next checkpoint |
| Query, optional | Arguments and resolved resources | Structured command result |
| Prepare, optional | Arguments, submission context and resolved resources | Durable logical action payload |
| Execute | Payload, submission context and current scoped authentication | Result and permitted cache effects |

Only granted authentication, fetch and execution handlers can use host HTTP.
Retain the existing per-hop origin checks, 4 MiB HTTP body limit and 8 MiB
wire message limit. The daemon also limits combined input rows to 8 MiB
before projection and checks the final encoded result. A module can use
128 MiB of linear memory and two tables of up to 100,000 elements each.

Date windows cover at most 3,660 days. Dependent jobs can plan up to 1,024
partitions and 100,000 configured window days across those partitions.
Explicit refreshes commit parent rows before planning their children.

## Background sync and reads

The daemon schedules jobs from plugin defaults and user overrides in daemon
configuration. Expose settings through annotated config templates and effective
jobs through `forskap sync jobs` and `forskap status`. A job can run once per
parent record, such as issues per project. Authors define that relationship.
Users choose projects and intervals. Start with one level of fan-out and reject
cycles. Recompute child jobs after a successful parent commit.

Reuse the [scheduler](../../forskapd/src/sync/schedule.rs) for initial runs,
jitter, retries and periodic full syncs. Scope work by installed plugin,
instance, authenticated identity, job and partition. Coalesce overlapping
refreshes and serialize conflicting writes. Reject results from superseded
accounts, scopes or plugin versions.

1. Supply the fetch handler with the requested scope and last successful run
   time. An optional bounded, typed checkpoint carries an upstream cursor or
   revision. Full runs start without one.
2. Validate every declared output. Support replacement within a complete scope
   and upsert by key. Allow explicit upserts and deletes within declared outputs
   for protocols that report changes. A missing page cannot imply deletion.
3. Commit all resources, covered ranges including empty dates, observation
   times, job success and checkpoint in one database batch. On failure retain
   the last successful snapshot and record the error and retry time.
4. Rebuild disposable state on incompatible schema or scope changes. Keep
   resource retention independent of the refresh interval and warning age.

| Read condition | Host behavior |
|---|---|
| Covered, including known empty | Serve immediately |
| Overdue | Serve immediately while the scheduler handles refresh |
| Older than `stale_after` | Also report observation time and a warning |
| Initial sync in progress | Offer to wait on a terminal, otherwise report incomplete coverage |
| Failed with missing coverage | Report failure and retry status |
| Outside configured scope | Offer one-off fetch on a terminal when supported |

`--offline` requires complete local coverage. `--refresh` explicitly requests
the whole requested range and reports a failed fetch. It also enables scripted
one-off requests within provider limits. Keep temporary fetches independent of
the regular scope and checkpoint. Never prompt in scripts. An ordinary query
leaves scheduling to the daemon.

## CLI and public API

Every plugin owns one namespace, such as `forskap example list`. Reject collisions with built-ins and other plugins.
The daemon owns the installed descriptors. Root help requests a short list
and falls back to built-ins with a warning. Plugin help and parsing require a
live descriptor. Completion silently falls back within the existing 300 ms
budget. Keep unrelated local commands and shell hooks off the discovery path.

The [public API](../../forskap-api/README.md) targets a 1.4 release candidate
for these three methods. The plugin ABI remains v0. Each command has its own positive
schema version, initially 1. Bump it for incompatible argument or result
changes. A queued action also pins the version of its logical payload.

| Public method | Contract |
|---|---|
| `ListPlugins()` | Enabled namespaces, versions and summaries |
| `DescribePlugin(plugin)` | Public command tree, argument and result schemas, views and descriptor revision |
| `InvokePlugin(plugin, command[], arguments, options)` | Exactly one of `result` or `queued`, plus `warnings` |

### RC invocation contract

Use the same reply for public and admin invocation and for JSON and YAML
output from both CLIs. Omit the absent field. A read or completed write
returns the plugin's result unchanged inside the reply.

```json
{"result":{"id":"42","queued":true},"warnings":[]}
```

Only the host can issue a queue receipt, after durable enqueue.

```json
{"queued":{"id":"action-1"},"warnings":[]}
```

The first example is a completed call even though its data contains
`queued`. Clients reject replies with both fields or neither. Text output
renders widgets for results and a queue notice for receipts. Keep the
guest protocol and existing non-plugin CLI output unchanged.

Use the same argument validation and dispatch for CLI and external callers.
Callers can supply the descriptor revision to detect an intervening upgrade.
Reject stale requests before executing an action. Expose named commands only.
Keep grants, installation, credentials and internal handlers behind the
administrative boundary.

### Error handling in v0

The [public interface](../../forskap-api/varlink/org.thehoster.forskapd.varlink)
and [admin interface](../../forskap-api/varlink/org.thehoster.forskapd.admin.varlink)
return `PluginError(code, message)` for plugin failures. Match the generated
`PluginErrorCode` enum and display the message as diagnostic text. For example,
`missing_coverage` allows the CLI to offer a wait or a one-off refresh.
`sync_failed` means a previous fetch failed and coverage is still incomplete.
Check the job's `error_code`, `error` and `retry_at` for the cause and retry time.
Older cached failures can lack a code. A successful scheduled sync clears both
the code and message.

The host classifies its own failures. A guest that returns only a v0 error
string reports `execution_failed`. The host never infers a retry policy from
guest text.

### Rendering

The CLI renders text on demand from tables, details, summaries, sections and
messages stacked vertically. Use an existing template engine for individual
text fields, standard formatting and simple aggregates. Keep domain calculations
in optional Go queries. Render JSON and YAML directly from structured results
and send warnings to stderr. Search, completion and launchers can use declared
fields directly. Users can disable integrations per plugin.

## Credentials and actions

Expose one default instance per plugin initially. Bind resources, sessions,
checkpoints and pending work to its account. The daemon owns login, logout
and the system keyring. Background tasks never prompt to unlock it. Only pass
explicitly granted credential fields from the active plugin's own scope.
Keep cookies in host memory per account and clear them on logout or account
change. A handler can return a renewed credential through a private result
field. Keep it out of command results, checkpoints, logs and queue records.

### Account identity in v0

For direct login, declare `identity` as a list of distinct nonsecret
login field names, for example `["tenant", "username"]`. Require it when
there are multiple nonsecret fields. A single such field is implicit.
Secret-only login falls back to a fingerprint of the credentials, so token
rotation can change the account. A verifier supplies the canonical account
ID instead of declaring identity fields.

Both hosts sort composite identity fields by name and join `name=value` pairs
with commas. Escape `%`, `,` and `=` in values as `%25`, `%2C` and `%3D`.
One field retains its raw value. Test that
two users of one tenant cannot share cached rows or pending writes, that
changing tenants isolates the same username, and that password rotation
preserves identity. Keep a readable account label for prompts.

The [standalone experiment](standalone.md#one-login-per-linked-installation)
links a native CLI to that same login on Linux. An explicit import can
read legacy keyring entries after host review. Wasm receives approved
login fields only after confirmation and has no general keyring access.

Use one action concept. Capture operation ID, account and submission time
before the first attempt. Run optional network-free preparation once. Persist
the resulting logical payload and its schema version for deferred execution.
Replay with fresh credentials for the same account. Serialize actions sharing
a target and reuse the queue's retry window, failure reporting and manual
resolution. Require explicit queue eligibility. Repeat an ambiguous write
only with a declared guarantee that repetition is safe.

Use `--offline` to submit an eligible action from cached inputs. A queued
invocation returns a [host receipt](#rc-invocation-contract). The worker may attempt it
on the next tick. The queue retains failed or uncertain writes for inspection.
An explicit retry of an uncertain write requires confirmation. Queue and
credential administration stay on the admin interface.

After confirmed success, apply returned resource changes and schedule declared
refreshes. Direct upserts require keyed resources from jobs without a date
window or parent. They preserve existing coverage. Scheduled refreshes keep
the last complete snapshot available until the replacement succeeds. The
daemon reports a failed follow-up refresh in the job status. A failed token
save produces a warning. Neither failure repeats the write. Pending writes
appear in the queue. Defer optimistic cache updates.

## Installation and updates

Installing a plugin or configuring a source opts into plugin use. No global
feature flag is required. Start with a local Wasm file, explicit grants and daemon configuration overrides.
Bind grants to the installation and approved source. Show permission changes
before activation. Revocation applies to future calls and queued work.

[Configured local and OCI sources](distribution.md) support explicit updates,
rollback and opt-in tracking. Verify checksums or pinned digests and warn
for unpinned sources. Require explicit trust to follow a
mutable tag automatically. Stage and validate updates, pause for expanded
grants, then switch atomically and retain the prior artifact for rollback.
Keep incompatible queued actions inspectable and suspended.

### Credential changes in the RC

Require a full SemVer plugin version. A major change, or a minor change
within 0.x, requires explicit review in either direction. Reject changes to
the credential contract or [state compatibility markers](distribution.md#state-compatibility)
within the same release line. Compare field names, secret and storage flags,
identity fields and authentication mode. Ignore help text and field order
when comparing direct login identities. Authors must change
the login marker for incompatible verifier changes. Review expanded network
grants independently.

Pause automatic activation at a breaking boundary or on a downgrade.
Show the affected accounts, cached data and outstanding actions, including
uncertain writes. Ask separately whether to clear cached data and discard
queued work. Default to retaining isolated data and suspending writes.
Allow cancellation and require explicit choices for unattended deletion.
Validate the candidate and recheck the reviewed installation before applying
any destructive choice. Failed upgrades leave the old installation intact.

Detach incompatible links and require fresh login where credentials are
needed. Never replay previous writes under a new identity automatically.
Explicit rollback across an incompatible boundary requires the same data
review and login checks.

On removal, show affected data and pending or failed actions. Prompt separately
for cache deletion, credential removal and retaining or discarding queued work.
Allow cancellation and explicit noninteractive choices. Explain any config
entry that would reinstall the plugin. Resume retained work only with compatible
code, grants and the original account.
