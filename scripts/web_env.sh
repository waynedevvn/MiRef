#!/usr/bin/env bash
# Source this before any wasm build that compiles `ring` (Apple clang cannot target wasm32).
# Homebrew's LLVM on a Mac; on Linux the distribution's clang does it.
if [ -x /opt/homebrew/opt/llvm/bin/clang ]; then
  export CC_wasm32_unknown_unknown=/opt/homebrew/opt/llvm/bin/clang
  export AR_wasm32_unknown_unknown=/opt/homebrew/opt/llvm/bin/llvm-ar
elif [ "$(uname -s)" = Linux ]; then
  export CC_wasm32_unknown_unknown="${CC_wasm32_unknown_unknown:-clang}"
  export AR_wasm32_unknown_unknown="${AR_wasm32_unknown_unknown:-llvm-ar}"
fi
