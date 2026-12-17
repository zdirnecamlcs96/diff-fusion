#!/usr/bin/env bash
# Model-check every spec/tla/*.cfg with TLC.
#
# A config named Module_Variant.cfg checks Module.tla. A config whose first
# line is "\* EXPECT-VIOLATION: <Name>" passes only when TLC reports that
# property violated (plan § 0.4); every other config passes only when TLC
# finds no error.
#
#   TLA2TOOLS=/path/to/tla2tools.jar scripts/tlc.sh [cfg ...]
#
# Without TLA2TOOLS the jar is downloaded to $TMPDIR. TLC output goes to
# $TLC_OUT (default: $TMPDIR/tlc-out), one log per config.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TLA_VERSION="1.8.0"
TMP="${TMPDIR:-/tmp}"
JAR="${TLA2TOOLS:-$TMP/tla2tools-$TLA_VERSION.jar}"
OUT="${TLC_OUT:-$TMP/tlc-out}"
mkdir -p "$OUT"

if [[ ! -f "$JAR" ]]; then
  curl -fsSL -o "$JAR" \
    "https://github.com/tlaplus/tlaplus/releases/download/v$TLA_VERSION/tla2tools.jar"
fi

cfgs=("$@")
[[ ${#cfgs[@]} -eq 0 ]] && cfgs=("$ROOT"/spec/tla/*.cfg)

status=0
for cfg in "${cfgs[@]}"; do
  name="$(basename "$cfg" .cfg)"
  module="${name%%_*}"
  log="$OUT/$name.log"
  expect="$(sed -n '1s/^\\\* EXPECT-VIOLATION: *//p' "$cfg")"

  java -XX:+UseParallelGC -cp "$JAR" tlc2.TLC -workers auto -deadlock \
    -metadir "$OUT/$name.states" -config "$cfg" \
    "$ROOT/spec/tla/$module.tla" >"$log" 2>&1 && rc=0 || rc=$?

  if [[ -n "$expect" ]]; then
    if grep -qE "(Invariant|Temporal properties?) $expect.* (is|was) violated" "$log"; then
      echo "PASS $name (expected violation of $expect found)"
    else
      echo "FAIL $name (expected violation of $expect, TLC exit $rc)"; status=1
    fi
  elif [[ $rc -eq 0 ]] && grep -q "No error has been found" "$log"; then
    echo "PASS $name ($(grep -oE '[0-9,]+ distinct states found' "$log" | head -1))"
  else
    echo "FAIL $name (TLC exit $rc, see $log)"; status=1
    tail -40 "$log"
  fi
done
exit $status
