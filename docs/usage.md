# Usage

## Search

Write a topic in one or more wordings. A topic in several wordings is found more often, because the best wording counts for each message. A single common word as a wording adds little, and [counts less](configuration.md#several-wordings).

```sh
threadgrep "invoice export wrong total"           # find a conversation
threadgrep "invoice total" "csv export rounding"  # the same topic in two wordings
threadgrep show 'claude:s1@12'                    # use the ref from a hit
threadgrep sources                                # what can be searched here
threadgrep recent --days 7                        # the newest conversations, without a wording
```

To search one project and tool on a single day, use the same UTC date twice. A date includes the whole day. With a time, `--until` stops just before that time.

```sh
threadgrep --folder shop --source claude --since 2030-01-02 --until 2030-01-02 "cart empty"
```

- The words of a title count for every message of its conversation.
- Your own messages, exact phrases and rare words count more. They do not always come first.
- A conversation that two tools recorded is shown once.
- `SEARCHED` and `NOT SEARCHED` below the results name every computer. Files that could not be read are counted for each reason, with one example.
- `NOTE` names words that no searched message has. For example, `threadgrep lantern zeppelin` can find `lantern` and say `no direct match for "zeppelin"`. With few results, it also says how many linked subagent files were left out. A computer with [restrictions](security.md#restrictions) says neither.

## Options

Use these options to control the search and its output. Profiles, saved searches and templates have [their own section](configuration.md#profiles) in the configuration.

| Option | Effect |
| --- | --- |
| `--days 14`, `--since 2030-01-01`, `--until 2030-01-31` | Only messages from that time. Dates are UTC. `--since` and `--until` also take words such as `yesterday`, `7d` or `"3 days ago"` |
| `--source claude` | Only this tool. Can be repeated |
| `--folder ~/projects/shop` | Only conversations in this folder. A bare name such as `shop` matches a folder with that name |
| `--exclude-folder scratch` | Skip a folder. See [persistent filters](configuration.md#leave-conversations-out-of-searches) |
| `--role user` | Only what you wrote |
| `--archived exclude` | Leave out archived conversations. `only` searches nothing else |
| `--subagents` | Also search subagents and headless runs |
| `--include-current` | Include the current conversation when threadgrep recognizes it |
| `--include-hidden` | Also search injected instructions, thinking and tool text |
| `--local`, `--host desktop` | Only this computer, or only that one |
| `--all-hosts` | All computers, although the config has `local = true` |
| `--limit 20` | How many conversations to print |
| `--sort date` | The newest first. `oldest` turns it around. The normal order is by score |
| `--group folder` | Put the results of one folder together. Also `host` and `source` |
| `--profile fast` | Use [a set of settings](configuration.md#profiles) with a name: `fast`, `balanced`, `thorough` or your own |
| `--saved NAME` | Run [a saved search](configuration.md#saved-searches) from the config |
| `--format compact` | Print one line for each conversation |
| `--json` | Print JSON. [The format](json.md) is stable |

A wording that is the name of a command needs the long form: `threadgrep search config`.

`threadgrep search --help` lists all options. The exit code is 0 for hits, 1 for no hits, 2 for a wrong command or config, and 3 when nothing could be searched.

On a narrow terminal, shorten titles and excerpts with `--set output.title_chars=24 --set output.snippet_chars=40`. Commands and paths can still wrap. Use `--color never` to turn off colour. In auto mode, `NO_COLOR=1` also works.

## Recent conversations

`threadgrep recent` lists the newest conversations on this computer. It needs no wording. It takes the options for the time, the source, the folder, archived conversations and subagents from the table above, and also `--include-current`, `--limit` and `--group`.

```sh
threadgrep recent
threadgrep recent --folder shop --since yesterday
```

## Continue a conversation

`threadgrep resume` starts the tool that has the conversation, in its folder. Give the reference from a result, the id alone, or the beginning of an id when only one conversation has it. `show` takes the same short forms. With `--host` and another computer, both need the whole reference, such as `claude:5f0c2f8e-0000-4000-8000-000000000001`.

```sh
threadgrep resume claude:5f0c2f8e-0000-4000-8000-000000000001
threadgrep resume --print 5f0c2f8e    # only print the command
```

- With `--host` and another computer, it prints the command and does not run it. Run it on that computer.
- It does not start a conversation from a compressed file, except from a `.zst` file of Codex. With `--print`, it names the file that you must unpack first.
- [Some tools](#supported-tools) have no command for this.
- A conversation whose id begins with `-` has no command either, because the tool could take the id for an option.

To search for the word `recent` or `resume` itself, write `threadgrep search recent`.

## Supported tools

"Real data" means that the adapter was run on a real history and compared with it. "Synthetic" means that it was written from the published source code of the tool and tested only on files that the tests create.

| Tool | Name | Reads | Tested on |
| --- | --- | --- | --- |
| [T3 Code](https://github.com/pingdotgg/t3code) | `t3code` | `statev2.sqlite` | Real data |
| Claude Code | `claude` | Session JSONL | Real data |
| [Codex](https://github.com/openai/codex) | `codex` | Rollout JSONL | Real data |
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

The `.jsonl` and `.json` files of these tools can also be compressed one at a time with zstd (`.zst`) or gzip (`.gz`), in the folder where the tool keeps them. When the plain file is beside the compressed one, the two are one conversation, and the plain one is shown.

A tool cannot continue a conversation from a compressed file, except Codex with `.zst`. The `continue:` line then starts with the command that unpacks the file, such as `zstd -d --long=27 -- FILE`. For OpenCode this is so when the session file is compressed. When only a file with a message or a part is compressed, the line does not say it. A computer with [restrictions](security.md#restrictions) does not tell where the file is, so the line then only says that it must be unpacked.

Some tools record less than others:

- Claude Code has no published format. Its adapter follows the files that version 2 writes.
- Aider keeps its history in each project. Add your project folders as roots of `aider`. Only the file in your home folder is found without that.
- Zed, Aider and Continue store no time for each message, so a date filter uses the time of the conversation.
- Resuming by command is not possible for Zed, Aider, Continue and Roo Code.

These tools are named by `threadgrep sources` when they are present, and are not searched, because their formats are not published: Antigravity, Cursor, Windsurf, GitHub Copilot CLI, Amp and Factory.

You can add a tool that is not in the table [with a few lines of config](custom-sources.md), if it keeps JSON lines or a SQLite database.

## Privacy

- threadgrep opens the files and databases of your tools for reading only. SQLite can create its usual `-shm` file beside a database that another program has open or did not close properly.
- The only network traffic is the `ssh` command that it starts for the hosts in your config. Without hosts there is none.
- Conversations often hold passwords and private data. A result can show them, so look at it before you share it.

## Limits

- The search compares words. It does not understand meaning. When it finds little, it [looks again](configuration.md#the-second-looser-search) with a list of words for the same thing in English and Spanish and shows what it finds as weak matches. A description that shares no such word with the conversation still finds nothing useful. [The measured numbers](evals.md) show how often. Give several wordings.
- A search for something that does not exist can now show results that are marked as weak matches. To switch them off, set `below = 0` in `[loose]`.
- Without [an index](search-index.md), which is off by default, every search reads the stores again, but can skip subagents and files older than `--days` or `--since`. With exclusions, it reads older files too, because a newer subagent may belong to an excluded conversation. For `serve` with rules, [a small cache](security.md#a-faster-answer) can be switched on. [The measurements](evals.md) have the times for different sizes.
- A conversation that T3 Code started in another tool is read in both places. T3 Code keeps only what was said, and the other tool can hold messages that T3 Code does not have.
- For a normal result, a misspelled word is recognized only when it has five letters or more, one of them is wrong, and nobody wrote it that way anywhere. A weak match can have two wrong letters.
- Text in Chinese, Japanese and other scripts without spaces is found as an exact run of characters. A term of fewer than four characters there must stand alone.
- An image or an attached file is not searched.
- If a warning names `limits.line_mb`, threadgrep skipped a long line. Try a larger limit, for example `threadgrep --set limits.line_mb=128 "cart empty"`.
- Times are printed in UTC.

## AI agents

[The skill](https://github.com/GeiserX/threadgrep/blob/main/skills/threadgrep/SKILL.md) tells an AI agent how to search with threadgrep, and how to report what was not searched. Copy the [threadgrep folder](../skills/threadgrep/) into the skills directory your agent uses. Check that `threadgrep sources` works in the agent's shell. Use [JSON](json.md) for scripts.
