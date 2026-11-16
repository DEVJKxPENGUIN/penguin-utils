#!/bin/sh
# Build penguin from this source checkout, then install a command symlink.
set -eu

SCRIPT_DIR=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd -P)
BIN_DIR=/usr/local/bin
SKIP_BUILD=0

usage() {
    cat <<'USAGE'
Usage: ./install.sh [--bin-dir ABSOLUTE_PATH] [--skip-build]

Builds the release binary and links /usr/local/bin/penguin to it.
Run from a penguin source checkout; Rust/Cargo is required for the build.
Only the installation step uses sudo when the directory needs permission.

  --bin-dir PATH  Install to another directory, e.g. "$HOME/.local/bin"
  --skip-build    Link an existing target/release/penguin without building
  -h, --help      Show this help

Existing penguin symlinks are replaced. Regular files/directories are preserved.
Keep this checkout in place: the installed command is a symlink to its binary.
USAGE
}

fail() { printf 'penguin install: %s\n' "$*" >&2; exit 1; }

while [ "$#" -gt 0 ]; do
    case "$1" in
        --bin-dir)
            [ "$#" -ge 2 ] || fail '--bin-dir requires an absolute path'
            BIN_DIR=$2
            shift 2
            ;;
        --skip-build) SKIP_BUILD=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) fail "Unknown option: $1" ;;
    esac
done

case "$BIN_DIR" in
    /*) ;;
    *) fail '--bin-dir must be an absolute path' ;;
esac

BINARY=$SCRIPT_DIR/target/release/penguin
DESTINATION=$BIN_DIR/penguin
[ ! -d "$DESTINATION" ] || fail "$DESTINATION is a directory; refusing to replace it"
if [ -e "$DESTINATION" ] && [ ! -L "$DESTINATION" ]; then
    fail "$DESTINATION is a regular file; move it aside before installing"
fi

if [ "$SKIP_BUILD" -eq 0 ]; then
    [ -f "$SCRIPT_DIR/Cargo.toml" ] || fail 'Cargo.toml not found; use install.sh inside the penguin source checkout'
    command -v cargo >/dev/null 2>&1 || fail 'Rust/Cargo is required. Install Rust, then run this script again.'
    printf 'Building penguin (release)...\n'
    cargo build --release --locked --manifest-path "$SCRIPT_DIR/Cargo.toml" --target-dir "$SCRIPT_DIR/target"
fi

[ -f "$BINARY" ] && [ -x "$BINARY" ] || fail "Executable not found: $BINARY"
"$BINARY" --version

elevate() {
    command -v sudo >/dev/null 2>&1 || fail "Permission required for $BIN_DIR; use --bin-dir with a writable directory"
    printf 'Permission required to install in %s.\n' "$BIN_DIR"
    sudo "$@"
}

if ! mkdir -p "$BIN_DIR" 2>/dev/null; then
    elevate mkdir -p "$BIN_DIR"
fi
if [ -w "$BIN_DIR" ]; then
    ln -sfn "$BINARY" "$DESTINATION"
else
    elevate ln -sfn "$BINARY" "$DESTINATION"
fi

printf '\nInstalled: %s -> %s\n' "$DESTINATION" "$BINARY"
printf 'Try: %s demo\n' "$DESTINATION"
printf 'If your shell remembers an old penguin path, run: hash -r (zsh: rehash)\n'
case ":${PATH:-}:" in
    *":$BIN_DIR:"*) ;;
    *) printf 'Add %s to your shell PATH to use the penguin command.\n' "$BIN_DIR" ;;
esac
