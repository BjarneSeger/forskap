# Plugin release candidate

Keep the guest ABI at v0. Installation or source configuration enables a plugin.
Shared login requires Linux Secret Service.

## Before tagging

- Review the source archive and all history reachable from the release commit.
  Include only the public example, SDK and host code in plugin changes.
- Run the [workspace checks](../../.github/workflows/plugins.yml) and verify
  the generated [Go binding](../../.github/workflows/go-binding.yml).
- Run the [shared login test](standalone.md) on Linux with a disposable keyring.
- Run a snapshot of the [release workflow](../../.github/workflows/release.yml).
  Check both Linux architectures and the macOS arm64 archive.
- Verify `bash .github/scripts/release-notes.sh 1.3.0-rc.1`.

## Publication order

Use the same reviewed commit for all tags. Publish `clients/go/v1.4.0-rc.1`
and `sdk/go/v0.1.0-rc.1` before `sdk/go/standalone/v0.1.0-rc.1`. Build a
fresh consumer with the public modules, no local replacements and an empty
module cache. Verify its standalone and WASI builds.

The final `v1.3.0-rc.1` tag triggers binary publication. Check that the release
is marked as a prerelease and the stable Homebrew formula is unchanged.
