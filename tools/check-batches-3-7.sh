#!/usr/bin/env bash
# Host-only combined regression gate. No console, deployment or installation.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
if (( $# > 0 )); then echo 'Usage: bash tools/check-batches-3-7.sh' >&2; exit 2; fi
printf '\n=== Revision and local changes ===\n'
git rev-parse HEAD
git status --short
rustc -Vv
cargo -V
printf '\n=== New combined host tests ===\n'
# Fail if the test module is missing or Cargo selects zero tests.
listed="$(cargo test --locked --release --lib validation_batches_3_7:: -- --list)"
printf '%s\n' "$listed"
for n in 3 4 5 6 7; do
    if ! grep -Eq "^validation_batches_3_7::batch${n}_[^:]+: test$" <<< "$listed"; then
        echo "Missing batch $n test" >&2; exit 1
    fi
done
# Bound hangs (e.g. worker shutdown) rather than reporting them as successes.
timeout 300 cargo test --locked --release --lib validation_batches_3_7:: -- --test-threads=1
printf '\n=== Existing full host gate (including UI and real C collector) ===\n'
bash tools/build-linux.sh
printf '\nBATCHES 3-7 HOST REGRESSION PASS; TARGET RUNTIME NOT TESTED\n'
