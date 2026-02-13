#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LIST_PATH="${WASI_OK_LIST:-${ROOT_DIR}/wasi-ok-packages.txt}"
TARGET="${WASI_TARGET:-wasm32-wasip2}"
CARGO_BIN="${CARGO:-cargo}"

if [[ ! -f "${LIST_PATH}" ]]; then
  echo "WASI OK list not found: ${LIST_PATH}" >&2
  exit 1
fi

while IFS= read -r pkg; do
  if [[ -z "${pkg}" || "${pkg}" =~ ^# ]]; then
    continue
  fi
  echo "==> ${pkg}"
  "${CARGO_BIN}" build -p "${pkg}" --target "${TARGET}" --release

done < "${LIST_PATH}"
