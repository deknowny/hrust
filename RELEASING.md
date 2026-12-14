# Releasing

1. CHANGELOG.md: move "unreleased" to the version and date; versions in
   `Cargo.toml` and `hrust-cli/Cargo.toml` (and the `hrust` dependency of
   `hrust-cli`) match.
2. CI is green on `main`, including the `bench` job; copy the start-up table
   of `benches/startup.py` from the job summary into the README.
3. Tag `vX.Y.Z` on `main` and push the tag. The `Release` workflow builds the
   binaries (Linux musl x86_64 / aarch64, macOS arm64 / x86_64, Windows),
   checksums and `install.sh`, and opens a **draft** release. Check the
   archives on a clean machine (`install.sh`, `hrust run examples/hello.hrs`),
   then publish the draft.
4. crates.io, in dependency order: `hrust`, then `hrust-cli`. Remove
   `publish = false` in the same commit as the version bump.
5. Then the std crates, each after its dependencies: `hrust-std-rt`, `hrust-std`,
   `hrust-std-serde-json`, `hrust-std-regex`, `hrust-std-humantime`,
   `hrust-std-ureq`, `hrust-os`. Their `src/` are copies of `batteries/`
   (`scripts/sync-std.py`, checked by CI), so each package is self-contained;
   the `package` CI job runs `cargo package --list` for every crate.
6. Homebrew: the formula in the `deknowny/homebrew-tap` repository points at
   the release archives and their SHA-256 sums.

Nothing of this is done without the owner's go-ahead: publishing a release,
a crate or a formula is public and cannot be taken back.
