<p align="center"><img src="docs/images/banner.svg" alt="threadgrep" width="900"></p>

<h1 align="center">threadgrep</h1>

<p align="center">
  <a href="https://github.com/GeiserX/threadgrep/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/GeiserX/threadgrep/ci.yml?style=flat-square&label=CI" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/GeiserX/threadgrep?style=flat-square" alt="License"></a>
</p>

threadgrep is a command-line tool that finds an old conversation with an AI coding agent by what was said in it. It searches the history of several tools at once, on this computer and on your other computers over ssh.

```console
$ threadgrep "cart empty after login" "session cookie expired"
1.31  laptop  Why is the cart empty after login?
      claude:5f0c2f8e-0000-4000-8000-000000000001  /home/me/projects/shop
      2030-01-02 10:00 UTC  you: Why is the cart empty after login? It works in the …
      2030-01-02 10:04 UTC  agent: The session cookie expired before the cart was read …
      +3 more matching messages
      continue: cd /home/me/projects/shop && claude --resume 5f0c2f8e-0000-4000-8000-000000000001
      read: threadgrep show claude:5f0c2f8e-0000-4000-8000-000000000001@12

SEARCHED: laptop (214 conversations, 9120 messages), desktop (87 conversations, 3011 messages)
NOT SEARCHED: workshop: ssh: connect to host workshop port 22: Operation timed out
```

## Features

- Reads T3 Code, Claude Code, Codex and [other tools](docs/usage.md#supported-tools), and [tools that you describe in the config](docs/custom-sources.md).
- Takes several wordings of one topic in one call. The best wording counts for each message.
- Looks again with looser rules when it finds little: other words for the same thing in English and Spanish, file names in tool calls, the project folder and subagents. Such results are marked as weak matches.
- Ranks your own messages, exact phrases and rare words higher. They do not always come first.
- Copes with accents, one misspelled letter and common words in six languages.
- Shows a conversation once when two tools recorded it, and prints the command that continues it where the tool has one.
- Lists your recent conversations without a wording, and [starts one again](docs/usage.md#continue-a-conversation) with `threadgrep resume`.
- Keeps [profiles and saved searches](docs/configuration.md#profiles) in its config, and sorts or groups the results.
- Names every computer that could not be searched, with the reason, and counts the files that could not be read.
- Only reads. It has no background process and no telemetry. It can keep [a small index without any text](docs/search-index.md), and `serve` [a small cache](docs/security.md#a-faster-answer). Both are off by default. Its only network traffic is `ssh` to the hosts in your config.
- Can limit an ssh key to searching, with [folder rules and an exclusion list](docs/security.md).

## Quick start

With [Homebrew](https://brew.sh), on macOS with Apple silicon, or on 64-bit Linux with glibc 2.39 or newer (for example Ubuntu 24.04). On an older Linux, [build from source](docs/getting-started.md#build).

```sh
brew install GeiserX/threadgrep/threadgrep
threadgrep sources
threadgrep "cart empty after login" "session cookie expired"
```

Replace the phrases with words you remember. Copy the `read:` command under a result to see the messages around it. Check results for passwords and private data before you share them.

[Getting started](docs/getting-started.md) covers Arch Linux, downloads, source builds and the first search. If you unpacked a release, open the [online guide](https://github.com/GeiserX/threadgrep/blob/main/docs/getting-started.md).

## Status

- threadgrep is new, and options can still change between versions. Windows is not supported.
- The adapters for T3 Code, Claude Code and Codex were compared with real histories. The others were written from the published source code of each tool and [tested only on synthetic files](docs/usage.md#supported-tools).
- The search compares words and does not understand meaning. A description in other words, or in another language, gives weak matches at best. [The measured numbers](docs/evals.md) show how often.
- Without [the index](docs/search-index.md), which is off by default, a search reads the stores again each time. A date filter can skip older files. [Limits](docs/usage.md#limits) has the details and the other limits.

## Documentation

- [Getting started](docs/getting-started.md): install and first search
- [Configuration](docs/configuration.md): settings, several computers, other data folders
- [Archive folders](docs/archives.md): conversations that were moved away from their tool
- [Add a tool with config only](docs/custom-sources.md): JSON lines and SQLite
- [Usage](docs/usage.md): options, recent conversations, exit codes, supported tools, privacy and limits
- [The search index](docs/search-index.md): what is in it, and how to delete it
- [JSON format](docs/json.md): for programs that call threadgrep
- [Security of `threadgrep serve`](docs/security.md): a key that can only search, and what the rules cannot do
- [Search quality and speed](docs/evals.md): how they are measured, and the results
- [Write an adapter](docs/adding-a-source.md): for a tool that the config cannot describe
- [A skill for AI agents](skills/threadgrep/SKILL.md), [contributing](CONTRIBUTING.md) and the [changelog](CHANGELOG.md)

## Useful tools & discounts

threadgrep runs on your own computers and needs no paid service. If you self-host other tools, these may be useful:

- **[Raycast](https://raycast.com/?via=sergio-fernandez)** — **10% off** Raycast Pro, a fast macOS launcher to trigger `threadgrep` searches and developer scripts from anywhere.
- **[Webdock](https://webdock.io/?via=d447af)** — fast European Linux VPS for remote coding-agent boxes you search over SSH.
- **[CashPilot](https://github.com/GeiserX/CashPilot)** — another project by the same author: a self-hosted dashboard that puts idle homelab hardware to work.
- More tools and discounts across GeiserX projects: **[geiserx.github.io/referrals](https://geiserx.github.io/referrals/)**.

<sub>Some links above may be affiliate links — if you use them, the author may earn a small commission at no extra cost to you, which helps keep this project maintained. Direct support: [GitHub Sponsors](https://github.com/sponsors/geiserx) · [Buy Me a Coffee](https://www.buymeacoffee.com/geiser).</sub>

## License

[GPL-3.0-or-later](LICENSE)
