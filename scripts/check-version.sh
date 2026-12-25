#!/bin/sh
# Fails when the version of a release tag is not the version of the program.
# usage: scripts/check-version.sh TAG
tag=$1
[ -n "$tag" ] || { echo "usage: scripts/check-version.sh TAG" >&2; exit 2; }
# The version of the package named threadgrep, from the manifest and the lock file.
manifest=$(sed -n '/^\[package\]/,/^\[dependencies\]/s/^version = "\(.*\)"$/\1/p' Cargo.toml)
lock=$(awk '/^name = "threadgrep"$/ { getline; gsub(/^version = "|"$/, ""); print }' Cargo.lock)
for found in "Cargo.toml:$manifest" "Cargo.lock:$lock"; do
    if [ "v${found#*:}" != "$tag" ]; then
        echo "The tag is $tag, but ${found%%:*} has the version ${found#*:}" >&2
        exit 1
    fi
done
echo "$tag is the version in Cargo.toml and in Cargo.lock."
