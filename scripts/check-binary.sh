#!/bin/sh
# Fails when a program holds the home folder of the user who built it.
# usage: scripts/check-binary.sh PROGRAM
[ -s "$1" ] || { echo "there is no program at $1" >&2; exit 2; }
[ -n "$HOME" ] && [ "$HOME" != / ] || { echo "HOME is not set, so there is nothing to look for" >&2; exit 2; }
places=$(LC_ALL=C grep -a -o -F "$HOME" "$1")
# 1 means that nothing was found. A larger number means that grep could not look.
status=$?
[ "$status" -le 1 ] || { echo "$1 cannot be checked" >&2; exit 2; }
if [ "$status" = 0 ]; then
    found=$(printf '%s\n' "$places" | wc -l | tr -d ' ')
    echo "$1 holds the path of your home folder $found times. Build it with cargo in the folder of the repository." >&2
    exit 1
fi
echo "$1 does not hold the path of your home folder."
