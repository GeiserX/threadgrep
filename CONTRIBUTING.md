# Contributing

Bug reports, adapters and corrections are welcome. For a larger change, open an issue first.

## Never share real conversations

Conversations contain private data. Do not paste one into an issue, a test or a commit, and do not include real names, paths, host names or ids. Describe the structure (the keys and the types) and invent the content.

## Build and test

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

CI runs the same commands, and also the search quality check from [docs/evals.md](docs/evals.md). The minimum Rust version is in `Cargo.toml`.

A change to scoring or to the splitting of words also needs the evaluation. [docs/evals.md](docs/evals.md) explains how to run it and which half of the queries to tune on.

## Where things are

| File | Content |
| --- | --- |
| `src/sources/` | One adapter per tool. [How to write one](docs/adding-a-source.md) |
| `src/engine.rs` | Reads in parallel, scores, and joins the records of one conversation |
| `src/text.rs` | Splits a wording into terms, finds them, and cleans text for the terminal |
| `src/injected.rs` | Tells typed text from text that a tool added |
| `src/policy.rs`, `src/exclude.rs` | The restrictions of `threadgrep serve` |
| `src/protocol.rs`, `src/serve.rs`, `src/remote.rs` | The request, the answering side and the asking side |
| `src/config.rs` | Settings, their defaults and their checks |
| `src/db.rs` | Opens SQLite databases without changing them |
| `tests/` | The program from the outside, with a hostile caller and a hostile host |
| `evals/` | Search quality and speed |

[docs/RELEASING.md](docs/RELEASING.md) describes a release.

## What a change needs

- A test that fails without the change.
- No `unsafe`, and no new dependency without a reason in the pull request.
- A new setting needs a default, a check of its range, and a line in `docs/config.example.toml`. A test fails when the line is missing.
- A change of the JSON output or of the protocol needs an update of `docs/json.md`.
- User-visible changes go into `CHANGELOG.md`.

Commit messages follow [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/).

By contributing, you agree to license your work under [GPL-3.0-or-later](LICENSE).
