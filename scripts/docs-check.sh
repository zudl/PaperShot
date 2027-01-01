#!/bin/bash
set -uo pipefail
cd "$(dirname "$0")/.." || exit 2

CAPS="README.md:720
BUILDING.md:300
CONTRIBUTING.md:210
SECURITY.md:190
docs/hotkeys.md:420
docs/client.md:2400
docs/linux.md:450
docs/server.md:1400
docs/branding.md:850
docs/releases.md:230
docs/images/CREDITS.md:560"

errors=0
fail() { echo "docs: $1"; errors=1; }

while IFS=: read -r doc cap; do
    [ -f "$doc" ] || { fail "$doc missing"; continue; }
    words=$(wc -w <"$doc" | tr -d ' ')
    if [ "$words" -gt "$cap" ]; then
        fail "$doc: $words words, cap $cap: compact it"
    elif [ $((words * 10)) -gt $((cap * 9)) ]; then
        echo "docs: warning: $doc at $words of $cap words, compact in the next sweep"
    fi
done <<<"$CAPS"

docs=()
while IFS= read -r doc; do [ -f "$doc" ] && docs+=("$doc"); done < <(cut -d: -f1 <<<"$CAPS")

# Not those at the root: a checkout may have notes of its own there. Without git, in an unpacked archive, none.
{ ! git rev-parse 2>/dev/null || git ls-files --cached --others --exclude-standard -z -- '*.md' ':(exclude,glob)*.md' || exit 1; } | (
    while IFS= read -r -d '' file; do
        for doc in "${docs[@]}"; do
            [ "$file" = "$doc" ] && continue 2
        done
        fail "$file is not registered: merge it into an existing doc"
    done
    exit "$errors"
) || errors=1

if refs="$({ grep -ohE '(^|[ `(])(docs|scripts|client|server)/[A-Za-z0-9_./-]*[A-Za-z0-9_]' "${docs[@]}" || [ "$?" -eq 1 ]; } |
    { grep -E '\.(md|sh|py|rs|sql|toml|yml)$' || [ "$?" -eq 1 ]; } | sed -E 's/^[ `(]//' | sort -u)"; then
    while IFS= read -r ref; do
        [ -z "$ref" ] || [ -e "$ref" ] || fail "dead path $ref"
    done <<<"$refs"
else
    fail 'dead path scan failed'
fi

cyrillic="$(perl -CSD -ne 'print "$ARGV:$.\n" if /\p{Cyrillic}/; close ARGV if eof' "${docs[@]}")" || fail "Perl language check failed"
[ -z "$cyrillic" ] || fail "not English: $cyrillic"

exit $errors
