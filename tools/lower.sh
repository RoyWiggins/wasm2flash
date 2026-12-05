#!/bin/sh
# lower.sh IN.wasm OUT.wasm
# Rewrites a wasm module into the subset wasm2swf handles: every 64-bit integer
# op is lowered to 32-bit ones (AVM2 has no 64-bit ints), the JS-interface is
# legalized, sign-extension ops are expanded. Needs Binaryen's wasm-opt
# (version 116 or newer); set WASM_OPT to point at it.
set -e
WASM_OPT=${WASM_OPT:-wasm-opt}
exec "$WASM_OPT" "$1" \
  --enable-bulk-memory --enable-sign-ext --enable-nontrapping-float-to-int --enable-mutable-globals --enable-reference-types --enable-multivalue --enable-bulk-memory-opt \
  --strip-debug --legalize-js-interface --remove-non-js-ops --flatten --i64-to-i32-lowering \
  -O2 --signext-lowering -o "$2"
