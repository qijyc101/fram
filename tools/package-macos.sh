#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -lt 1 ]; then
  echo "usage: $0 <version> [binary] [output-dir]" >&2
  exit 1
fi

version="${1#v}"
binary="${2:-target/release/fram}"
output_dir="${3:-dist}"
repository_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

cd "$repository_root"

case "$(uname -s)" in
  Darwin) ;;
  *)
    echo "package-macos.sh must run on macOS" >&2
    exit 1
    ;;
esac

case "$(uname -m)" in
  arm64) arch="arm64" ;;
  x86_64) arch="x86_64" ;;
  *)
    echo "unsupported macOS architecture: $(uname -m)" >&2
    exit 1
    ;;
esac

cargo_version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)"
if [ "$cargo_version" != "$version" ]; then
  echo "Cargo.toml version '$cargo_version' does not match requested version '$version'" >&2
  exit 1
fi

if [ ! -f "$binary" ]; then
  echo "Release binary '$binary' was not found. Run 'cargo build --release --locked' first." >&2
  exit 1
fi

mkdir -p "$output_dir"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT

cp "$binary" "$stage/fram"
cp LICENSE README.md "$stage/"
chmod +x "$stage/fram"

archive_name="fram-v${version}-macos-${arch}.tar.gz"
archive_path="$output_dir/$archive_name"
COPYFILE_DISABLE=1 tar -czf "$archive_path" -C "$stage" fram LICENSE README.md
hash="$(shasum -a 256 "$archive_path" | awk '{print $1}')"
printf '%s' "$hash" > "$archive_path.sha256"

echo "Archive:  $archive_path"
echo "SHA-256:  $hash"
