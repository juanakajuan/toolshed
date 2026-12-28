#!/bin/sh
# Copies the build folder of the main checkout into this new worktree, so only Toolshed itself is
# compiled and not its 700 dependencies. The copy shares its disk space on Btrfs and XFS.
set -eu
cd "$(dirname "$0")/.."
main=$(git worktree list --porcelain | sed -n '1s/^worktree //p')
if [ -e target ]; then
    echo "This worktree has a build folder already."
    exit
fi
if [ ! -d "$main/target" ]; then
    echo "$main has no build folder to copy. Run cargo test there first." >&2
    exit 1
fi
trap 'rm -rf target.part' EXIT INT TERM
cp -a --reflink=auto "$main/target" target.part
mv target.part target
# Cargo goes by file times, so it could take a program built from the main checkout for one built from here.
cargo clean --quiet --package toolshed
cargo clean --quiet --package toolshed --release
echo "Ready. Only Toolshed itself is left to compile."
