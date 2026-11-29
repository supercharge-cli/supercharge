#!/usr/bin/env bash
# Build a template using the checked-out daemon and the CLI version pinned in its Dockerfile.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
template="${1:?Supply the E2B template alias to rebuild}"
: "${E2B_API_KEY:?Set the E2B API key for the target account}"
binary="$root/target-e2b-release/release/supercharge-superagent-server"
if [ ! -x "$binary" ]; then
  echo 'Build the daemon for Ubuntu 24.04 in target-e2b-release before running this script.' >&2
  exit 1
fi
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
cp -a "$root/sandbox/e2b-agent-template/"{browser-runtime,wake-http,plugin-api,entrypoint.sh,Dockerfile} "$stage/"
cp "$binary" "$stage/daemon-patched"
python3 - "$stage/Dockerfile" <<'PY'
from pathlib import Path
import sys
path = Path(sys.argv[1]); source = path.read_text()
old = '''    && curl -fsSL --retry 5 -o /usr/local/bin/supercharge-superagent-server \\
      "https://github.com/supercharge-cli/supercharge-releases/releases/download/v${SUPERCHARGE_VERSION}/supercharge-superagent-server-linux-x86_64" \\
    && chmod +x /usr/local/bin/supercharge /usr/local/bin/supercharge-superagent-server \\
    && ln -sfn /usr/local/bin/supercharge /usr/local/bin/sc'''
new = '''    && chmod +x /usr/local/bin/supercharge \\
    && ln -sfn /usr/local/bin/supercharge /usr/local/bin/sc
COPY daemon-patched /usr/local/bin/supercharge-superagent-server'''
if old not in source:
    raise SystemExit('Template installer changed; inspect it before rebuilding.')
path.write_text(source.replace(old, new, 1))
PY
printf 'Daemon SHA-256: '
sha256sum "$binary" | cut -d' ' -f1
cd "$stage"
e2b template create "$template" -d Dockerfile --cpu-count "${SUPERCHARGE_E2B_CPU_COUNT:-8}" --memory-mb "${SUPERCHARGE_E2B_MEMORY_MB:-8192}"
