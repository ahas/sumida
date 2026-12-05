#!/usr/bin/env bash
#
# Runs the integration tests one at a time.
#
# This suite's harness wipes and rebuilds the whole database as each test binary starts
# (`Migrator::fresh`). But `cargo test` launches several test binaries at once, so one wipes the
# tables while another is still running. The symptom is a different test failing with 401, 403 or 500
# each time, while the same binary run alone passes cleanly, so a real failure cannot be told from a
# false one.
#
# So the targets are passed one at a time. Unit tests use no database, so they still run together.
#
# Usage: bash scripts/test/suite.sh [extra arguments for cargo test...]
#
#   SUMIDA_TEST_FEATURES=...   features to enable (default: e2e/system-settings)
#
# Requires: Postgres and Redis running, and the database `.env.e2e` names ending in `_test`;
#       the harness checks this and stops otherwise. This suite wipes every table on each run.

set -uo pipefail

cd "$(dirname "$0")/../.." || exit 1

FEATURES="${SUMIDA_TEST_FEATURES:-e2e/system-settings}"

failed=()

run() {
  local label="$1"
  shift

  printf '\n\033[1m── %s\033[0m\n' "$label"

  if ! cargo test --features "$FEATURES" "$@" "${EXTRA[@]}"; then
    failed+=("$label")
  fi
}

EXTRA=("$@")

# The ones that do not touch the database. Run together, they do not push each other out.
run "unit" --workspace --exclude basic --lib

# Integration test targets, one at a time.
for target in $(find api/tests -maxdepth 1 -name '*.rs' -printf '%f\n' | sed 's/\.rs$//' | sort); do
  run "api::$target" -p api --test "$target"
done

printf '\n'

if [ ${#failed[@]} -eq 0 ]; then
  printf '\033[32mall passed\033[0m\n'
  exit 0
fi

printf '\033[31mfailed: %s\033[0m\n' "${failed[*]}"
exit 1
