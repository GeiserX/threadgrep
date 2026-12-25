#!/bin/sh
# Prints the entry of one version from CHANGELOG.md. Fails when the entry is
# missing, has no date or is empty.
# usage: scripts/release-notes.sh VERSION [CHANGELOG]
version=$1
file=${2:-CHANGELOG.md}
[ -n "$version" ] && [ -r "$file" ] || { echo "usage: scripts/release-notes.sh VERSION [CHANGELOG]" >&2; exit 2; }
notes=$(awk -v start="## [$version] - " '
    /^## / || /^\[[^]]*\]: / { inside = 0 }
    index($0, start) == 1 && substr($0, length(start) + 1) ~ /^[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]$/ { inside = 1; next }
    inside { print }
' "$file")
if ! printf '%s' "$notes" | grep -q '[^[:space:]]'; then
    echo "$file has no entry with text that starts with: ## [$version] - YYYY-MM-DD" >&2
    exit 1
fi
printf '%s\n' "$notes"
