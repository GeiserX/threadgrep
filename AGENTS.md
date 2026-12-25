# Agent instructions

threadgrep is a command-line tool in Rust. It searches old conversations of AI coding agents, on this computer and over ssh. [CONTRIBUTING.md](CONTRIBUTING.md) has the map of the files and what a change needs. Read it first.

## Build and test

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

A change to scoring or to the splitting of words also needs `cargo run --locked --release -p threadgrep-evals -- --check evals/floor.toml`.

## Rules

- Never put a real conversation, name, path, host name or id into code, a test, an issue or a commit. Invent the content.
- threadgrep only reads the data of other tools. Never write to it.
- `serve` must hide what it could not check. When you are not sure whether something is hidden, hide it.
- No `unsafe`. A new dependency needs a reason in the pull request.
- A setting has its line in `docs/config.example.toml`, the JSON output its description in `docs/json.md`, and a tool its row in `docs/archives.md`. Tests read the first and the last.
- User-visible changes go into `CHANGELOG.md`.
- Commit messages follow Conventional Commits.
- Do not claim more in the docs than was measured or tested.

## Issue tracker

The maintainer's tasks are in beads (`bd ready`). Its data never goes into git. This repository is public, so the tracker syncs only to the private remote that `sync.remote` in `.beads/config.yaml` names. Never add this GitHub repository as a Dolt remote, and never push `refs/dolt/*` to it.

If you do not have access to that remote, use the GitHub issues.
