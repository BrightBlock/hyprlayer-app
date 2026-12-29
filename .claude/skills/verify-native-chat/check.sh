#!/bin/sh
# Checks the native chat models with klaw and compares the verdicts with expected.txt.
# Usage: check.sh [--only TEXT | --config NAME] [--audit N] [--every-value] [--out DIR] [--configs]   (hyprlayer-verify's own options)
set -eu
cd "$(dirname "$0")/../../.."
exec cargo run -q --profile verify -p hyprlayer-verify -- native-chat "$@"
