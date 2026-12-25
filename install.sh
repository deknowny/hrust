#!/bin/sh
# Install the latest hrust release: curl -fsSL https://github.com/deknowny/hrust/releases/latest/download/install.sh | sh
# HRUST_VERSION=v1.0.0 picks a version; HRUST_INSTALL=DIR the directory (default ~/.local/bin);
# HRUST_DOWNLOAD=URL the place of the archives (the release rehearsal uses a file:// directory).
set -eu

repo=deknowny/hrust
dir=${HRUST_INSTALL:-"$HOME/.local/bin"}

case "$(uname -s)" in
    Linux) os=unknown-linux-musl ;;
    Darwin) os=apple-darwin ;;
    *) echo "hrust: no prebuilt binary for $(uname -s); use: cargo install hrust-cli" >&2; exit 1 ;;
esac
case "$(uname -m)" in
    x86_64 | amd64) arch=x86_64 ;;
    arm64 | aarch64) arch=aarch64 ;;
    *) echo "hrust: no prebuilt binary for $(uname -m); use: cargo install hrust-cli" >&2; exit 1 ;;
esac

if [ -n "${HRUST_VERSION:-}" ]; then
    version=$HRUST_VERSION
else
    # The page of the latest release redirects to its tag. The API would do too, but
    # it refuses an address after 60 requests an hour.
    latest=$(curl -fsSLI -o /dev/null -w '%{url_effective}' "https://github.com/$repo/releases/latest")
    version=${latest##*/}
fi
case "$version" in
    v[0-9]*) ;;
    *) echo "hrust: cannot find the latest release; set HRUST_VERSION, for example v1.0.0" >&2; exit 1 ;;
esac
name="hrust-$version-$arch-$os"
url=${HRUST_DOWNLOAD:-"https://github.com/$repo/releases/download/$version"}

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
curl -fsSL "$url/$name.tar.gz" -o "$tmp/$name.tar.gz"
curl -fsSL "$url/SHA256SUMS" -o "$tmp/SHA256SUMS"
(cd "$tmp" && grep " $name.tar.gz\$" SHA256SUMS | { sha256sum -c - 2>/dev/null || shasum -a 256 -c -; } >/dev/null)
tar xzf "$tmp/$name.tar.gz" -C "$tmp"
mkdir -p "$dir"
install -m 755 "$tmp/$name/hrust" "$dir/hrust"
echo "hrust $version installed to $dir/hrust"
case ":$PATH:" in
    *":$dir:"*) ;;
    *) echo "add $dir to PATH to run it as \`hrust\`" ;;
esac
