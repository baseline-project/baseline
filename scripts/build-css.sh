#!/bin/sh
# Rebuild crates/baseline-ui/assets/admin.css from admin.src.css + tokens.css (Tailwind v4 CLI).
# Run after changing the stylesheet or any template that uses Tailwind utilities. Commit the result.
set -eu
cd "$(dirname "$0")/../crates/baseline-ui"
tailwindcss --input assets/admin.src.css --output assets/admin.css --minify
printf '%s bytes\n' "$(wc -c < assets/admin.css | tr -d ' ')"
