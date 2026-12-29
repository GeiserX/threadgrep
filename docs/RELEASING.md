# Releasing threadgrep

A version tag starts [the release workflow](../.github/workflows/release.yml). It checks the tag, builds and tests on each platform, and publishes a GitHub Release.

## Before the tag

1. Start the workflow by hand. It builds the three archives, keeps them for 7 days and publishes nothing:

   ```sh
   gh workflow run release.yml --ref main
   ```

2. Set the new version in `Cargo.toml` and run `cargo check`, which also updates `Cargo.lock`.
3. In `CHANGELOG.md`, give the entry its version and date, for example `## [0.1.0] - 2030-01-02`. Remove the sentence that says the version is not released. Leave an empty `## [Unreleased]` above it.
4. Check both:

   ```sh
   scripts/check-version.sh v0.1.0
   scripts/release-notes.sh 0.1.0
   ```

5. Run the ignored tests, because CI skips them. Write the results in the pull request of the release.

   The first one asks the released program of version 0.1.0. It must pass. The release workflow runs it too, for each platform. Give the target of your computer:

   ```sh
   scripts/test-old-version.sh aarch64-apple-darwin
   ```

   The second one measures a [known limit](security.md#what-the-list-cannot-do) of the exclusion list, so it ends with `FAILED`:

   ```sh
   THREADGREP_SAFETY_STORES=6000 THREADGREP_SAFETY_REPORT=1 \
     cargo test --locked --test safety_generator random_stores_with_encoders -- --ignored --nocapture
   ```

   Look at `Total failing stores`. About 13 of 6,000 are normal. Do not release if there are more than 20, or if the report has a line with `UNKNOWN`.

   The third command runs seven slow tests. They change a database while `serve` answers. All of them must pass. This takes a few minutes with the build:

   ```sh
   cargo test --locked --no-fail-fast --test safety_last_check --test safety_repeated_check \
     --test safety_one_conn -- --ignored --skip writer_
   ```

   `--skip writer_` leaves out five helpers, such as `external_writer_process`. They are not tests. Other tests start them as the program that writes.

   The fourth one checks how much the last check reads ahead. It writes a temporary database of more than 600 MB. It must pass:

   ```sh
   cargo test --locked --lib listen_and_read_many_bounds_in_flight_bytes_on_large_uneven_store -- --ignored
   ```

   The fifth one compares the answers with those of another build, byte for byte. Build the last commit before a change that must not alter any answer, such as one for speed, and name that program. Both of its tests must pass. Two programs with a different search differ here, so the last release is not always the right one. The answers name the version, so both programs must have the same one in `Cargo.toml`:

   ```sh
   THREADGREP_REF_BIN=/path/to/other/threadgrep cargo test --locked --no-fail-fast \
     --test safety_generator --test perf_parity -- --ignored reference_binary
   ```

   The sixth command asks the program of the last release and lets it ask this one. Both of its tests must pass:

   ```sh
   THREADGREP_OLD=/path/to/last/threadgrep cargo test --locked --test loose -- --ignored
   ```

   `cargo test --workspace -- --ignored --list` shows all ignored tests and the helpers. If there is another one, add it here.
6. Merge this in a pull request.

## The tag

```sh
git switch main && git pull --ff-only
git tag -a v0.1.0 -m "threadgrep 0.1.0"
git push origin v0.1.0
```

The workflow stops before it publishes anything in these cases:

- The version of the tag is not the one in `Cargo.toml` and `Cargo.lock`.
- `CHANGELOG.md` has no dated entry with text for it.
- The tag is not on `main`.
- A test fails, or a program holds the home folder of its builder.

A tag with a suffix, such as `v0.2.0-rc.1`, becomes a prerelease.

If the workflow fails after the tag, re-run that run. It finishes the draft. A run that you start by hand never publishes, also not on a tag.

## What it publishes

| File | For |
| --- | --- |
| `threadgrep-v<version>-x86_64-unknown-linux-gnu.tar.gz` | Linux on Intel and AMD |
| `threadgrep-v<version>-aarch64-unknown-linux-gnu.tar.gz` | Linux on ARM |
| `threadgrep-v<version>-aarch64-apple-darwin.tar.gz` | macOS on Apple silicon |
| `checksums.txt` | The SHA-256 of each archive |

The programs for Linux are built on Ubuntu 24.04. An older distribution can have a C library that is too old for them. The program for macOS is not signed with a developer certificate.

## After the release

```sh
gh release view v0.1.0
gh release download v0.1.0 --dir check && cd check && shasum -a 256 -c checksums.txt
```

Unpack the archive for your computer and run `threadgrep --version`.

Then update the two packages by hand, with the version and the checksums of the release:

- `Formula/threadgrep.rb` in [homebrew-threadgrep](https://github.com/GeiserX/homebrew-threadgrep).
- `PKGBUILD` and `.SRCINFO` of [`threadgrep-bin`](https://aur.archlinux.org/packages/threadgrep-bin) in the AUR.
