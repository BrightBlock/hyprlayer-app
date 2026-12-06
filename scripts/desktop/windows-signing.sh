#!/usr/bin/env bash
# Whether this run Authenticode-signs the Windows build, from the environment (docs/RELEASING.md):
#   scripts/desktop/windows-signing.sh
# Prints `signed` when every variable is set and `unsigned` when none is. Some but not all is a mistake
# that would otherwise ship an unsigned build, so it fails and names the missing ones.
set -euo pipefail

VARS=(AZURE_TENANT_ID AZURE_CLIENT_ID AZURE_CLIENT_SECRET
  HYPRLAYER_SIGNING_ENDPOINT HYPRLAYER_SIGNING_ACCOUNT HYPRLAYER_SIGNING_PROFILE)

missing=()
for var in "${VARS[@]}"; do [[ -n ${!var:-} ]] || missing+=("$var"); done
if ((${#missing[@]} == 0)); then
  echo signed
elif ((${#missing[@]} == ${#VARS[@]})); then
  echo unsigned
else
  echo "✗ Windows signing is half configured: set ${missing[*]} too, or unset the others (docs/RELEASING.md)" >&2
  exit 1
fi
