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

[The latest release](https://github.com/GeiserX/threadgrep/releases/latest) has an archive for macOS on Apple silicon, and for 64-bit Linux (x86_64 and aarch64). Unpack it and put `threadgrep` in a folder of your `PATH`. The programs for Linux need glibc 2.39 or newer.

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

The program does not hold the path of your home folder when you build it like this. `cargo install --git` cannot take care of that.

Windows is not supported.

## First search

1. See which tools threadgrep finds on this computer, and how many conversations each one has:

   ```sh
   threadgrep sources
   ```

2. Search for something that you remember from a conversation. Two wordings find more than one:

   ```sh
   threadgrep "cart empty after login" "session cookie expired"
   ```

3. Each result has a `read:` line. Run its command to read the messages around the hit. The `continue:` line, where the tool allows it, opens the conversation again.

If nothing is found, use other words. The search compares words and does not understand meaning. [Limits](usage.md#limits) says what else it cannot find.

## Next

- [Usage](usage.md) has the options, the supported tools and the limits.
- [Configuration](configuration.md) explains how to search other computers over ssh and folders in unusual places.
