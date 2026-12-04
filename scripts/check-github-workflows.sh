#!/usr/bin/env bash
# Reject browser steps in GitHub workflows.
set -eu
if [ "$#" -eq 0 ]; then
  shopt -s nullglob
  set -- .github/workflows/*.yml .github/workflows/*.yaml
fi
test "$#" -gt 0
if grep -Eil 'test:browser|playwright|xvfb|test/browser/scratch[.]sh|install.*chromium' "$@"; then
  printf '%s\n' 'Run browser suites only on a local host.' >&2
  exit 1
else
  status=$?
  [ "$status" -eq 1 ]
fi
