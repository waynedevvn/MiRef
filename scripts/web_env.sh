#!/usr/bin/env bash
# Source this before any wasm build that compiles `ring` (Apple clang cannot target wasm32).
export CC_wasm32_unknown_unknown=/opt/homebrew/opt/llvm/bin/clang
export AR_wasm32_unknown_unknown=/opt/homebrew/opt/llvm/bin/llvm-ar
