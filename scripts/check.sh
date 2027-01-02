#!/usr/bin/env bash
# Run the same library checks locally and in CI.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ $# -gt 1 || ( $# -eq 1 && $1 != --all ) ]]; then
    echo "Usage: scripts/check.sh [--all]" >&2
    exit 2
fi
export CARGO_BUILD_WARNINGS=deny
cargo fmt --all --check
scripts/check-deps.sh
# A planted fault of the crash tests that no longer fits the code would show only in a full run.
for fault in crates/store/tests/crash/faults/*.patch; do
    git apply --check "$fault" || { echo "$fault no longer fits the code" >&2; exit 1; }
done
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo nextest run --workspace --all-features --locked
cargo test --workspace --doc --all-features --locked
cargo deny --locked --all-features check
