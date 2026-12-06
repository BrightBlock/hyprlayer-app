#!/usr/bin/env bash
# Authenticode-signs Windows files in place with Azure Artifact Signing (formerly Trusted Signing), from inside
# the windows builder. jsign reads AZURE_TENANT_ID, AZURE_CLIENT_ID and AZURE_CLIENT_SECRET itself, so the secret
# is in no argument list. The certificates last three days: the RFC 3161 timestamp keeps a signature valid.
#   scripts/desktop/sign-windows.sh <file>...
set -euo pipefail

endpoint=${HYPRLAYER_SIGNING_ENDPOINT:?}
endpoint=${endpoint#https://}
exec java -jar /opt/jsign.jar --storetype TRUSTEDSIGNING --keystore "${endpoint%/}" \
  --alias "${HYPRLAYER_SIGNING_ACCOUNT:?}/${HYPRLAYER_SIGNING_PROFILE:?}" \
  --tsaurl http://timestamp.acs.microsoft.com --tsmode RFC3161 "$@"
