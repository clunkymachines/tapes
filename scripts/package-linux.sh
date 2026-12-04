#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 3 ]]; then
    echo "Usage: bash scripts/package-linux.sh TAPES WORKER OUTPUT_DIR" >&2
    exit 2
fi

cli=$1
worker=$2
output=$3
if [[ $(uname -sm) != "Linux x86_64" ]]; then
    echo "This package targets Linux x86-64." >&2
    exit 1
fi
version=$("$cli" --version)
version=${version#tapes }
if [[ ! $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]]; then
    echo "Unexpected Tapes version: $version" >&2
    exit 1
fi
if [[ ${GITHUB_REF_TYPE:-} == tag && ${GITHUB_REF_NAME:-} != "v$version" ]]; then
    echo "Release tag must match the executable version (v$version)." >&2
    exit 1
fi

name="tapes-v$version-linux-x86_64"
staging=$(mktemp -d)
trap 'rm -rf -- "$staging"' EXIT
package="$staging/$name"
mkdir -p "$package" "$output"
install -m 755 "$cli" "$package/tapes"
install -m 755 "$worker" "$package/spike-inference"
strip --strip-unneeded "$package/tapes" "$package/spike-inference"
install -m 644 LICENSE "$package/"
cat > "$package/INSTALL.txt" <<'EOF'
Tapes for Linux x86-64

Keep tapes and spike-inference together. Run ./tapes doctor to check your
setup, then ./tapes init to explicitly download the transcription model.
Install both executables in ~/.local/bin to run tapes from anywhere.

Recording uses PipeWire and WirePlumber. Transcription requires FFmpeg.
Model downloads require curl. Vulkan acceleration uses the host GPU driver.
See RUNTIME-DEPENDENCIES.txt for this archive's link requirements.

Documentation and source: https://github.com/clunkymachines/tapes
EOF
python3 scripts/dependency-notices.py "$package"
{
    for binary in tapes spike-inference; do
        printf '%s\n' "$binary"
        # Record the dependencies requested by the ELF, without executing it.
        LC_ALL=C readelf -d "$package/$binary" | awk '/\(NEEDED\)/ { print $NF }'
        printf 'Highest required glibc symbol version: '
        LC_ALL=C readelf --version-info "$package/$binary" | sed -nE 's/.*Name: GLIBC_([0-9.]+).*/\1/p' | sort -Vu | tail -n 1
    done
} > "$package/RUNTIME-DEPENDENCIES.txt"

tar -czf "$output/$name.tar.gz" -C "$staging" "$name"
(
    cd "$output"
    sha256sum "$name.tar.gz" > "$name.tar.gz.sha256"
)
