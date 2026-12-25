# threadgrep

threadgrep finds an old conversation with an AI coding agent by what was said in it. It searches the history of several tools at once, on this computer and on your other computers over ssh.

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

- You can give several wordings of one topic in one call. The best wording counts for each message.
- The words of a title count for every message of its conversation.
- Your own messages, exact phrases and rare words count more. They do not always come first.
- Accents, one misspelled letter and common words in six languages do not get in the way.
- A conversation that two tools recorded is shown once.
- Every computer that could not be searched is named, with the reason. Files that could not be read are counted for each reason, with one example.
- It only reads. It has no index, no background process and no telemetry.

## Install

You need [Rust](https://rustup.rs) 1.92 or newer, a C compiler and `bash`, on macOS or Linux.

```sh
git clone https://github.com/GeiserX/threadgrep
cd threadgrep
cargo install --locked --path .
```

The program does not hold the path of your home folder when you build it like this. `cargo install --git` cannot take care of that.

There are no published releases yet. Windows is not supported.

## Quick start

```sh
threadgrep sources                                # what can be searched here
threadgrep "invoice export wrong total"           # find a conversation
threadgrep "invoice total" "csv export rounding"  # the same topic in two wordings
threadgrep show claude:<id>@<message>             # read around a hit
```

These options narrow a search:

| Option | Effect |
| --- | --- |
| `--days 14`, `--since 2030-01-01`, `--until 2030-01-31` | Only messages from that time. Dates are UTC |
| `--source claude` | Only this tool. Can be repeated |
| `--folder ~/projects/shop` | Only conversations in this folder. A bare name such as `shop` matches a folder with that name |
| `--role user` | Only what you wrote |
| `--archived exclude` | Leave out archived conversations. `only` searches nothing else |
| `--subagents` | Also search subagents and headless runs |
| `--include-hidden` | Also search injected instructions, thinking and tool text |
| `--local`, `--host desktop` | Only this computer, or only that one |
| `--all-hosts` | All computers, although the config has `local = true` |
| `--json` | Print JSON. [The format](docs/json.md) is stable |

A wording that is the name of a command needs the long form: `threadgrep search config`.

`threadgrep search --help` lists all options. The exit code is 0 for hits, 1 for no hits, 2 for a wrong command or config, and 3 when nothing could be searched.

## Supported tools

"Real data" means that the adapter was run on a real history and compared with it. "Synthetic" means that it was written from the published source code of the tool and tested only on files that the tests create.

| Tool | Name | Reads | Tested on |
| --- | --- | --- | --- |
| [T3 Code](https://github.com/pingdotgg/t3code) | `t3code` | `statev2.sqlite` | Real data |
| Claude Code | `claude` | Session JSONL | Real data |
| [Codex](https://github.com/openai/codex) | `codex` | Rollout JSONL, plain or compressed | Real data |
| [Gemini CLI](https://github.com/google-gemini/gemini-cli) | `gemini` | Session JSON and JSONL, saved chats | Synthetic |
| [Qwen Code](https://github.com/QwenLM/qwen-code) | `qwen` | Session JSONL, older JSON | Synthetic |
| [OpenCode](https://github.com/anomalyco/opencode) | `opencode` | `opencode.db`, older JSON files | Synthetic |
| [Crush](https://github.com/charmbracelet/crush) | `crush` | `crush.db` of each registered project | Synthetic |
| [Goose](https://github.com/aaif-goose/goose) | `goose` | `sessions.db`, older JSONL | Synthetic |
| [Zed](https://github.com/zed-industries/zed) agent | `zed` | `threads.db` | Synthetic |
| [Cline](https://github.com/cline/cline) and [Roo Code](https://github.com/RooCodeInc/Roo-Code) | `cline` | Session and task JSON | Synthetic |
| [Continue](https://github.com/continuedev/continue) | `continue` | Session JSON | Synthetic |
| [Pi](https://github.com/earendil-works/pi) | `pi` | Session JSONL | Synthetic |
| [Kimi CLI](https://github.com/MoonshotAI/kimi-cli) | `kimi` | Session JSONL | Synthetic |
| [Aider](https://github.com/Aider-AI/aider) | `aider` | `.aider.chat.history.md` | Synthetic |

Some tools record less than others:

- Claude Code has no published format. Its adapter follows the files that version 2 writes.
- Aider keeps its history in each project. Add your project folders as roots of `aider`. Only the file in your home folder is found without that.
- Zed, Aider and Continue store no time for each message, so a date filter uses the time of the conversation.
- Resuming by command is not possible for Zed, Aider, Continue and Roo Code.

These tools are named by `threadgrep sources` when they are present, and are not searched, because their formats are not published: Antigravity, Cursor, Windsurf, GitHub Copilot CLI, Amp and Factory.

You can add a tool that is not in the table [with a few lines of config](docs/custom-sources.md), if it keeps JSON lines or a SQLite database.

## Configuration

threadgrep needs no config. Every setting has a default, and each layer wins over the next: a flag, an environment variable, the config file, the default.

```sh
mkdir -p ~/.config/threadgrep
threadgrep config example > ~/.config/threadgrep/config.toml
threadgrep config check    # names mistakes with their line
threadgrep config show     # every value, and where it comes from
```

[The example](docs/config.example.toml) describes every setting. `--config FILE` or the variable `THREADGREP_CONFIG` names another file. `NO_COLOR` switches colours off. The example covers sources and their folders, archives of old conversations, scoring, languages, filters, exclusions, links, limits and output.

If you mix two languages in one wording, name both. The default, `auto`, needs two common words of a language to recognize it:

```toml
[language]
languages = ["en", "es"]
```

## Several computers

Install threadgrep on each computer. Then list the others in the config of the one that you search from:

```toml
name = "laptop"

[[hosts]]
name = "desktop"
ssh = ["desktop", "desktop-vpn"]     # tried in this order
command = "~/.cargo/bin/threadgrep"  # when ssh does not find the program

[[hosts]]
name = "workshop"
via = "desktop"                      # reached through the desktop
```

threadgrep runs `ssh <host> <command> serve`, sends the wordings and the filters, and gets the hits back. It asks up to 8 hosts at the same time (`ssh.parallel`). It uses your ssh config and keys, and it never asks for a password.

### A tool that keeps its data in another folder

Some tools can keep their data elsewhere, for example T3 Code with the variable `T3CODE_HOME`. A search over ssh does not see the variables of your shell, and `threadgrep serve` ignores them on purpose. Write the folder in the config of the computer that has it:

```toml
[sources.t3code]
roots = ["~/my-t3-data"]

[sources.claude]
roots = ["~/profiles/*/claude"]      # one line for many profiles
```

Run `threadgrep sources` on that computer to check. It lists each folder and what is in it.

An ssh key can be limited to searching, and to the conversations of one folder. [The security page](docs/security.md) explains the setup.

## Privacy

- threadgrep opens the files and databases of your tools for reading only. SQLite can create its usual `-shm` file beside a database that another program has open or did not close properly.
- The only network traffic is the `ssh` command that it starts for the hosts in your config. Without hosts there is none.
- Conversations often hold passwords and private data. A result can show them, so look at it before you share it.

## Limits

- The search compares words. It does not understand meaning: a description in other words, or in another language than the conversation, almost always finds nothing. [The measured numbers](docs/evals.md) show how often. Give several wordings.
- There is no index. Every search reads the stores again, except subagents and files that are older than `--days` or `--since`. [The measurements](docs/evals.md) have the times for different sizes.
- A conversation that T3 Code started in another tool is read in both places. T3 Code keeps only what was said, and the other tool can hold messages that T3 Code does not have.
- A misspelled word is recognized only when it has five letters or more, one of them is wrong, and nobody wrote it that way anywhere.
- Text in Chinese, Japanese and other scripts without spaces is found as an exact run of characters. A term of fewer than four characters there must stand alone.
- An image or an attached file is not searched.
- Times are printed in UTC.

## More

- [JSON format](docs/json.md)
- [Security of `threadgrep serve`](docs/security.md)
- [Add a tool with config only](docs/custom-sources.md)
- [Write an adapter](docs/adding-a-source.md)
- [Search quality and speed](docs/evals.md)
- [A skill for AI agents](skills/threadgrep/SKILL.md)
- [Contributing](CONTRIBUTING.md) and [changelog](CHANGELOG.md)

## Licence

[GPL-3.0](LICENSE)
