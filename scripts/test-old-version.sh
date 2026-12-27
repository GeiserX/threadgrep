#!/usr/bin/env bash
# Lets the released program of version 0.1.0 answer this version over a faked ssh.
# Give the target of this computer, for example aarch64-apple-darwin.
set -euo pipefail
cd "$(dirname "$0")/.."

target=${1:?"write the target, for example aarch64-apple-darwin"}
# Written here, so that an archive that somebody replaced is never run.
case "$target" in
  aarch64-apple-darwin) sum=6bd501e5360e9763ab407c13b0c98575c98eec25701308a8f91017901c98d6ae ;;
  aarch64-unknown-linux-gnu) sum=9f000c5e5325ec49be040c50bb822bbc585e7dc7ba2b7f115fbdf87d5e39925c ;;
  x86_64-unknown-linux-gnu) sum=7e079d4c0b08807137ec6cb730b1d69a897091e03ebbda3688b112241e287d9b ;;
  *) echo "version 0.1.0 has no program for $target" >&2; exit 1 ;;
esac

folder=$(mktemp -d)
trap 'rm -rf "$folder"' EXIT
name="threadgrep-v0.1.0-$target"
curl -fsSL --retry 3 -o "$folder/old.tar.gz" \
  "https://github.com/GeiserX/threadgrep/releases/download/v0.1.0/$name.tar.gz"
echo "$sum  $folder/old.tar.gz" | shasum -a 256 -c -
tar -xzf "$folder/old.tar.gz" -C "$folder"

THREADGREP_OLD="$folder/$name/threadgrep" \
  cargo test --locked --test hosts an_older_computer_still_answers -- --ignored | tee "$folder/result.txt"
# A test that somebody renamed would not run, and nothing would fail.
grep -q '^test result: ok. 1 passed' "$folder/result.txt"
