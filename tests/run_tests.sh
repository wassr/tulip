#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# End-to-end test runner for Tulip positive and negative fixtures.

set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TULIP="$ROOT/target/debug/tulip"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

cargo build --offline --manifest-path "$ROOT/Cargo.toml" >/dev/null

pass=0
fail=0
skip=0

has_uxn2=0
if command -v uxn2 >/dev/null 2>&1; then
    has_uxn2=1
fi

echo "== Positive fixtures =="
for file in "$ROOT"/tests/fixtures/pos/*.tul; do
    first="$(head -n 1 "$file")"
    name="$(basename "$file" .tul)"
    if [[ "$first" == "// expect: stdout="* ]]; then
        expected="${first#// expect: stdout=}"
        out_rom="$TMP/$name.rom"
        if ! "$TULIP" asm "$file" -o "$out_rom" -s --color never >"$TMP/$name.out" 2>"$TMP/$name.err"; then
            echo "FAIL [pos] $name (assembly failed)"
            cat "$TMP/$name.err"
            fail=$((fail + 1))
            continue
        fi
        if [[ ! -s "$out_rom.sym" ]]; then
            echo "FAIL [pos] $name (missing or empty .sym)"
            fail=$((fail + 1))
            continue
        fi
        if [[ "$has_uxn2" -eq 1 ]]; then
            actual="$(uxn2 "$out_rom")"
            if [[ "$actual" != "$expected" ]]; then
                echo "FAIL [pos] $name (expected '$expected', got '$actual')"
                fail=$((fail + 1))
                continue
            fi
        else
            skip=$((skip + 1))
        fi
        echo "PASS [pos] $name"
        pass=$((pass + 1))
    fi
done

echo "== Check & warning flags =="
if "$TULIP" check "$ROOT/tests/fixtures/pos/lib_only.tul" --color never 2>"$TMP/check.err"; then
    echo "PASS [check] lib_only"
    pass=$((pass + 1))
else
    echo "FAIL [check] lib_only"
    cat "$TMP/check.err"
    fail=$((fail + 1))
fi

if (cd "$TMP" && "$TULIP" asm "$ROOT/tests/fixtures/pos/warnings_device.tul" -w as-error --quiet); then
    echo "FAIL [warn] expected -w as-error to fail"
    fail=$((fail + 1))
else
    echo "PASS [warn] as-error fails quietly"
    pass=$((pass + 1))
fi

if (cd "$TMP" && "$TULIP" asm "$ROOT/tests/fixtures/pos/warnings_device.tul" -w no-device-overlap,no-device-size,as-error -o "$TMP/nowarn.rom" 2>"$TMP/nowarn.err"); then
    if [[ -s "$TMP/nowarn.err" ]]; then
        echo "FAIL [warn] expected suppressed warnings to emit nothing"
        cat "$TMP/nowarn.err"
        fail=$((fail + 1))
    else
        echo "PASS [warn] suppressed cleanly"
        pass=$((pass + 1))
    fi
else
    echo "FAIL [warn] suppressed run failed"
    cat "$TMP/nowarn.err"
    fail=$((fail + 1))
fi

echo "== Negative fixtures =="
for file in "$ROOT"/tests/fixtures/neg/*.tul; do
    first="$(head -n 1 "$file")"
    name="$(basename "$file" .tul)"
    if [[ "$first" != "// expect-error:"* ]]; then
        continue
    fi
    code="${first#// expect-error: }"
    if (cd "$TMP" && "$TULIP" asm "$file" --color never >"$TMP/$name.out" 2>"$TMP/$name.err"); then
        echo "FAIL [neg] $name (unexpectedly succeeded, expected $code)"
        fail=$((fail + 1))
        continue
    fi
    if ! grep -q "$code" "$TMP/$name.err"; then
        echo "FAIL [neg] $name (missing code $code in stderr)"
        cat "$TMP/$name.err"
        fail=$((fail + 1))
        continue
    fi
    echo "PASS [neg] $name ($code)"
    pass=$((pass + 1))
done

echo "== Stdlib & examples =="
for lib in hash2d trig8 math memory random int32 fix88 string numfmt ulz rle arena varvara/sys varvara/audio varvara/console varvara/controller varvara/datetime varvara/file varvara/mouse varvara/screen; do
    if "$TULIP" check "$ROOT/stdlib/$lib.tul" -i "$ROOT/stdlib" --color never 2>"$TMP/stdlib_$(basename "$lib").err"; then
        echo "PASS [check] stdlib/$lib.tul"
        pass=$((pass + 1))
    else
        echo "FAIL [check] stdlib/$lib.tul"
        cat "$TMP/stdlib_$(basename "$lib").err"
        fail=$((fail + 1))
    fi
done

# Verify TULIP_PATH module discovery without -i.
if TULIP_PATH="$ROOT/stdlib" "$TULIP" check "$ROOT/examples/hello.tul" --color never 2>"$TMP/tulip_path.err"; then
    echo "PASS [env] TULIP_PATH resolves stdlib imports"
    pass=$((pass + 1))
else
    echo "FAIL [env] TULIP_PATH did not resolve stdlib imports"
    cat "$TMP/tulip_path.err"
    fail=$((fail + 1))
fi

for ventry in "varvara/console:TEST_STDLIB_VARVARA_CONSOLE:hi:ok 42 beef 10100101" "varvara/file:TEST_STDLIB_VARVARA_FILE:OK" "varvara/datetime:TEST_STDLIB_VARVARA_DATETIME:OK" "varvara/audio:TEST_STDLIB_VARVARA_AUDIO:OK"; do
    vlib="${ventry%%:*}"
    rest="${ventry#*:}"
    vflag="${rest%%:*}"
    vexp="${rest#*:}"
    vbase="$(basename "$vlib")"
    vrom="$TMP/stdlib_v_${vbase}.rom"
    if "$TULIP" asm "$ROOT/stdlib/$vlib.tul" -i "$ROOT/stdlib" -d "$vflag" --dce --opt-epilogue -o "$vrom" --color never 2>"$TMP/st_v_${vbase}.err"; then
        if [[ "$has_uxn2" -eq 1 ]]; then
            actual="$(cd "$TMP" && uxn2 "$vrom")"
            if [[ "$actual" == "$vexp" ]]; then
                echo "PASS [stdlib-test] $vlib"
                pass=$((pass + 1))
            else
                echo "FAIL [stdlib-test] $vlib (expected '$vexp', got '$actual')"
                fail=$((fail + 1))
            fi
        else
            echo "PASS [stdlib-test] $vlib (assembled)"
            pass=$((pass + 1))
        fi
    else
        echo "FAIL [stdlib-test] $vlib (assembly failed)"
        cat "$TMP/st_v_${vbase}.err"
        fail=$((fail + 1))
    fi
done

for entry in hash2d:HASH2D trig8:TRIG8 math:MATH memory:MEMORY random:RANDOM int32:INT32 fix88:FIX88 string:STRING numfmt:NUMFMT ulz:ULZ rle:RLE arena:ARENA; do
    lib="${entry%%:*}"
    flag="TEST_STDLIB_${entry##*:}"
    out_rom="$TMP/stdlib_$lib.rom"
    if "$TULIP" asm "$ROOT/stdlib/$lib.tul" -i "$ROOT/stdlib" -d "$flag" --dce --opt-epilogue -o "$out_rom" --color never 2>"$TMP/st_$lib.err"; then
        if [[ "$has_uxn2" -eq 1 ]]; then
            if out="$(uxn2 "$out_rom")"; then
                if printf '%s\n' "$out" | grep -qx 'FAIL'; then
                    echo "FAIL [stdlib-test] $lib (FAIL reported)"
                    fail=$((fail + 1))
                else
                    echo "PASS [stdlib-test] $lib"
                    pass=$((pass + 1))
                fi
            else
                echo "FAIL [stdlib-test] $lib (non-zero uxn2 exit)"
                fail=$((fail + 1))
            fi
        else
            echo "PASS [stdlib-test] $lib (assembled)"
            pass=$((pass + 1))
        fi
    else
        echo "FAIL [stdlib-test] $lib (assembly failed)"
        cat "$TMP/st_$lib.err"
        fail=$((fail + 1))
    fi
done

for ex in hello fizzbuzz entities; do
    out_rom="$TMP/ex_$ex.rom"
    if "$TULIP" asm "$ROOT/examples/$ex.tul" -i "$ROOT/stdlib" -o "$out_rom" --color never 2>"$TMP/ex_$ex.err"; then
        if [[ "$has_uxn2" -eq 1 ]]; then
            uxn2 "$out_rom" >"$TMP/ex_$ex.out"
            case "$ex" in
                hello)    expected="Hello, world!" ;;
                fizzbuzz) expected="1" ;;
                entities) expected="Entity HP:" ;;
            esac
            if head -n 1 "$TMP/ex_$ex.out" | grep -qx "$expected"; then
                echo "PASS [example] $ex"
                pass=$((pass + 1))
            else
                echo "FAIL [example] $ex (unexpected stdout)"
                cat "$TMP/ex_$ex.out"
                fail=$((fail + 1))
            fi
        else
            echo "PASS [example] $ex (assembled)"
            pass=$((pass + 1))
        fi
    else
        echo "FAIL [example] $ex (assembly failed)"
        cat "$TMP/ex_$ex.err"
        fail=$((fail + 1))
    fi
done

if "$TULIP" asm "$ROOT/examples/screen_sprite.tul" -i "$ROOT/stdlib" -o "$TMP/ex_screen.rom" --color never 2>"$TMP/ex_screen.err"; then
    echo "PASS [example] screen_sprite (assembled)"
    pass=$((pass + 1))
else
    echo "FAIL [example] screen_sprite"
    cat "$TMP/ex_screen.err"
    fail=$((fail + 1))
fi

echo "== Summary: $pass passed, $fail failed, $skip skipped (uxn2) =="
[[ "$fail" -eq 0 ]]
