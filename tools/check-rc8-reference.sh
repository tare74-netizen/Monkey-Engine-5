#!/usr/bin/env bash
# Verify the full inherited source tree and exact reference UI assets.
# No runtime is executed and no files are changed.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
baseline=bf51bfcc9251b747425b26dfd167f3dafa535c59
if ! git cat-file -e "$baseline^{commit}"; then
    printf 'RC8 baseline unavailable in local Git history.\n' >&2
    exit 1
fi
# The renamed 5.x.x.x project and the branch landing README are the only
# intentional differences from RC8. All inherited code/assets remain strict.
# Untracked files are not part of the inherited Git tree.
if ! git diff --quiet "$baseline" HEAD -- . ':(exclude)monkey-mount-5.x.x.x/**' ':(exclude)README.md'; then
    printf 'Committed inherited files outside the 5.x.x.x project and landing README differ from RC8:\n' >&2
    git diff --name-status "$baseline" HEAD -- . ':(exclude)monkey-mount-5.x.x.x/**' ':(exclude)README.md' >&2
    exit 1
fi
if ! git diff --cached --quiet "$baseline" -- . ':(exclude)monkey-mount-5.x.x.x/**' ':(exclude)README.md'; then
    printf 'Staged inherited files outside the 5.x.x.x project and landing README differ from RC8:\n' >&2
    git diff --cached --name-status "$baseline" -- . ':(exclude)monkey-mount-5.x.x.x/**' ':(exclude)README.md' >&2
    exit 1
fi
if ! git diff --quiet "$baseline" -- . ':(exclude)monkey-mount-5.x.x.x/**' ':(exclude)README.md'; then
    printf 'Tracked working inherited files outside the 5.x.x.x project and landing README differ from RC8:\n' >&2
    git diff --name-status "$baseline" -- . ':(exclude)monkey-mount-5.x.x.x/**' ':(exclude)README.md' >&2
    exit 1
fi
printf 'Inherited tracked code/assets match RC8 (product landing README excluded).\n'
check() {
    local expected="$1" path="$2" actual
    actual="$(git hash-object --no-filters "$path")"
    if [[ "$actual" != "$expected" ]]; then
        printf 'RC8 reference changed: %s\n' "$path" >&2
        exit 1
    fi
    printf 'RC8 reference unchanged: %s\n' "$path"
}
check da4cff2d0b27203c730a02bf977638564e3a6e40 rc6/vendor/kraken-runtime/src/ui.html
check da2b47904dba949e8c7826452d705cd505837d45 rc6/newui/icon0.png
check 585c71d8040cc97e6134e577123be5a2d703ce3b rc6/newui/monkey-mascot.webp
printf 'Reference tree and assets match RC8. This does not establish runtime parity.\n'
