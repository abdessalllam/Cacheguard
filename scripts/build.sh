#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SRC="${ROOT_DIR}/hooks/cacheguard.rs"
OUT="${ROOT_DIR}/hooks/cacheguard"

rustc -D warnings -O -C strip=symbols "${SRC}" -o "${OUT}"
chmod +x "${OUT}"
echo "Built ${OUT} ($(wc -c < "${OUT}" | tr -d ' ') bytes)"
