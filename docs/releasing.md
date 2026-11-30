# Releasing a macOS version

English · [简体中文](releasing.zh-CN.md) · [Project home](../README.md)

Push a new stable version tag to release. GitHub Actions tests the tagged commit and creates a GitHub Release with the macOS binaries. Only after that succeeds does it publish the same commit to crates.io. You do not need to run `cargo publish` locally as well.

## One-time setup

- Create a token on the [crates.io API Tokens page](https://crates.io/settings/tokens). The first publish needs permission to create the crate; subsequent releases only need permission to publish new versions of `cc-remote-clip`.
- In the GitHub repository, open **Settings → Secrets and variables → Actions → New repository secret** and save the token as `CARGO_REGISTRY_TOKEN`. Do not commit it. Only the crate upload step reads this secret. The GitHub Release uses the repository's built-in `GITHUB_TOKEN` with `contents: write` permission.

## Publish a new version

1. Update the package version in both `Cargo.toml` and `Cargo.lock`. Run `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --locked`, and `python3 -I tests/installer.py`. See the [architecture guide](architecture.md) for the interactive SSH regression tests. Commit the changes, then run `cargo publish --locked --registry crates-io --dry-run` from a clean working tree to verify the package without uploading it.
2. Once the changes are on `main`, create and push a new tag on the commit you intend to release. The commands below use `0.2.2` as an example; substitute a version that has not been released:

   ```sh
   git tag -a v0.2.2 -m 'Release v0.2.2'
   git push origin v0.2.2
   ```

3. [The release workflow](../.github/workflows/release.yml) checks that the tag matches the package version, runs the tests, and builds and checks the architectures for Apple Silicon and Intel. It creates the GitHub Release with two separate Mach-O binaries, `SHA256SUMS`, and `install.sh`. After the Release succeeds, the **Publish to crates.io** job checks out the released commit and runs `cargo publish --locked --registry crates-io`. The tag push is the trigger: do not create a Release for that tag in the GitHub UI first.
4. Follow progress under **Actions → macOS release**, or run `gh run list --workflow release.yml` and `gh run view <id> --log-failed`. After publication, use the Cargo or curl command in the [installation instructions](../README.md#install) on a Mac and check `cc-remote-clip --version`. Do not run `serve` as a smoke test: it configures shell integration on that Mac.

## Retries and manual publishing

- **The GitHub Release succeeded but the crate upload failed:** Check that the version is not already on crates.io. Fix the cause (for example, the token), then select **Re-run failed jobs** on the original run. There is no need to recreate the Release. A published crate version cannot be overwritten; do not reuse or move a published tag.
- **The tag was pushed but no GitHub Release was created:** If necessary, fix the workflow on `main`, then run `gh workflow run release.yml --ref main -f tag=v0.2.1`, substituting the tag to retry. Manual runs publish only the GitHub Release by default. Add `-f publish_crates_io=true` only if the tagged manifest allows publishing and the crate version has not been uploaded. The original `v0.2.1` manifest forbids publishing to crates.io; leave that tag intact.
- **Publish the crate locally instead:** On a Mac, check out the release commit. Make sure the working tree is clean, the version has not been uploaded, and no other publish is running. Authenticate with `cargo login --registry crates-io`, then run `cargo publish --locked --registry crates-io`.
- **No hosted runner is available:** To publish the binaries manually, check out the tag on a trusted macOS build machine, install the `aarch64-apple-darwin` and `x86_64-apple-darwin` Rust targets, and follow the workflow's build and `shasum` steps to populate `dist/`. Check `lipo -archs`, the checksums, and `--version` on the native architecture before running `gh release create <tag> dist/* --verify-tag --generate-notes`. This does not trigger the crate upload job. If a Release already exists, do not overwrite or replace its files.

SHA-256 checks download integrity; it is not an independent signature. Users still need to trust this repository, the version tag, and the GitHub Release. The release binaries are neither Developer ID signed nor notarized.
