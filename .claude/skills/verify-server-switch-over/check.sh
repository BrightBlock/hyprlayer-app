#!/bin/sh
# Checks the server switch-over model with klaw and compares the verdicts with expected.txt.
# Usage: check.sh [--only TEXT] [--out DIR]   (hyprlayer-verify's own options)
set -eu
cd "$(dirname "$0")/../../.."
exec cargo run -q --profile verify -p hyprlayer-verify -- server-switch-over "$@"
