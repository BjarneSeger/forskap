# Plugin distribution (v0)

Configure one source per plugin in the daemon's `config.toml`. Paths are on
the daemon host. To update the example from a local build, use

```toml
[plugins.example.source]
path = "/opt/plugins/example.wasm"
# sha256 = "<64 lowercase hex digits of the Wasm file>"
```

Run `forskap plugin update example` to install or replace it. Review the
source, revision and requested grants before confirming. `--yes` accepts
the preview without prompting. The daemon reads the source again and
rejects approval if the artifact, source, permission overrides or
installation changed. Run the command again to review the new candidate.

## OCI

From [plugins/example](../../plugins/example/justfile), run
`just publish registry.example.org/plugins/example:stable` with ORAS,
Go and the CLI. The recipe builds the plugin locally and publishes one
raw `application/wasm` layer. Use the manifest digest printed by ORAS
in place of the placeholder below.

```toml
[plugins.example.source]
oci = "registry.example.org/plugins/example@sha256:<manifest digest>"
```

The daemon accepts an OCI image manifest (schema 2) with a config descriptor
and one Wasm layer. It checks the layer size and SHA-256 digest even for a
tag. Optional `source.sha256` always pins the Wasm bytes. Use HTTPS endpoints
that serve the manifest and blob directly. Redirects are disabled. The limits
are 30 seconds per request, 64 KiB for a token response, 1 MiB for a manifest
and 48 MiB for a module.

### Registry login

Pulls are anonymous by default. To use a private registry, run
`docker login registry.example.org` as the user running `forskapd`.
Then configure the source and run `forskap plugin update example`.

```toml
[plugins.example.source]
oci = "registry.example.org/team/example:stable"
docker_auth = true
# Only if this registry uses a separate, trusted login service
token_hosts = ["login.example.org"]
```

The daemon reads Docker's `config.json` in `$DOCKER_CONFIG` or
`$HOME/.docker` on each pull. Its environment must include the configured
`docker-credential-*` helper on `PATH` and access to its credential store.
The config file is limited to 1 MiB. Helpers have 30 seconds to return at
most 64 KiB. Missing credentials fail the update. Keep passwords and tokens out of
forskap configuration. Plugin handlers never receive registry credentials.

The registry can challenge with Basic or Bearer authentication. For Bearer,
the daemon requests only `repository:team/example:pull`. Docker identity
tokens use the refresh-token grant. By default only the registry's own
HTTPS origin can serve tokens. Add a separate host, including a nondefault
port, only if you trust it to receive the registry login. This also applies
to anonymous Bearer challenges. Token endpoint URLs must omit user info,
query parameters and fragments. The daemon reads the source during preview,
so review these settings before running the update.

## Automatic checks and recovery

Automatic installation and updates are off by default. To trust whoever
can move a tag, opt in explicitly.

```toml
[plugins.example.source]
oci = "registry.example.org/plugins/example:stable"
automatic = true
```

- Checks run at startup and hourly. The same option works for local files.
  The daemon and update preview warn when neither the file nor the manifest
  is pinned. Protect the source path or tag as carefully as the plugin.
- A fresh automatic install can request no network or credential grants.
  Use an explicit update for first approval of those grants. New origins,
  new credential fields or changes to their secret or storage flags require
  fresh approval. Removing a grant drops it from the next comparison.
- Changing the path, OCI reference, authentication settings or pin requires
  an explicit update for an existing installation. A local `plugin install`
  also stops tracking until an explicit update. Permission overrides still
  apply at runtime.
- Staging checks the namespace, v0 manifest, Wasm interface and effective
  configuration before switching. Failed validation or an interrupted
  download leaves the installation unchanged. The daemon stores the
  previous distinct module and its digest in the same batch as the switch.
- `forskap plugin rollback example` reviews and restores the previous
  module without contacting the source. It keeps the installation ID and
  enabled state. Rollback uses the same compatibility checks as an update
  and never restores old data or replays isolated writes. Automatic updates
  pause until an explicit update.
- Removal clears both modules. With automatic checks enabled, an approved
  source can reinstall the exact last revision against the retained
  installation record. Remove the source or turn off automatic checks
  before uninstalling to prevent this.

## State compatibility

Use full SemVer in the plugin manifest, for example `0.2.0-rc.1`. A change
of major version, or a minor change before 1.0, requires explicit review.
That includes `0.1.0 → 0.2.0` and `1.9.0 → 2.0.0`. Automatic updates also
pause on downgrades. Patches, prerelease identifiers and build metadata
alone never permit a change to the credential contract or state markers.

Authors can declare separate format numbers in the Go manifest.

```go
Compatibility: &forskap.Compatibility{Cache: 2, Queue: 1, Login: 1},
```

At a breaking boundary the daemon compares the installed and candidate
manifests directly, including when a user skips releases.

- **Cache and queue** each require matching nonzero numbers for reuse.
  With the example above, a user coming from `Cache: 1, Queue: 1, Login: 1`
  starts with an empty cache and keeps compatible actions. Resource,
  command and payload version checks still apply. Omitted or zero markers
  isolate the corresponding data at each breaking boundary.
- **Login** defaults to zero. Change it when a verifier changes the meaning
  of an account or credentials. Changed login numbers, credential fields,
  identity or authentication mode disconnect the login and isolate both
  cache and queue regardless of their numbers. A shared keyring entry
  survives unlinking.
- **Cleanup** is a user decision. Interactive installation, update and
  rollback ask separately about purging affected caches and discarding
  outstanding actions. Both default to keeping data. `--yes` leaves old
  caches isolated and incompatible writes suspended. Review suspended
  writes with `forskap queue list`. A changed installation or queue invalidates
  the reviewed deletion.

## Signature verification

The [release workflow](../../.github/workflows/release.yml) attests the
host packages listed in its checksums and checks the repository and
signer workflow with `gh attestation verify`. Independently published
plugins are outside that workflow. Daemon verification is deferred until
publishers provide provenance for the exact Wasm digest and operators can
configure trusted signer identities and obtain verification material
offline. For now, verify provenance separately and pin a digest from a
trusted channel. A tag's own layer digest alone cannot establish authorship.
