# Getting started

## Install

You need [Rust](https://rustup.rs) 1.92 or newer, a C compiler and `bash`, on macOS or Linux.

```sh
git clone https://github.com/GeiserX/threadgrep
cd threadgrep
cargo install --locked --path .
```

The program does not hold the path of your home folder when you build it like this. `cargo install --git` cannot take care of that.

There are no published releases yet. Windows is not supported.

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
