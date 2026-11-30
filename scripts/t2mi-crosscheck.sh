#!/usr/bin/env bash
# Cross-check gammity's T2-MI decapsulation against TSDuck (an independent implementation).
#
# For every combination of mode (normal / high efficiency), null packet deletion (NPD), ISSY and
# data field size, this script
#   1. generates a synthetic inner TS and encapsulates it into an outer T2-MI TS with the test
#      encapsulator (crates/gammity-ts/src/t2mi/testing.rs, packed mapping, no stuffing),
#   2. decapsulates it with gammity (must equal the inner TS byte for byte) and with
#      `tsp -P t2mi --pid <pid> --plp <plp>`,
#   3. compares the TSDuck output with gammity's.
#
# What TSDuck can confirm (observed with TSDuck 3.45 on the test VM): high efficiency mode
# without ISSY and without NPD. TSDuck cuts the last few packets of the stream (it replaces the
# outer packets one for one and does not flush), so its output must be a prefix of gammity's
# that misses at most about one data field's worth of packets. For the other combinations TSDuck ignores the ISSYI and
# NPD flags and does not strip the normal mode CRC-8 byte; those lines are printed as INFO and do
# not fail the script (gammity's own round trip is still enforced). So ISSY, NPD and normal mode
# remain unconfirmed by an independent decoder, and nothing here replaces a test with a real
# T2-MI feed.
#
# Run on the Linux VM (TSDuck's `tsp` is installed there), from the repository root:
#   scripts/t2mi-crosscheck.sh
set -euo pipefail

cd "$(dirname "$0")/.."

if ! command -v tsp >/dev/null 2>&1; then
    echo "tsp (TSDuck) not found in PATH" >&2
    exit 2
fi

cargo build -q -p gammity-ts --example t2mi_tool
tool=target/debug/examples/t2mi_tool
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

pid=4096
plp=3
failures=0
runs=0

"$tool" gen 2500 7 "$work/inner.ts"
inner_size=$(stat -c %s "$work/inner.ts")

for mode in normal hem; do
    for npd in 0 1; do
        for issyi in 0 1; do
            for field in 1000 1502 3001; do
                name="$mode-npd$npd-issy$issyi-f$field"
                runs=$((runs + 1))
                "$tool" encap "$work/inner.ts" "$work/$name.outer.ts" "$pid" "$plp" "$mode" "$npd" "$issyi" "$field"
                "$tool" decap "$work/$name.outer.ts" "$work/$name.gammity.ts" "$pid" "$plp" 2>"$work/$name.stats"

                if ! cmp -s "$work/inner.ts" "$work/$name.gammity.ts"; then
                    echo "FAIL $name: gammity output differs from the inner TS"
                    failures=$((failures + 1))
                    continue
                fi

                if ! tsp -I file "$work/$name.outer.ts" -P t2mi --pid "$pid" --plp "$plp" \
                    -O file "$work/$name.tsduck.ts" >"$work/$name.tsp.log" 2>&1; then
                    echo "FAIL $name: tsp failed"
                    cat "$work/$name.tsp.log"
                    failures=$((failures + 1))
                    continue
                fi

                tsduck_size=$(stat -c %s "$work/$name.tsduck.ts")
                missing=$(((inner_size - tsduck_size) / 188))
                max_tail=$((field / 187 + 4))
                prefix_ok=0
                if [ "$tsduck_size" -le "$inner_size" ] &&
                    cmp -s -n "$tsduck_size" "$work/inner.ts" "$work/$name.tsduck.ts"; then
                    prefix_ok=1
                fi

                if [ "$mode" = hem ] && [ "$npd" = 0 ] && [ "$issyi" = 0 ]; then
                    if [ "$prefix_ok" = 1 ] && [ "$missing" -le "$max_tail" ]; then
                        echo "ok   $name (TSDuck identical, $missing tail packets cut by tsp)"
                    else
                        echo "FAIL $name: TSDuck output is not a prefix of gammity's (missing $missing packets)"
                        failures=$((failures + 1))
                    fi
                elif [ "$prefix_ok" = 1 ] && [ "$missing" -le "$max_tail" ]; then
                    echo "ok   $name (TSDuck identical)"
                else
                    echo "INFO $name: gammity round trip ok; TSDuck differs (it ignores ISSY/NPD and the normal mode CRC-8)"
                fi
            done
        done
    done
done

echo "$runs combinations, $failures failures"
[ "$failures" -eq 0 ]
