# Security of `threadgrep serve`

`threadgrep serve` answers one request from another computer. It reads one line of JSON on standard input, writes one line of JSON on standard output, and ends.

A normal ssh key gives its owner a shell. If you want a key that can search and do nothing else, make `threadgrep serve` the forced command of that key.

## Set up a key that can only search

1. On the computer that searches, create a key for this purpose:

   ```sh
   ssh-keygen -t ed25519 -f ~/.ssh/threadgrep -C threadgrep
   ```

2. On the computer that answers, add one line to `~/.ssh/authorized_keys`. Write the full path of the program:

   ```text
   restrict,command="/home/me/.cargo/bin/threadgrep serve --only-under /home/me/projects --no-archive" ssh-ed25519 AAAA... threadgrep
   ```

   `restrict` switches off terminals and all forwarding. `command` runs instead of whatever the caller asks for.

3. On the computer that searches, tell ssh to use the key. Add this to `~/.ssh/config`:

   ```text
   Host desktop-search
       HostName desktop
       IdentityFile ~/.ssh/threadgrep
       IdentitiesOnly yes
   ```

4. Name it in the threadgrep config there:

   ```toml
   [[hosts]]
   name = "desktop"
   ssh = "desktop-search"
   ```

5. Check that the rule works. Search for a word that occurs only outside the allowed folder. The result must not contain it, and the `LEFT OUT` line must count the conversation.

## Restrictions

The serving side sets these, with flags or in the `[serve]` section of its own config. A flag wins over the config.

