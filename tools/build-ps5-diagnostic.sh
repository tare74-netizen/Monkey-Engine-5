#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Validated PS5 diagnostic build profile; no execution or deployment.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
if (( $# != 0 )); then
    echo 'Usage: bash tools/build-ps5-diagnostic.sh' >&2
    exit 2
fi
exec bash tools/probe-platform-link.sh --sdk-std-probe --abi11 --ps5-observe --application-io
