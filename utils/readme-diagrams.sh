#!/usr/bin/env bash
# Regenerate assets/readme/how-it-works-{light,dark}.svg from the Archify source.
# Usage: utils/readme-diagrams.sh   (set ARCHIFY to the archify skill directory)
set -euo pipefail

archify="${ARCHIFY:-$HOME/.claude/skills/archify}"
if [[ ! -f "$archify/bin/archify.mjs" ]]; then
  echo "error: archify not found at $archify; set ARCHIFY" >&2
  exit 1
fi

cd "$(git rev-parse --show-toplevel)"
work="$(mktemp -d)"
trap 'rm -rf "${work:?}"' EXIT

if ! node "$archify/bin/archify.mjs" finalize architecture \
  assets/readme/source/how-it-works.json "$work/how-it-works.html" \
  --repo-root . --quality showcase --json >"$work/finalize.json"; then
  cat "$work/finalize.json" >&2
  exit 1
fi

for theme in light dark; do
  rm -f "assets/readme/how-it-works-$theme.svg"
  node "$archify/bin/export-svg.mjs" "$work/how-it-works.html" \
    "assets/readme/how-it-works-$theme.svg" "$theme"
done
