# Configuration

You can search without a config file. Run `threadgrep config check` to see its path. The default is `~/.config/threadgrep/config.toml`. If you set `XDG_CONFIG_HOME`, look under `$XDG_CONFIG_HOME/threadgrep/`. Use `--config FILE` or `THREADGREP_CONFIG` to choose another file.

Run `threadgrep config init` to write a commented config file to that path (pass `--profile fast` to uncomment a default profile, or `--force` to overwrite an existing file). A new file can be read only by you. An existing one keeps its permissions, and a symbolic link stays a link. `--force` also removes the limits for `threadgrep serve` in that file. If other computers search this one, keep a copy, or set these limits as flags in the forced command. Run `threadgrep config example` to print the [settings](config.example.toml) without writing a file, or `threadgrep config list [FILTER]` to see every setting with its default, environment variable and meaning.

```sh
threadgrep config init     # write a commented config file
threadgrep config check    # check the file and environment
threadgrep config show     # see each value and where it came from
threadgrep config list     # list every setting and built-in profile
```

## Precedence

Settings are merged in this order, where each later layer wins:

1. Defaults (`balanced`)
2. Config file (`[search]`, `[scoring]`, `[loose]`, `[language]`, `[output]`, `[limits]`, `[ssh]`)
3. Chosen profile (`profile = "..."` in the file, `THREADGREP_PROFILE`, or `--profile`)
4. Saved search (`--saved <name>`)
5. Environment variables (`THREADGREP_*`)
6. Flags (`--limit`, `--set`, etc.)

These commands set the same limit for one search:

```sh
threadgrep --limit 5 "cart empty"
threadgrep --set search.limit=5 "cart empty"
THREADGREP_SEARCH_LIMIT=5 threadgrep "cart empty"
```

`--set` can stand before and after a command such as `search` or `serve`, and every one counts. When two of them change the same setting, the last one counts. `--config`, `--profile`, `--format` and `--color` can be given only once.

**List settings replace, never append.** When a higher layer sets any list — `search.only_sources`, `search.folders`, `search.exclude_folders`, `search.exclude_conversations`, `language.languages`, `language.extra_stop_words`, `language.keep_words`, `output.columns`, or `ssh.options` — it replaces the list from lower layers. An empty list `[]` in a profile clears a list set in the file.

`[serve]` settings cannot be set by profiles, and `threadgrep serve` ignores environment variables and profiles. Serving-side flags win over `[serve]` in the config file.

## Profiles

Three profiles are built in:

