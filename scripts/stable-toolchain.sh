#!/usr/bin/env bash
# Runs a command with the latest stable Rust of rustup first in PATH, like CI,
# where there is rustup. A packaged toolchain, like Homebrew's, can be older
# and miss new lints. `rustup run` does not put the toolchain first in PATH,
# so cargo would still run clippy and rustfmt of such a toolchain. Hence the
# PATH.
set -euo pipefail

if command -v rustup >/dev/null; then
    PATH="$(dirname "$(rustup which --toolchain stable cargo)"):$PATH"
    export PATH
fi

exec "$@"
