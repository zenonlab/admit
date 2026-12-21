#!/bin/sh
# Model-check the door (Door.tla) with TLC. Usage: TLA2TOOLS=<path to tla2tools.jar> sh spec/check.sh
# Door.cfg and DoorCap1.cfg (today's rules, 2 and 1 units of memory) MUST pass, and DoorLimit.cfg (the faulty rules of
# 2026-12-19 WITH wait-limit-s: the limit alone ends every wait) too. Each negative check MUST FAIL, or
# the model proves nothing: DoorOld.cfg (both rules of 2026-12-19 off), DoorEqualRank.cfg (a job ranked equal to the
# job it ends after), DoorOwnBan.cfg (a waiting request never stops what it needs), DoorHoldForever.cfg (2026-12-20:
# no reclaim, an endless worker keeps the room forever). Exit 0 only when all answer so.
set -u
[ -n "${TLA2TOOLS:-}" ] && [ -f "$TLA2TOOLS" ] || { echo "REFUSED: TLA2TOOLS must name tla2tools.jar"; exit 2; }
command -v java > /dev/null || { echo "REFUSED: java not found (TLC needs Java 11 or later)"; exit 2; }
cd "$(dirname "$0")" || exit 2
out=${TMPDIR:-/tmp}/door-tlc.$$
mkdir -p "$out"
rc=0
tlc() { java -XX:+UseParallelGC -cp "$TLA2TOOLS" tlc2.TLC -workers auto -metadir "$out/$1" -config "$1.cfg" Door.tla > "$out/$1.log" 2>&1; }
for pos in Door DoorCap1 DoorLimit; do
  tlc "$pos"; c=$?
  if [ "$c" -eq 0 ]; then echo "$pos: GREEN ($(grep -o '[0-9,]* distinct states found' "$out/$pos.log" | head -n 1))"
  else echo "$pos: RED (exit $c): $(grep -m 1 -E 'Error|violated|Deadlock' "$out/$pos.log")"; rc=1; fi
done
for neg in DoorOld DoorEqualRank DoorOwnBan DoorHoldForever; do
  tlc "$neg"; c=$?
  if [ "$c" -ne 0 ] && grep -q -E "is violated|were violated|Deadlock reached" "$out/$neg.log"; then echo "$neg: failed as it must ($(grep -m 1 -E "violated|Deadlock" "$out/$neg.log"))"
  elif [ "$c" -ne 0 ]; then echo "$neg: BROKEN, failed for another reason than a violation: $(grep -m 1 -E "Error" "$out/$neg.log")"; rc=1
  else echo "$neg: BLIND, the negative check passed (the model proves nothing)"; rc=1; fi
done
echo "logs: $out"
exit "$rc"
