# Releasing

Wait for the owner’s approval before tagging, publishing a GitHub release or
publishing to crates.io or Homebrew.

1. CHANGELOG.md: move "unreleased" to the version and date; versions in
   `Cargo.toml` and `hrust-cli/Cargo.toml` (and the `hrust` dependency of
   `hrust-cli`) match.
2. CI is green on `main`, including the `bench` job; copy the start-up table
   of `benches/startup.py` from the job summary into the README.
3. Rehearse: run the `Release` workflow by hand on the release branch. It builds
   every archive, installs each on a clean machine and does a crates.io dry run;
   it creates no release.
   Then tag `vX.Y.Z` on `main` and push the tag. The `Release` workflow builds the
   binaries (Linux musl x86_64 / aarch64, macOS arm64 / x86_64, Windows),
   checksums and `install.sh`, and opens a **draft** release. The same
   checks run before the draft appears. Publish the draft by hand. The default archives have zero external Cargo dependencies. HTTPS is available in a source build made with `--features tls`.
4. crates.io, in dependency order: `hrust`, then `hrust-cli`. Remove
   `publish = false` in the same commit as the version bump.
5. Then the std crates, each after its dependencies: `hrust-std-rt`, `hrust-std`,
   `hrust-std-serde-json`, `hrust-std-regex`, `hrust-std-humantime`,
   `hrust-std-ureq`, `hrust-os`. Their `src/` are copies of `batteries/`
   (`scripts/sync-std.py`, checked by CI), so each package is self-contained;
   the `package` CI job runs `cargo package --list` for every crate.
6. Homebrew: the formula in the `deknowny/homebrew-tap` repository points at
   the release archives and their SHA-256 sums.
7. Run the `Published` workflow: it installs the latest release from crates.io,
   Homebrew and `install.sh` and runs a script with each. Add public installation commands to the README as each
   channel is available. Link the Homebrew formula after it is live.