| Flag | Setting | Effect |
| --- | --- | --- |
| `--only-under FOLDER` | `only_under` | Only conversations that ran in this folder. Can be repeated |
| `--only-source NAME` | `sources` | Only this tool. Can be repeated |
| `--no-archive` | `archive = false` | No archived conversations and no archive folders |
| `--no-hidden` | `hidden = false` | Never return injected instructions, thinking or tool text |
| `--exclude-file FILE` | `exclude_file` | Leave out what an [exclusion list](#exclusion-list) names |
| `--strict` | `strict = true` | Hide every conversation about which something is [not known](#strict-mode) |
| `--no-subagents` | `subagents = false` | Nothing about subagents and runs without a person, whatever the caller asks |
| `--only-login LOGIN` | `logins` | Only conversations of this [login](#logins). Can be repeated |
| `--login-of FILE` | `login_of` | Says which login a conversation belongs to |
| `--max-seconds N` | `max_seconds` | End every request after this time. The default is 50 |
| | `max_results` | Most conversations in one answer. The default is 100 |
| | `request_kb` | Largest request. The default is 64 KB |
| `--home FOLDER` | | Read this home folder. The default is the one of the account |
| `--variable NAME` | `variables` | Let a variable of a tool count, such as `CODEX_HOME`. Can be repeated |

## What the caller controls

The caller controls the bytes on standard input. threadgrep treats them as data: it never passes a wording to a shell, to SQL or to a pattern language.

- A request has no field for a restriction. An unknown field is refused.
- `serve` ignores environment variables, because an ssh server can be set to accept variables from the caller. That includes `HOME`, `XDG_CONFIG_HOME`, `THREADGREP_*` and the variables of the tools, such as `CLAUDE_CONFIG_DIR`. The home folder comes from the account database of the system.
- The config is `.config/threadgrep/config.toml` in that home folder, unless the forced command has `--config FILE`. If you keep it elsewhere with `XDG_CONFIG_HOME`, you need that flag.
- If a tool keeps its data in another folder, write the folder in the config of this computer, under `roots`. You can also let one variable count with `--variable`. Then make sure that your ssh server does not accept that variable from callers.
- A request for a source that is not allowed is refused. A filter for a folder that is not allowed finds nothing.
- `show` gives the same answer for a conversation that does not exist and for one that the caller may not see. With a restriction, it reads the whole source first in both cases, so the time is about the same. A conversation that only its tool text or its attachments hide takes slightly longer, because these are read last.
- Conversations that a rule leaves out are dropped before anything is counted, so scores do not depend on them. Two numbers are reported: how many conversations are in other folders, and how many have no known folder.
- When a restriction is set, warnings do not contain paths. The caller can see how many conversations and messages it may search in each tool that it asks for.
- The config of the serving side can name archive folders. A caller can name some only when `serve` runs with `--allow-caller-roots`, and that flag cannot be combined with a restriction.
- A request must arrive within 10 seconds.
- If the config is not valid, or if a folder in a rule does not exist, `serve` refuses every request. The answer does not say why, because the reason can quote the config. Run `threadgrep config check` on that computer to see it.

## Strict mode

Without strict mode, a rule hides what it recognizes. With `--strict`, something that cannot be known also hides a conversation. It works with every other rule and also alone.

A conversation is hidden in these cases:

- It has no recorded folder, or one of its folders does not exist any more.
- Its origin is not known or was deleted. That is the conversation that started it, that it was forked from, or that it continues. An agent run by a script or by another program has no known origin, unless a thread of T3 Code names it.
- Its thread in T3 Code was deleted or has no message left.
- A record of it is damaged or cannot be read. This includes tool calls.

What came out of a hidden conversation is hidden too: its subagents, forks and copies. A conversation stays visible when only a subagent of it is hidden for its folder or its origin. An unreadable record hides all that belongs together.

`serve` refuses every request when something that it needs is missing:

- The T3 Code database. It says which conversations of other tools belong together. If the computer has none, write `enabled = false` under `[sources.t3code]`.
- The data of a source in `serve.sources`.
- A root or an archive folder that the config names.

`threadgrep config check` names what is missing.

Strict mode hides much. Tools delete old sessions and work in folders that are removed later. The number in `LEFT OUT` shows how many conversations that affects.

## Logins

`--only-login` allows the conversations of some accounts only. `*` stands for any text, and capitals do not matter. A conversation whose login is not known is not allowed.

T3 Code records an account for each thread and each session that it runs. That is the id of the provider in its settings. Most other tools do not record the account in a transcript, so you tell it in a list:

```text
# a conversation, or everything stored below a folder, and then the login
claude:5f0c2f8e-0000-4000-8000-000000000001  me@example.com
~/.claude-work  work@example.com
```

Name the file with `--login-of` or with `login_of`. In the config it can also be a command that prints such lines, as in `login_of = ["/usr/local/bin/logins", "--all"]`. The command runs for each request, without a shell and without the environment of the caller, and has 10 seconds. If the file or the command fails, every request is refused.

- A line about a conversation counts more than a line about a folder.
- When several logins are known for a conversation, all of them must be allowed.
- A subagent without a login of its own has that of the conversation that started it.
- The subagents, forks and copies of a conversation that is not allowed are hidden too. A conversation that started a subagent on another login stays visible, with the answer of that subagent in it.

## Exclusion list

A folder rule says what a caller may see. An exclusion list says what no caller may see, wherever it is. It is a file of its own:

```toml
# ~/.config/threadgrep/exclude.toml

# Conversations that ran in these folders. A path covers everything below it.
# A name matches a folder with that name anywhere. * stands for any letters
# inside a name, and ** for any number of folders.
folders = ["~/clients/quarry", "juniper-*"]

# Conversations with these words in the title. * stands for any text.
titles = ["pay roll", "salary*2030"]

# Conversations that are stored below these folders, such as the profile of
# another account.
roots = ["~/.claude-work"]

# Conversations that contain one of these words, except in one folder.
[[terms]]
words = ["Juniper Bay"]
except_folders = ["~/projects/shop"]

# In that folder, only the messages that contain them are hidden.
[[terms]]
words = ["Juniper Bay"]
hide = "messages"
folders = ["~/projects/shop"]

# A short word must stand alone, so that "JB" is not found in "objb".
[[terms]]
words = ["JB"]
whole_words = true

# Regular expressions, for names that follow a rule.
[[terms]]
patterns = ['\bJB-\d{4}\b']
```

Name the file with `--exclude-file` in the forced command, or with `exclude_file` in the `[serve]` section. Then run `threadgrep config check --set serve.exclude_file='"~/.config/threadgrep/exclude.toml"'` to see whether it is valid.

- Matching ignores case, accents, spacing and punctuation. `Juniper Bay` also finds `juniper-bay`, `JUNIPERBAY` and `juniper_bay_api`. The same goes for titles and folder names.
- Wide letters, ligatures and letters in circles count as the plain letters. Escapes such as `&#74;`, `%4A` and `\u004a` are resolved first.
- `patterns` uses the syntax of the [regex crate](https://docs.rs/regex/latest/regex/#syntax). Capitals do not matter. A pattern sees the text with its spaces and punctuation, and also with plain letters in place of accents and wide letters. The time to match grows only with the length of the text. A pattern that is not valid, too large or that matches an empty text makes the list invalid, and `serve` then refuses every request.
- When two sections apply to a conversation, the stricter one counts.
- The list applies to every source, to subagents, to archives and to `show`. `show` answers for a hidden conversation as if it did not exist.
- If one record of a conversation is hidden, its copies in other tools, its subagents and the conversation that started it are hidden too. A fork and its origin also hide each other, as far as [the tool records the origin](#forks).
- Conversations that nobody sees any more still count: deleted threads, and threads without a message. If a rule hides one of them, the conversations that belong to it are hidden too.
- A word is looked for in everything that the tool stored: thinking, tool text, injected text, attachments and fields that threadgrep does not know. The caller does not get these texts. `hidden_text = false` at the top of the file switches this off.
- threadgrep searches and ranks first. Then it reads everything that is stored about the best conversations and about all that belongs to them. If a rule hides one of them, the next one takes its place. So the time follows the amount of messages, and tool text adds little. On a Mac with 12 cores, a request with a word rule took 9 seconds. The store had 37 GB, of which 0.8 GB were messages.
- With `hide = "messages"`, a message is also hidden when an attachment, a reminder, a linked pull request or a tool result that was recorded with it contains the word. When threadgrep cannot tell which message such a record belongs to, the whole conversation is hidden.
- A title rule counts for every title that a conversation had, as far as the tool keeps the old ones.
- A `roots` rule counts for the path in the config, for every link on the way, and for the real place of the file.
- Words, patterns and bare names in `folders` are also looked for in the remotes of the git repository around a folder. When its configuration is there and cannot be read, the conversation is hidden.
- The title of a project in T3 Code counts as a title. Text files in the folder beside a transcript that has its name count as tool text. Claude Code keeps long tool results there.
- In a [packed conversation](archives.md#packed-conversations), every file counts, and so does every older state of it. A word that is in another file than the transcript hides the whole conversation, also with `hide = "messages"`.
- With a folder rule, a conversation without a known folder is hidden. A git worktree counts as part of its repository, as long as it still exists.
- The answer holds one number: how many conversations were left out, wholly or in part. It counts what a title, a folder, a store or a visible message hides. It is the same for every request, so a caller cannot use it to test for a word. Subagents and copies are counted separately.
- When only tool text, an attachment or another text that is never shown hides a conversation, the answer does not mention it at all. The number of conversations that were searched still includes it.
- The order of the answer and its scores are the same as if the hidden conversations did not exist.

### When something cannot be read

What cannot be read cannot be checked. With an exclusion list, `serve` then hides every conversation that the unread part can belong to:

- A damaged line, a line above `limits.line_mb` or a file that unpacks to more than `limits.unpacked_mb` hides the conversation of that file.
- A file that cannot be opened hides the conversations that its name tells.
- When the name does not tell them, or when a folder or a link cannot be read, all conversations of that tool are hidden.
- A damaged record in a database hides the conversation that it belongs to. That includes a record of a tool call that is not complete JSON.

Unless the damage is in a text that is never shown, the answer then has the warning that something could not be checked. Run `threadgrep sources` on the serving computer to see which file it is. Repair the file, or skip it with `exclude_files`.

`serve` refuses every request, without a search, in these cases:

- The list is missing, cannot be read, has a mistake or has no rule.
- The time limit passes before all messages are read.
- The database of T3 Code cannot be read. It says which conversations of other tools belong together, so nobody can know what to hide. A database that is not there at all stops the search only in [strict mode](#strict-mode).

If the time limit passes later, the answer holds the conversations that were checked until then, and `incomplete` is `true`.

### Forks

A fork is a new conversation that starts with a copy of another one. If a word or a title is only in the origin, threadgrep must know which conversation that was.

| Tool | Does it record the origin of a fork? |
| --- | --- |
| T3 Code, Codex, Qwen Code, Pi | Yes |
| Claude Code | Yes, in a field, or because the copied records keep the id of the origin. A copy without either cannot be recognized |
| OpenCode | Since version 2. Version 1 does not record it |
| Cline | Yes, for sessions. Tasks of Cline and Roo Code record only the task that started them |
| Goose, Kimi CLI, Continue | No |
| Gemini CLI | No, for a conversation that was saved with `/chat save` |
| Crush, Zed | They record only the conversation that started a subagent |
| Aider, custom sources | No |

Where the answer is no, a fork is judged by its own text, title and folder. The copied part is in it, so a word from there still hides it.

### What the list cannot do

- It does not follow `include` in the configuration of a repository. A folder that was deleted has no remotes any more. Strict mode hides its conversations.
- It compares letters. A nickname, a translation, a misspelling, or a letter from another alphabet that looks the same is not found. Neither is a word inside an image.
- It does not look at field names of only letters, digits and `_`, at ids, or at encoded data of 200 characters or more, such as a picture.
- It does not check sources that are switched off, or files that `exclude_files` skips. The caller gets nothing from them either, but a title or a word that is only there hides no copy elsewhere.
- It cannot know that a damaged line said which other conversation started this one. That other conversation stays visible.
- A conversation that a hidden one only mentions stays visible. So does text that somebody copied from a hidden conversation, unless it contains one of the words.
- What belongs together is decided at the start of a request, and the text is read once more just before it is returned. A new subagent or fork that arrives in between, usually within seconds, can be missed for one answer.
- Someone with two copies of an answer, from before and after a change, can see that something changed. The size of an answer and the time that it takes can also show this.

## How the folder rule decides

A conversation records the folders that it ran in. threadgrep follows symlinks and `..` in each of them, and then compares. The conversation is allowed only when all its folders are inside an allowed folder.

- A conversation without a recorded folder, or with a relative one, is left out and counted.
- A folder that no longer exists is compared as it is written. threadgrep cannot know whether it was a symlink.
- A damaged line cannot be read, so a folder that only this line names is not checked. With an exclusion list or in strict mode, the whole conversation is hidden instead.
- A git worktree outside the allowed folder is outside, even when its repository is inside.
- A subagent is judged by its own folders.
- With `--no-subagents`, a session that another program started counts as a run without a person, unless a thread of T3 Code names it. threadgrep recognizes such runs of Claude Code, Codex and T3 Code. For other tools, it knows only the subagents that they record.

## What this does not protect

- The rule is about where a conversation ran. An agent that worked in an allowed folder can have read files elsewhere, and the conversation then contains their text.
- The caller can see everything that the rules allow, passwords in those conversations included.
- A caller can keep the computer busy for `max_seconds` per request, and can send many requests.
- The files that hold the conversations belong to the user who runs `serve`. Whoever can change those files can also change the folders that they record.

## The other direction

A host that you search is not trusted either:

- threadgrep removes control characters and escape sequences from everything that it receives.
- It limits the size of an answer and the time to wait.
- In a command from a host, it keeps only the variables that say where a tool stores its data, such as `CODEX_HOME`. A variable such as `PATH` or `LD_PRELOAD` is dropped.
- It quotes every value in the commands that it prints. Read a printed command before you run it, because a host decides what is in it.
- It drops a link from a host unless it starts with `http:` or `https:`, or has the form that this computer uses for that tool.

## Queries in the config

A [custom source](custom-sources.md) can contain an SQL query. The query comes from your own config, never from a request. SQLite opens the database for reading only, and refuses every statement except one `select`. It cannot attach another database or load an extension.

## Report a problem

Use a [private security advisory](https://github.com/GeiserX/threadgrep/security/advisories/new). Do not put real conversations in a report.
