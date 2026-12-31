#!/bin/sh
# Builds the program for publishing, without this PC's folder names inside. For Git Bash.
set -e
cd "$(dirname "$0")"
home=$(cygpath -w "$HOME" | sed 's/\\/\\\\/g')
here=$(cygpath -w "$PWD" | sed 's/\\/\\\\/g')
cargo build --release --locked --target-dir target/publish --config \
  "target.x86_64-pc-windows-msvc.rustflags=[\"--remap-path-prefix=$home=home\",\"--remap-path-prefix=$here=NearQShare\"]"
