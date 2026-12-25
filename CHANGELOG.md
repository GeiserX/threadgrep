# Changelog

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

The first version, 0.1.0, is not released yet.

### Added

- Search in the history of T3 Code, Claude Code, Codex and other tools by several wordings at once.
- Sources that are described in the config: JSON lines and SQLite.
- Archive folders, plain or compressed.
- `show`, `sources` and `config` commands, and `--json` output.
- Search on other computers over ssh, and `threadgrep serve` with restrictions for a forced command.
- An exclusion list for `serve`, which hides conversations or messages by folder, title, store and words.
- An evaluation of search quality and speed.
- A skill for AI agents.

### Fixed since the first commit

- A program that is built in the folder of the repository does not hold the path of your home folder.
- A source that you ask for and that is not on the computer is named. Warnings also come with "no conversation store found".
- A date filter does not skip a file because its modification time is old.
- Conversations with the same id get different references, and `show` opens each of them.
- A conversation is found by the title that is shown for it, also when another tool gave it.
- Damaged messages of T3 Code are counted.
- Archives of Continue, Gemini CLI and Cline can be compressed in more cases. See [docs/archives.md](docs/archives.md).
