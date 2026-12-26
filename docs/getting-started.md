# Getting started

## Install

### Homebrew

On macOS with Apple silicon, and on 64-bit Linux with glibc 2.39 or newer (for example Ubuntu 24.04). On an older Linux, [build from source](#build).

```sh
brew install GeiserX/threadgrep/threadgrep
```

### Arch Linux

The package [`threadgrep-bin`](https://aur.archlinux.org/packages/threadgrep-bin) is in the AUR. Building it needs `git` and `base-devel`:

```sh
sudo pacman -S --needed git base-devel
git clone https://aur.archlinux.org/threadgrep-bin.git
cd threadgrep-bin
makepkg -si
```

### Download

[The latest release](https://github.com/GeiserX/threadgrep/releases/latest) has an archive for macOS on Apple silicon, and for 64-bit Linux (x86_64 and aarch64). Linux needs glibc 2.39 or newer.

Download the archive and `checksums.txt` from the same release into an empty folder. Open a terminal there. Set `archive` to your file name. This example is for Apple silicon.

```sh
archive=threadgrep-v0.2.0-aarch64-apple-darwin.tar.gz
awk -v file="$archive" '$2 == file' checksums.txt | shasum -a 256 -c -
```

On Linux you can use `sha256sum -c -` in place of `shasum -a 256 -c -`. Continue only if your file says `OK`.

```sh
tar -xzf "$archive"
cd "${archive%.tar.gz}"
export PATH="$PWD:$PATH"
threadgrep --version
```

This adds the folder to `PATH` for this terminal. For future sessions, copy `threadgrep` to a folder already in your `PATH`.

The macOS program has no Apple signature. If macOS refuses to open it and you trust the download, run this in the folder of the program:

```sh
xattr -d com.apple.quarantine threadgrep
```

### Build

You need [Rust](https://rustup.rs) 1.92 or newer, a C compiler and `bash`, on macOS or Linux.

```sh
git clone https://github.com/GeiserX/threadgrep
cd threadgrep
cargo install --locked --path .
```

This build keeps your home folder path out of the program and turns off SQLite's global allocation lock (`LIBSQLITE3_FLAGS=-DSQLITE_DEFAULT_MEMSTATUS=0` from `.cargo/config.toml`). `cargo install --git` or `cargo install threadgrep` from outside the repo ignores `.cargo/config.toml`, so pass `LIBSQLITE3_FLAGS=-DSQLITE_DEFAULT_MEMSTATUS=0` in the environment if you install that way.

Windows is not supported.

## First search

If you have no saved chats yet, try the [one-line sample](custom-sources.md#json-lines).

1. Check which tools have data on this computer.

   ```sh
   threadgrep sources
   ```

2. Search for words you remember. Try two ways to describe the same topic.

   ```sh
   threadgrep "cart empty after login" "session cookie expired"
   ```

3. Copy the command after `read:` to see the messages around a hit. If the tool can reopen the conversation, the `continue:` line shows how.

## If nothing turns up

- `SEARCHED: nothing` means the search could not read a store. Check the warnings in `threadgrep sources`. If your tool is missing, [set its folder](configuration.md#a-tool-that-keeps-its-data-in-another-folder).
- If you see conversation counts, try a distinctive word without filters. Check `threadgrep config show` for filters that apply to every search. The search compares words. [Limits](usage.md#limits) explains what it can miss.

## Next

- [Usage](usage.md) has the options, the supported tools and the limits.
- [Configuration](configuration.md) explains how to search other computers over ssh and folders in unusual places.
