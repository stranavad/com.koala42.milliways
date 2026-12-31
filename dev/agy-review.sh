#!/bin/bash
# usage: MILLIWAYS_PRIVATE="name|host|ip" agy-review.sh "instructions" file...
# Sends the files to the external Antigravity CLI for review, unless they match MILLIWAYS_PRIVATE.
set -euo pipefail
: "${MILLIWAYS_PRIVATE:?set it to a pattern of personal data}"
q="$1"; shift
body=""
for f in "$@"; do text=$(cat "$f"); body+=$'\n\n===== '"$f"$' =====\n'"$text"; done
found=0; grep -qiE "$MILLIWAYS_PRIVATE" <<<"$q$body" || found=$?
# Anything but "not found" counts, also a pattern that grep does not understand.
if [ "$found" != 1 ]; then echo "personal data found or not a valid pattern, nothing sent" >&2; exit 1; fi
cd "$(mktemp -d)" && exec agy --mode plan --sandbox --model gemini-4-neon-high --print-timeout 9m -p "$q

All material is below; do not use any tools, do not run commands, answer directly.$body"
