# Configuration

You can search without a config file. Run `threadgrep config check` to see its path. The default is `~/.config/threadgrep/config.toml`. If you set `XDG_CONFIG_HOME`, look under `$XDG_CONFIG_HOME/threadgrep/`. Use `--config FILE` or `THREADGREP_CONFIG` to choose another file.

Run `threadgrep config example` to see the [settings](config.example.toml) for your version. Create the parent folder if needed. Copy only the sections you want. Remove `#: ` from the lines you use. Put the local computer's `name` before the first section. Use each single-bracket heading only once.

```sh
threadgrep config check    # check the file and environment
threadgrep config show     # see each value and where it came from
```

Flags take priority over environment variables, then the file, then defaults. These commands set the same limit for one search.

```sh
threadgrep --limit 5 "cart empty"
threadgrep --set search.limit=5 "cart empty"
THREADGREP_SEARCH_LIMIT=5 threadgrep "cart empty"
```

`--set` can stand before and after a command such as `search` or `serve`, and every one counts. When two of them change the same setting, the last one counts. `--config` can be given only once.

For a separate profile, use `threadgrep --config work.toml "cart empty"`. The `read:` command keeps `--config`. If you changed folders with `--set`, repeat those overrides with `show`.

## Leave conversations out of searches

Use `--exclude-folder scratch` for one search. To keep filters across searches, edit the file.

```toml
[search]
exclude_folders = ["scratch"]
exclude_conversations = ["claude:s1"]
```

Copy `source:id` from a result. Omit the `@message` part. The `--exclude-folder` flag replaces the whole `exclude_folders` list for that run. Repeat `--exclude-folder` for each folder you want to skip.

These filters still let you read a conversation with `show`. To restrict what another computer can read, set [rules for serve](security.md#restrictions) on the computer that holds the data.

## Languages and archives

If you mix two languages in one wording, name both. The default, `auto`, needs two common words to recognize a second language.

```toml
[language]
languages = ["en", "es"]
```

An `[[archives]]` section adds old conversations that were moved away from their tool. [Archive folders](archives.md) lists what each tool allows.

## Clues in different messages

For a search like `plant tomato beds compost`, one message might say "plant tomato beds" and a reply might suggest compost.
When three different terms match in one message, including its title, other messages can supply the remaining terms.
Only messages that pass your filters count. A misspelling in another message adds nothing.

`scoring.context_weight` sets how much each extra term counts toward the score and `scoring.min_share`.
The default is 0.5. Set it to 1 for full weight or 0 to score each message on its own.

## Rare words and hiding rules

With an exclusion list, `serve` starts with a fixed store size to estimate how rare each search word is.
If it finishes checking the candidates before it has enough hits, it tries the misses again.
This time it counts the messages in matching conversations that passed the rules.
Both attempts use `scoring.min_share`. A conversation that qualified on the first attempt keeps its score.

## Several computers

Install threadgrep on each computer. Check that ssh can reach the other computer without a password prompt. Start with one entry in the config on the computer where you search.

```toml
[[hosts]]
name = "desktop"
```

Run `threadgrep config check`, then `threadgrep --host desktop "cart empty"`. The first command checks the settings. The second tests the connection. If ssh cannot find threadgrep, set `command` to its path on the other computer.

For several routes or a jump host, use this example instead.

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

With `rules`, a host gets [an exclusion list with each request](security.md#rules-that-come-with-a-request) and does not store it.

## A tool that keeps its data in another folder

Some tools can keep their data elsewhere, for example T3 Code with the variable `T3CODE_HOME`. A search over ssh does not see the variables of your shell, and `threadgrep serve` ignores them on purpose.

Set `roots` on the computer that holds the data. Each root adds a folder. Set `default_roots = false` in the same section to replace the defaults.

For Claude Code, choose the folder that contains `projects/`. For Codex, choose the one that contains `sessions/` or `archived_sessions/`. For T3 Code, choose the folder with `statev2.sqlite` or `userdata/statev2.sqlite`.

```toml
[sources.t3code]
roots = ["~/my-t3-data"]

[sources.claude]
roots = ["~/profiles/*/claude"]      # one line for many profiles
```

Run `threadgrep sources` on that computer to check. It shows the folders it found and counts files and messages per tool.

An ssh key can be limited to searching, and to the conversations of one folder. [The security page](security.md) explains the setup.
