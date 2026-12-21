# Sourced by the CI test steps that compile with Forge. Turns the step's ZN_S3_* variables into Forge's shared
# build store settings. The store keys stay inside that one step: they are never written to GITHUB_ENV, so
# packaging, uploads and later steps do not see them. Without a bucket or a key, Forge builds without the store.
if [ -n "${ZN_S3_BUCKET:-}" ] && [ -n "${ZN_S3_ACCESS_KEY_ID:-}" ]; then
  export FORGE_STORE_S3_BUCKET="$ZN_S3_BUCKET"
  export FORGE_STORE_S3_ENDPOINT="${ZN_S3_ENDPOINT:-}"
  export FORGE_STORE_S3_REGION="${ZN_S3_REGION:-auto}"
  export FORGE_STORE_S3_ACCESS_KEY_ID="$ZN_S3_ACCESS_KEY_ID"
  export FORGE_STORE_S3_SECRET_ACCESS_KEY="${ZN_S3_SECRET_ACCESS_KEY:-}"
  export FORGE_STORE_S3_PATH_STYLE=true
  export FORGE_STORE_S3_PREFIX=forge/shared
  if [ "${ZN_S3_WRITE:-}" = true ]; then
    export FORGE_STORE_S3_READ_ONLY=false
  else
    export FORGE_STORE_S3_READ_ONLY=true
  fi
fi