| Profile | Behaviour |
| --- | --- |
| `balanced` | Default. Balances recall, precision and speed |
| `fast` | Turns off typo matching, word forms, cross-message context and [the second search](#the-second-looser-search) (`hits = 2`) for faster, stricter lookups |
| `thorough` | Searches subagents and hidden/tool text, lowers `min_share` to 0.35, raises `context_weight` to 0.7, lowers `typo_min_length` to 4, and returns more results (`limit = 20`, `hits = 5`) |

Choose a profile with `--profile NAME`, `THREADGREP_PROFILE=NAME`, or `profile = "NAME"` at the top of the config file. A wrong, empty or mistyped profile name is an error (exit code 2).

Define your own profiles under `[profiles.<name>]`. A custom profile can inherit from a built-in profile or another custom profile with `extends`:

```toml
profile = "deep"

[profiles.deep]
extends = "thorough"
[profiles.deep.search]
limit = 25
days = 30
```

- A profile can override `[search]`, `[scoring]`, `[loose]`, `[language]`, `[output]`, `[limits]` and `[ssh]`.
- A profile cannot contain `[serve]`, sources, custom tools, archives or hosts. Any config with `[serve]` keys inside a profile is refused as a whole.
- `threadgrep serve` never uses a profile.
- **A profile is a filter, not a protection.** A profile that leaves conversations out does not protect them from another program of the same account. Use [serve rules](security.md#restrictions) for access control.
- `threadgrep config show` prints where every effective value came from, including the profile name and line number.
- `--host` always contacts the named hosts, even if `search.local = true` is also set.

## Saved searches

Store reusable queries, filters and an optional profile under `[searches.<name>]`, then run them with `--saved <name>`:

```toml
[searches.recent-claude]
queries = ["cart empty"]
profile = "fast"
days = 7
only_sources = ["claude"]
```

```sh
threadgrep --saved recent-claude
threadgrep --saved recent-claude "checkout timeout"   # override the saved queries
```

Explicit flags on the command line override the saved search.

## Output, sorting, grouping and templates

Control how search results are ordered and printed in `[output]` or with flags:

- `output.format`: `text` (default), `json`, or `compact` (one line per conversation, without long links or excerpts).
- `output.sort` (`--sort`): `score` (default), `date` (newest first, alias `newest`), or `oldest`. With `date` or `oldest`, each computer returns its best 100 matches by score (or `--limit` when larger), and the client orders those by the date of their shown hits before taking `--limit`. Only the shown hits count for that date, so raising `search.hits` makes it more exact.
- `output.group` (`--group`): `none` (default), `host`, `source`, or `folder`.
- `output.template`: custom one-line format per conversation using `{score}`, `{host}`, `{ref}`, `{source}`, `{title}`, `{folder}`, `{date}`, `{hits}`, `{link}`, `{resume}`, `{snippet}`, `{weak}`. The last one is `(weak match)` for [a weak match](#the-second-looser-search) and empty for others.
- `output.columns`: list of parts to include in text results (`score`, `host`, `title`, `ref`, `folder`, `hits`, `resume`, `read`, `coverage`). Empty prints all.

You can also set fixed or relative UTC date bounds in `[search]` with `since` and `until` (for example `since = "2030-01-01"`, `since = "yesterday"`, or `since = "7d"`).

### Picking a conversation with `fzf`

Use `output.template` with `fzf` to preview and resume a conversation without a shell evaluating any transcript text. `show` and `resume` look on this computer unless you give `--host`, so the search does too:

```sh
ref=$(threadgrep --local --set 'output.template={ref}	{date}	{title}' "cart empty" \
  | fzf --delimiter=$'\t' --with-nth=2,3 --preview 'threadgrep show {1}' \
  | cut -f1)
[ -n "$ref" ] && threadgrep resume "$ref"
```

## Shell completions

Generate completion scripts for bash, zsh or fish:

```sh
mkdir -p ~/.local/share/bash-completion/completions ~/.zfunc ~/.config/fish/completions
threadgrep config completions bash > ~/.local/share/bash-completion/completions/threadgrep
threadgrep config completions zsh  > ~/.zfunc/_threadgrep
threadgrep config completions fish > ~/.config/fish/completions/threadgrep.fish
```

## Leave conversations out of searches

Use `--exclude-folder scratch` for one search. To keep filters across searches, edit the file.

```toml
[search]
exclude_folders = ["scratch"]
exclude_conversations = ["claude:s1"]
```

Copy `source:id` from a result. When two conversations share an id, keep the `~` and eight characters to omit just one. A subagent that names only the shared id stays out either way. When a search leaves out a parent and its subagent, it can also hide an unrelated conversation with the same tool and id as the subagent.

Omit the `@message` part. This setting rejects an id that ends in `@` and a number, even if they belong to the id itself. To omit the entire folder, use `exclude_folders`.

Remove empty entries and spaces around entries. For a folder with `.` or `..` as a path component, write the full path without those parts. Use `~/` for your home folder and a full path for another account. The `--exclude-folder` flag replaces the whole `exclude_folders` list for that run. Repeat `--exclude-folder` for each folder you want to skip.

Both leave out the whole conversation: its record in another tool, its copies, and what its subagents said or started. `exclude_folders` also counts for a worktree that T3 Code made for a project in such a folder, and, when the entry is a full path, for the same folder written through a link. With either exclusion, `--since` and `--days` still read older records to check which conversations to leave out. A search cannot follow a copy or a subagent in a store it does not read.

These filters still let you read a conversation with `show`. To restrict what another computer can read, set [rules for serve](security.md#restrictions) on the computer that holds the data.

## Languages and archives

If you mix two languages in one wording, name both. The default, `auto`, needs two common words to recognize a second language.

```toml
[language]
languages = ["en", "es"]
```

An `[[archives]]` section adds old conversations that were moved away from their tool. [Archive folders](archives.md) lists what each tool allows.

## Faster searches

`index.folder` names a folder in which threadgrep makes its own one for [the search index](search-index.md). It is off by default.

## Clues in different messages

For a search like `plant tomato beds compost`, one message might say "plant tomato beds" and a reply might suggest compost.
When three different terms match in one message, including its title, other messages can supply the remaining terms.
Only messages that pass your filters count. A misspelling in another message adds nothing.

`scoring.context_weight` sets how much each extra term counts toward the score and `scoring.min_share`.
The default is 0.5. Set it to 1 for full weight or 0 to score each message on its own.

## The second, looser search

When fewer than 3 results are good ones, threadgrep looks again with looser rules. It adds up to 5 results after the normal ones and marks each as a weak match. A weak match is a guess: it often has another subject.

A good result has a score of 0.6 in a store of 20,000 messages. The score on the screen uses the real size of the store, so it can be lower or higher.

The second search also accepts these:

- another word of the same family ("decide" for "decision"), and another word for the same thing in English or Spanish. The [list](../src/synonyms.txt) has common words of computer work and of everyday life. A word is in it only when it means the same by itself. For other languages, write your own groups in `loose.synonyms`
- one or two wrong or swapped letters in a word
- a part of a long word or of a name, such as `refreshLeader`, `cart_total` or a German compound
- the name of the project folder
- names of files and commands in the tool calls of a conversation. What the tools gave back is left out, because it is most of the text of a store
- what a subagent said. The result is then the conversation that started it

A weak match has to show something for it. When a wording has four or more words that say something, two of them must be there. One is enough when it is an exact name, such as a file, a path, an error code or `refreshLeader`, and few messages have it. Such a name stands first among the weak matches.

`loose.min_score` leaves out weak matches with a lower score. A higher number gives less noise and misses more conversations. A weak match that is far behind the best one is always left out.

The normal results stay the same and stay first. `--local`, `--folder`, dates and all other filters hold in both searches.

```toml
[loose]
below = 0                                 # no second search
min_score = 0.32                          # or: fewer weak matches (0.25 is the default, 0 is no limit)
tools = "all"                             # or: also look at the output of tools
synonyms = ["wombat marsupial Beuteltier"] # or: words that mean the same to you
```

`threadgrep config example` lists all settings of `[loose]`. These decide the time and memory:

- `tools = "none"` and `subagents = false` make the second search read nothing new.
- `keep_mb` lets the first search keep the text it has read, up to this size (32 MB by default), for the second one. A smaller number needs less memory and more time.
- `keep_database_mb` does the same for the messages of T3 Code (256 MB by default). Reading one of its databases needs memory for all of its messages anyway, so it is kept as a whole or not at all. All T3 Code databases of a search share this limit. One that does not fit is read again for the second search. The results are the same. With `serve --no-hidden`, nothing of T3 Code is kept, so that the second search follows a change in what a person typed.

Without an exclusion list, each request to `serve` keeps its own text, so several requests at the same time can each need this much memory. With a list, only `keep_mb` counts.

The 5 weak results are for all computers together. When only the second search could not finish or could not read something, threadgrep says so apart from the normal search.

Tools and subagents of another computer are looked at only when you ask for them with `--include-hidden` and `--subagents`, and when that computer allows it.

## Several wordings

The best wording counts for each message. A wording of one common word is found whole in many conversations. They would hide the one conversation that has most of a longer wording. So a wording counts less when its words say less than half as much as those of the fullest wording.

The rarer a word is, the more it says. The number of words does not decide. A single rare word or name, such as a host or an error code, counts in full. Words that nobody wrote do not count. With one wording, or with wordings of about the same content, nothing changes. The order of the wordings and repetitions make no difference.

A wording that finds nothing alone changes nothing, also when it shares a word with the others. With an exclusion list this is an estimate, because the exact answer would check many more conversations against the rules: a wording is left out when no conversation that may be shown has enough of its words (`scoring.min_share`), and all words count the same for that. A typo counts as the whole word. When this is so for each wording, none is left out.

The estimate can be wrong for a wording with one rare word. So when places are free and the second search is on, threadgrep looks for each wording that was left out as if it was the only one. What it finds stands among the weak matches. For each one it stops after 30 conversations that may be shown, or after three times the number of results it looks for when that is more, so it can miss a rare word next to a common one.

## Rare words and hiding rules

With an exclusion list, `serve` starts with a fixed store size to estimate how rare each search word is.
If it finishes checking the candidates before it has enough hits, it tries the misses again.
This time it counts the messages in matching conversations that passed the rules.
Both attempts use `scoring.min_share`. A conversation that qualified on the first attempt keeps its score.

So the normal results can differ a little from those of a search without a list, even when the list hides nothing.
Weak results use the fixed size in both cases and are the same. They can still differ when more than 30 conversations match, because only those that were checked count for the rarity of a word.
How much a wording counts next to the others also comes from the conversations that were checked and may be shown. A common word is recognized less often there than in a search without a list.
threadgrep keeps these differences on purpose. To remove them, the numbers would have to include conversations that nobody has checked, and hidden ones could then change an answer.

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
