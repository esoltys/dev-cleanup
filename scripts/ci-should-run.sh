#!/usr/bin/env sh
set -eu

# Scope-gating helper for CI workflows.
# Usage: bash scripts/ci-should-run.sh <scope>
# Prints "true" or "false". Set CI_CHANGED_FILES (newline-separated) to override git diff.
scope="${1:-all}"

if [ -n "${CI_CHANGED_FILES:-}" ]; then
  changed="$CI_CHANGED_FILES"
elif [ -n "${GITHUB_BASE_REF:-}" ]; then
  changed="$(git diff --name-only "origin/${GITHUB_BASE_REF}...HEAD" 2>/dev/null || true)"
else
  changed="$(git diff --name-only HEAD~1..HEAD 2>/dev/null || true)"
fi

if [ -z "$changed" ]; then
  echo "true"
  exit 0
fi

matches_scope() {
  file="$1"
  case "$scope" in
    rust)
      case "$file" in
        *.rs|Cargo.toml|Cargo.lock|rules/*|.github/workflows/ci.yml) return 0 ;;
        *) return 1 ;;
      esac
      ;;
    *)
      return 0
      ;;
  esac
}

found="false"
OLD_IFS="$IFS"
IFS='
'
for f in $changed; do
  if matches_scope "$f"; then
    found="true"
    break
  fi
done
IFS="$OLD_IFS"
echo "$found"
