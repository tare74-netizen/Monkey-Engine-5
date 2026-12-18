#!/usr/bin/env bash
# Build the independent host library and its local graphical laboratory.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
bash tools/check-rc8-reference.sh
python3 -B tools/check-rc8-ui-coverage.py
python3 -B tools/test_local_api.py
node tests/archive-metadata-compare.test.cjs
node tests/library-ui.test.cjs
node tests/ps5-web-refresh.test.cjs
node tests/gamepad-ui.test.cjs
cargo clippy --locked --release --all-targets -- -D warnings
cargo test --locked --release
cargo build --locked --release --bins --examples
bash tools/build-diagnostics-host.sh
python3 -B tools/test_diagnostics_module.py
python3 -B tools/test_local_backend.py
./target/release/monkey-mount-5 self-check
(
  tmp="$(mktemp -d)"
  trap 'rm -rf -- "$tmp"' EXIT
  printf 'ordinary host cache smoke fixture\n' > "$tmp/sample"
  ./target/release/banana-cache init "$tmp/cache" 1048576
  ./target/release/banana-cache put "$tmp/cache" "$tmp/sample"
  ./target/release/banana-cache put "$tmp/cache" "$tmp/sample"
  ./target/release/banana-cache verify "$tmp/cache"
  ./target/release/banana-cache status "$tmp/cache"
)
printf '\nLinux host CLI: %s\n' "$PWD/target/release/monkey-mount-5"
case "${1:-}" in
  "") ;;
  --ui) exec python3 tools/local_ui.py --port 8765 ;;
  *) printf 'Usage: bash tools/build-linux.sh [--ui]\n' >&2; exit 2 ;;
esac
