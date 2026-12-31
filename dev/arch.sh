#!/bin/bash
# usage: arch.sh "command"   The computer is user@host in dev/arch-host (not in git) or MILLIWAYS_ARCH.
# Copies the source to an Arch computer and runs a command there. Writes only to ~/terminus-build,
# with a Rust toolchain of its own; needs no sudo.
set -euo pipefail
P=$(cd "$(dirname "$0")/.." && pwd)
H=${MILLIWAYS_ARCH:-$(cat "$P/dev/arch-host" 2>/dev/null || true)}
: "${H:?write user@host of an Arch computer into dev/arch-host}"
ssh -o BatchMode=yes $H 'mkdir -p ~/terminus-build/src ~/terminus-build/tmp'
rsync -a --delete --exclude target --exclude .git --exclude .claude --exclude /dev/arch-host \
  --exclude '/packaging/arch/src' --exclude '/packaging/arch/pkg' --exclude '/packaging/arch/*.pkg.tar*' "$P/" $H:terminus-build/src/
ssh -o BatchMode=yes $H "bash -s" <<R
set -euo pipefail
B=\$HOME/terminus-build
export RUSTUP_HOME=\$B/rustup CARGO_HOME=\$B/cargo CARGO_TARGET_DIR=\$B/target TMPDIR=\$B/tmp PATH=\$B/cargo/bin:\$PATH
if [ ! -x \$B/cargo/bin/cargo ]; then
  curl -sSf --proto '=https' https://sh.rustup.rs -o \$B/tmp/rustup.sh
  sh \$B/tmp/rustup.sh -y --no-modify-path --profile minimal --default-toolchain none >/dev/null 2>&1
fi
cd \$B/src
$1
R
