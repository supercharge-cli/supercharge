#!/usr/bin/env bash
# Build the Vectra-enabled E2B image in E2B Cloud. The Docker build compiles
# vectra-chat remotely and downloads the matching published Supercharge release.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
template="${1:?Supply a new E2B template alias (use a QA alias before rollout)}"
cloud_infra="${2:-$root/cloud-infra}"
source="$cloud_infra/tools/vectra-chat"
if [ ! -f "$source/Cargo.toml" ] || [ ! -f "$source/Cargo.lock" ] || [ ! -d "$source/src" ]; then
  echo "Vectra CLI source not found at $source" >&2
  exit 1
fi

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
cp -a "$root/sandbox/e2b-agent-template/." "$stage/"
mkdir -p "$stage/vectra-chat"
cp "$source/Cargo.toml" "$source/Cargo.lock" "$stage/vectra-chat/"
cp -a "$source/src" "$stage/vectra-chat/"

cd "$stage"
e2b template create "$template" -d Dockerfile \
  --cpu-count "${SUPERCHARGE_E2B_CPU_COUNT:-16}" \
  --memory-mb "${SUPERCHARGE_E2B_MEMORY_MB:-16384}"

e2b template list | rg -F "$template"

# Only the designated release build publishes the shared user-space runtime.
if [[ -n "${VECTRA_RUNTIME_RELEASE_DIR:-}" ]]; then
  cd "$OLDPWD"
  : "${VECTRA_RUNTIME_UPLOAD_URL:?Set a scoped HTTPS PUT destination for the signed runtime}"
  "${VECTRA_RUNTIME_CANARY:?Set the executable that validates the newly built template}" "$template"
  bash "$cloud_infra/apps/gateway/publish-runtime.sh" "$VECTRA_RUNTIME_RELEASE_DIR"
fi
