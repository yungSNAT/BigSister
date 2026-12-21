#!/usr/bin/env bash
# Mutation tests the src/ lines that merged pull requests changed.
# Usage: bash mutation-pass.sh before|after <pr>...
# before: checks out each merge commit and mutates its own diff.
# after: stays on this branch, where those lines have not moved.
set -euo pipefail
# Checking out a merge commit removes this file, so run from a copy.
if [[ -z ${MUTATION_PASS_COPY:-} ]]; then
  copy=$(mktemp)
  cp "$0" "$copy"
  MUTATION_PASS_COPY=1 exec bash "$copy" "$@"
fi
mode=$1
shift
declare -A merge=([223]=f2ad4f94d2deaa1f4c2c5f73340d5792dbfa8049
  [224]=cf616d577df21e99a0aeff575d3373ce17f4ed06
  [225]=bfb431e607088c8bc0d383b1c4034277e5cd0853)
export CARGO_PROFILE_TEST_DEBUG=0 CARGO_TERM_COLOR=never
work=$(mktemp -d)
git fetch -q --unshallow origin 2>/dev/null || git fetch -q origin || true
start_ref=$(git rev-parse HEAD)
if ! command -v cargo-mutants > /dev/null; then
  cargo install --locked --quiet cargo-mutants@27.1.0
fi
cargo mutants --version
for pr in "$@"; do
  m=${merge[$pr]}
  git diff "$m^1" "$m" -- 'src/*.rs' > "$work/$pr.diff"
  if [[ $mode == before ]]; then git checkout -q --detach "$m"; else git checkout -q --detach "$start_ref"; fi
  echo "=== PR #$pr ($mode) at $(git rev-parse --short HEAD), diff $(grep -c '^+++ ' "$work/$pr.diff") files"
  out="$work/out-$pr"
  mkdir -p "$out"
  s=$SECONDS
  code=0
  cargo mutants --no-config --no-shuffle --in-place --jobs 1 --in-diff "$work/$pr.diff" \
    --cargo-arg=--locked --timeout 90 --output "$out" > "$out/log.txt" 2>&1 || code=$?
  git checkout -q -- . || true
  echo "exit $code in $((SECONDS - s)) s"
  grep -iE 'found [0-9]+ mutants|mutants tested' "$out/log.txt" || tail -n 20 "$out/log.txt"
  for kind in caught missed timeout unviable; do
    echo "$kind: $(grep -cs . "$out/mutants.out/$kind.txt" || true)"
  done
  for kind in missed timeout; do
    if [[ -s $out/mutants.out/$kind.txt ]]; then
      echo "--- $kind"
      cat "$out/mutants.out/$kind.txt"
    fi
  done
done
git checkout -q --detach "$start_ref"
