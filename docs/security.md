# Security of `threadgrep serve`

`threadgrep serve` answers one request from another computer. It reads one line of JSON on standard input, writes one line of JSON on standard output, and ends.

A normal ssh key gives its owner a shell. If you want a key that can search and do nothing else, make `threadgrep serve` the forced command of that key.

> [!WARNING]
> Do not use `serve` of version 0.1.0 with an exclusion list as a protection. It does not check the files beside a transcript, or older copies in another database or archive. Update to the newest version on the computer that runs `serve`.
>
> Version 0.2.0 can return a conversation that the rules should hide. [The changelog](../CHANGELOG.md) lists the cases that version 0.3.0 closes. Update every computer that answers with `serve`. Some limits stay open in 0.3.0: see [below](#what-the-list-cannot-do).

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

5. Check that the rule works. Search for a word that occurs only outside the allowed folder. The result must not contain it. With `totals = true` and a folder rule alone, the `LEFT OUT` line counts the conversation. [By default](#what-the-caller-learns), no number is shown.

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
| `--hide-parents` | `hide_parents = true` | Also hide a conversation when [one of its subagents](#what-belongs-together) is hidden for its folder, origin or login |
| `--only-login LOGIN` | `logins` | Only conversations of this [login](#logins). Can be repeated |
| `--login-of FILE` | `login_of` | Says which login a conversation belongs to |
| `--allow-caller-rules` | | Let a request bring [rules of its own](#rules-that-come-with-a-request) |
| | `cache = "FOLDER"` | Remember [where transcripts belong](#a-faster-answer). Off by default |
| | `index = "FOLDER"` | Remember [which lines a search needs](search-index.md). Off by default |
| `--max-seconds N` | `max_seconds` | End the search or `show` at about this time. Waiting for the request and for the caller to read the answer has its own limits. The default is 50 |
| | `totals = true` | Tell the caller [how much was searched and left out](#what-the-caller-learns). Off by default |
| | `max_results` | Most conversations in one answer. The default is 100 |
| | `request_kb` | Largest request. The default is 64 KB |
| `--home FOLDER` | | Read this home folder. The default is the one of the account |
| `--variable NAME` | `variables` | Let a variable of a tool count, such as `CODEX_HOME`. Can be repeated |

## What the caller controls

The caller controls the bytes on standard input. threadgrep treats them as data: it never passes a wording to a shell, to SQL or to a pattern language.

- A request cannot change a restriction of this side. With `--allow-caller-rules` it can [add an exclusion list](#rules-that-come-with-a-request), which only hides more. An unknown field is refused.
- `serve` ignores environment variables, because an ssh server can be set to accept variables from the caller. That includes `HOME`, `XDG_CONFIG_HOME`, `THREADGREP_*` and the variables of the tools, such as `CLAUDE_CONFIG_DIR`. The home folder comes from the account database of the system.
- The config is `.config/threadgrep/config.toml` in that home folder, unless the forced command has `--config FILE`. If you keep it elsewhere with `XDG_CONFIG_HOME`, you need that flag.
- If a tool keeps its data in another folder, write the folder in the config of this computer, under `roots`. You can also let one variable count with `--variable`. Then make sure that your ssh server does not accept that variable from callers.
- A search in a source that is not allowed is refused, and `show` answers at once that there is nothing. A filter for a folder that is not allowed finds nothing.
- `show` gives the same answer for a conversation that does not exist and for one that the caller may not see. With a restriction, it reads the whole source first in both cases. The time can still differ, and also the answer when the computer runs out of open files, see [below](#what-the-caller-learns).
- Conversations that a rule leaves out are dropped before anything is counted, so scores do not depend on them. That includes how much [each of several wordings](configuration.md#several-wordings) counts. A conversation that is left out only at the end of the request was allowed at its start, and it still counts in the scores and totals of that answer.
- The answer can have weak results, which the [second, looser search](configuration.md#the-second-looser-search) found. All rules, filters and checks are the same in both searches. Both use one reading of the store, and a conversation that one of them found hidden is hidden for the other. A request cannot change the `[loose]` section of this side, and `below = 0` there switches the second search off for every caller.
- The second search never looks at tool text or at subagents unless the request asks for them and `--no-hidden` or `--no-subagents` does not forbid it. The name of a folder counts only when the answer shows that folder.
- When a restriction is set, warnings do not contain paths.
- The config of the serving side can name archive folders. A caller can name some only when `serve` runs with `--allow-caller-roots`, and that flag cannot be combined with a restriction.
- A request must arrive within 10 seconds.
- If the config is not valid, or if a folder in a rule does not exist, `serve` refuses every request. The answer does not say why, because the reason can tell something about the config. Run `threadgrep config check` on that computer to see it.

## What the caller learns

A rule about folders or sources alone looks only at each conversation and [its copies](#several-copies-of-a-conversation). The answer then says how many conversations and messages were searched in each tool. With `totals = true` in `[serve]`, it also says how many conversations are in other folders, and how many have no known folder.

With `--only-under` or `--no-archive` alone, a caller who already knows the exact id of a hidden conversation can find out that a visible subagent belongs to it. The answer does not give the id of the hidden conversation. The visible subagent can still hold text that it copied from there, see [what belongs together](#what-belongs-together).

`--exclude-file`, `--strict`, `--only-login` and `--hide-parents` also check [what belongs together](#what-belongs-together). With any of them:

- The answer has no totals, no number of excluded conversations and no warning about damage in a single conversation. It says only that these are withheld. One warning stays, see [when something cannot be read](#when-something-cannot-be-read). A number that changes from one day to the next can show that something is hidden. `threadgrep sources` on the serving computer shows its owner what could not be read.
- With `totals = true` in `[serve]`, the caller gets the numbers again, and the warnings that say nothing about a hidden match. The caller then knows that something is hidden and how much. The numbers do not depend on the words of the search.
- A store that holds only hidden conversations gives the same answer as an empty one.
- `serve` ignores the time limit in a request, and uses its own. If the time passes before everything is checked, it answers with an error and returns nothing. That error can come from hidden conversations that take long to read. If you see it, raise `max_seconds`.

With any restriction, `unpack` does not give the path of a compressed transcript, only its ending. `resume.env` still names the folder of the tool when that is not the usual one, as the config or the tool sets it.

**The time of an answer can still show something.** A conversation can be hidden only by its tool text, its attachments or an older state. It is a candidate until these are read. A search for words in its visible messages, or `show` with its id, then takes longer than it would without the conversation. With many megabytes beside a transcript, that can be a large part of a second or more. Rules about folders, titles and visible messages decide earlier, and their difference is much smaller. The total time also grows with everything that is stored, hidden or not. The second search can make these differences larger, because it checks more conversations. Whether it starts depends only on the results that the caller gets. Both searches have one time limit together. threadgrep does not hide these differences. While a database is locked, a request that takes longer also ends more often with an error that some data could not be read or that the time limit passed.

**The error about too many open files can do the same.** When the computer or the process runs out of open files during a request, this error can tell a caller that something hidden matches, but never what. See [when something cannot be read](#when-something-cannot-be-read).

## What belongs together

The subagents, forks and copies of a conversation can hold its text. With one of the four rules above, they are hidden when the conversation is hidden, for whatever reason, also when they ran in an allowed folder themselves.

The other direction depends on the reason:

| Why a subagent or a fork is hidden | The conversation that it came from |
| --- | --- |
| The exclusion list | Hidden |
| Something of it is damaged or cannot be read | Hidden |
| Its folder, its origin or its login | Stays visible. With `--hide-parents`, a subagent hides it |
| `--no-archive` or `--no-subagents` | Stays visible |

So without `--hide-parents`, a subagent in a forbidden folder or on a forbidden login leaves traces. The visible conversation that started it holds its task and its answer. A fork never hides its origin for its folder, origin or login, because nothing of the fork is in the origin.

With a rule about folders or sources alone, each conversation counts by itself. A fork in an allowed folder is then visible, with the text that it copied, although its origin is in another folder. Add `--strict` if that is not what you want.

## Strict mode

Without strict mode, a rule hides what it recognizes. With `--strict`, something that cannot be known also hides a conversation. It works with every other rule and also alone.

A conversation is hidden in these cases:

- It has no recorded folder, or one of its folders does not exist any more. A [deleted worktree of T3 Code](#deleted-worktrees) can still count.
- Its origin is not known or was deleted. That is the conversation that started it, that it was forked from, or that it continues. An agent run by a script or by another program has no known origin, unless a thread of T3 Code names it.
- Its thread in T3 Code was deleted or has no message left.
- A record of it is damaged or cannot be read. This includes tool calls.

What came out of a hidden conversation is hidden too, see [what belongs together](#what-belongs-together).

`serve` refuses every request when something that it needs is missing:

- The T3 Code database. It says which conversations of other tools belong together. If the computer has none, write `enabled = false` under `[sources.t3code]`.
- The folder where a source in `serve.sources` keeps its data. That it holds no conversation is no reason to refuse.
- A root or an archive folder that the config names. If the name has `*` or `?`, at least one folder must match.

`threadgrep config check` names what is missing.

Strict mode hides much. Tools delete old sessions and work in folders that are removed later. To see how many conversations that affects, set `totals = true` for a while.

### Deleted worktrees

T3 Code can make a git worktree for a thread and delete it later. With an exclusion list, `--strict`, `--only-login` or `--hide-parents`, such a folder counts as part of its project when the records of T3 Code prove which project it was:

- The worktree was in the folder `worktrees` of T3 Code, or in one that `worktrees` in the `[serve]` section names. Any other deleted folder is unknown, because something else can have been there.
- The worktree does not exist any more.
- Every thread that names it, also a deleted one, belongs to the same project.
- That project has one folder, and the folder still exists.

The rules then judge the folder of the project and also the old path. In all other cases, the conversation stays hidden in strict mode.

## Logins

`--only-login` allows the conversations of some accounts only. `*` stands for any text, and capitals do not matter. A conversation whose login is not known is not allowed.

T3 Code records an account for each thread and each session that it runs. That is the id of the provider in its settings. Most other tools do not record the account in a transcript, so you tell it in a list:

```text
# a conversation, or everything stored below a folder, and then the login
claude:5f0c2f8e-0000-4000-8000-000000000001  me@example.com
~/.claude-work  work@example.com
```

Name the file with `--login-of` or with `login_of`. In the config it can also be a command that prints such lines, as in `login_of = ["/usr/local/bin/logins", "--all"]`. The command runs for each request, without a shell and without the environment of the caller, and has 10 seconds to print them and to end. The list must be a normal file, or the output of the command, of at most 64 MB. If the file or the command fails, every request is refused.

- A line about a conversation counts more than a line about a folder. Write the id with the same capitals as `threadgrep` shows it. With other capitals, the line does not count, and a line about the folder decides.
- When several logins are known for a conversation, all of them must be allowed.
- A subagent without a login of its own has that of the conversation that started it.
- The subagents, forks and copies of a conversation that is not allowed are hidden too. A conversation that started a subagent on another login stays visible, with the answer of that subagent in it, unless you add [`--hide-parents`](#what-belongs-together).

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

Name the file with `--exclude-file` in the forced command, or with `exclude_file` in the `[serve]` section. Then run `threadgrep config check --set 'serve.exclude_file=~/.config/threadgrep/exclude.toml'` to see whether it is valid.

- Matching ignores case, accents, spacing and punctuation. Accents here are all marks that Unicode puts on a letter, also Hebrew points, Arabic vowel signs and some vowels below a Thai letter. `Juniper Bay` also finds `juniper-bay`, `JUNIPERBAY` and `juniper_bay_api`. The same goes for titles and folder names.
- Because these marks do not count, a rule can hide more than the exact word: two words that differ only in their marks are one word here. A word that is too short without its marks makes the list invalid, and `serve` then refuses every request. `except_folders` leaves out only accents such as the one in `é`, and compares all other marks. So an exception for one folder does not cover another one that has other marks.
- The id of a conversation can have accents or marks too. A record that stores the id in another form, or with other capitals, still belongs to the conversation.
- Wide letters, ligatures and letters in circles count as the plain letters. `ß` counts as `ss`, `ı` as `i`, `œ` as `oe`, `æ` as `ae`, and a Greek `ς` at the end of a word as `σ`. A pattern in `patterns` does not know these five. Escapes such as `&#74;`, `%4A`, `\u004a` and `\303\272` (bytes, as git writes them) are resolved first, also when they are inside each other. So are all names that HTML has for characters, such as `&percnt;`, and a backslash before a sign, as in `\/`. This is repeated until nothing changes, and each step is checked. Where an escape can be read in two ways, both are checked: `\n` can be a new line or a part of `C:\new`. If a text can be read in more than 64 ways, its conversation is hidden.
- `patterns` uses the syntax of the [regex crate](https://docs.rs/regex/latest/regex/#syntax). Capitals do not matter. A pattern sees the text with its spaces and punctuation, and also with plain letters in place of accents and wide letters. An accent in a pattern can be stored in the text in another way or in another order. The time to match grows only with the length of the text. The checks are fastest when every pattern has at least two fixed letters or digits.
- A pattern that is not valid, too large or that matches an empty text makes the list invalid, and `serve` then refuses every request. Look-around, such as `(?=...)`, and backreferences are not valid. `threadgrep config check` names the section and the number of the pattern, and does not print it.
- When two sections apply to a conversation, the stricter one counts.
- The list applies to every source, to subagents, to archives and to `show`. `show` answers for a hidden conversation as if it did not exist.
- If one record of a conversation is hidden, its copies in other tools, its subagents and the conversation that started it are hidden too. A fork and its origin also hide each other, as far as [the tool records the origin](#forks).
- Conversations that nobody sees any more still count: deleted threads, and threads without a message. If a rule hides one of them, the conversations that belong to it are hidden too.
- A word is looked for in everything that the tool stored: thinking, tool text, injected text, attachments and fields that threadgrep does not know. The caller does not get these texts. `hidden_text = false` at the top of the file switches this off.
- threadgrep searches and ranks first. Then it reads everything that is stored about the best conversations and about all that belongs to them. If a rule hides one of them, the next one takes its place. So the time follows the amount of messages and the size of the conversations that it checks before it answers. In a very large T3 Code database, such a request can be slow.
- With `hide = "messages"`, a message is also hidden when an attachment, a reminder, a linked pull request or a tool result that was recorded with it contains the word. A database row that names only the conversation does not count with `hide = "messages"`. Its text is never shown, and the conversation stays visible. If such rows must count, use a rule without `hide = "messages"`. With `hide = "messages"`, the name of a subagent can tell that another subagent with the same id exists, also when all messages of that one are hidden.
- A title rule counts for every title that a conversation had, as far as the tool keeps the old ones.
- A `roots` rule counts for the path in the config, for every link on the way, and for the real place of the file.
- Words, patterns and bare names in `folders` are also looked for in the remotes of the git repository around a folder. When its configuration is there and cannot be read, the conversation is hidden.
- The title of a project in T3 Code counts as a title. Every file in the folders of a conversation counts as tool text, whatever its name is. This also holds for the folder beside a link to a transcript, and for the folder that stays in Claude Code when its transcript is moved. Claude Code keeps long tool results there. The only exception is a file that threadgrep reads as a conversation of the same group, because it is checked as that one. Other folders of a tool, such as the one with earlier versions of edited files, are not read.
- In a [packed conversation](archives.md#packed-conversations), every file counts, and so does every older state of it. A word that is in another file than the transcript hides the whole conversation, also with `hide = "messages"`.
- With a folder rule, a conversation without a known folder is hidden. The same goes for a session of Gemini CLI or Qwen Code with the hash of a folder that nothing else names, and for the `logs.json` and the saved chats (`checkpoint-*.json`) of a project with such a hash. It also goes for a session of Kimi CLI when `kimi.json` does not have its folder. The further folders of that session do not make it known. A git worktree counts as part of its repository, as long as it still exists. For worktrees of T3 Code, see [deleted worktrees](#deleted-worktrees).
- With [`totals = true`](#what-the-caller-learns), the answer holds the number of conversations that were left out, wholly or in part. It counts what a title, a folder, a store or a visible message hides. It is the same for every request, so a caller cannot use it to test for a word. Subagents and copies are counted separately. A source that the caller may not ask for does not count.
- That number does not include a conversation that is hidden only by a text that is never shown, such as tool text or an attachment. The number of conversations that were searched does include it.
- The order of the answer and its scores are the same as if the hidden conversations did not exist. The only exception is when a conversation becomes hidden between the first check and the repeat check at the end of the request: it is dropped before anything is shown, without recomputing scores or refilling the limit. When none of `--strict`, `--only-login`, `--hide-parents` and an exclusion list is on, but another rule such as `--only-under` is, the next conversation takes its place.

### Several copies of a conversation

The same conversation can be stored twice, for example in two project folders or also in an archive. With `--only-under`, `--no-subagents` or `--only-login`, it is shown only when every copy that threadgrep knows passes the rule. `--no-archive` alone judges each copy by itself, so it leaves out the archived copy and still shows the other one.

- This also holds for a copy that the search leaves out because of the request, `--only-source` or `--no-archive`. That a copy is archived does not hide the others.
- Each copy is judged as if it was the only one. A file without any readable message hides the conversation whose copy it is, for example when it is empty, cut off or a link that leads nowhere. This also holds for a session file that OpenCode left in `storage/` without its messages. Delete that file or bring its messages back to see the conversation again. A copy with one damaged line hides it only when that copy alone would be hidden, for example because the line had its folder.
- Upper and lower case and the way an accent is written make no difference in the name of a copy, because some disks change them. This holds for every rule that looks at all copies: `--only-under`, `--no-subagents`, `--only-login`, `--strict`, `--hide-parents` and an exclusion list. So two different conversations of one tool can count as copies of each other. For a custom source, this is so for `Notes.jsonl` and `notes.jsonl` directly below two different roots, and for two files with the same path below them. When one of the two does not pass, the other one is hidden too, without a warning. To see it, give the files different names.
- The older copies in the next section count too, for example the file that OpenCode or Goose leaves beside its new database.
- threadgrep knows whose copy an unreadable file is only from its path. When the id is only inside the file, such a copy hides nothing. This is so for `logs.json` of Gemini CLI and Qwen Code, and for Aider. It is also so for a file of Pi with a name of your own and for a custom source with `fields.id`.
- When the whole folder of a project cannot be read, nobody knows which conversations are in it. Without an exclusion list, it hides nothing. The same goes for a project folder of Claude Code with a list. For the other tools, a list then hides more: see [When something cannot be read](#when-something-cannot-be-read). A folder of Cline or Kimi CLI that belongs to one conversation hides that one and its subagents.
- A thread of T3 Code without messages does not hide the other copy, because its row can be read. The row must pass the rules, also when the tool deleted the thread and kept the row. A session of Crush or Goose without messages is judged in the same way.
- A subagent is not a copy of the conversation that started it. When only the subagent cannot be read, that conversation stays.
- When a copy that the search left out cannot be read, the answer says nothing about it. `threadgrep sources` on the computer with the data names the file.
- When a copy is packed, unpacked, moved or emptied during a request, `serve` can miss it. The conversation can then be in this one answer. This holds with every rule about second copies, also with an exclusion list. The next request looks for the copy again. So do not search while a job packs or moves conversations, or repeat the request after it.
- With one of these three options, second copies are read also when the archive is left out. With `--only-login`, `--no-archive` then saves little time.
- A Codex file can have [another id inside](#what-the-list-cannot-do) than in its name. With `--only-under` or `--no-subagents` and no exclusion list, threadgrep therefore opens each Codex file that the search leaves out, and reads its start. It does this only when the search also reads a Codex conversation, whether that one matches or not. The time grows with the number of these files. In a test with four of them for each file that is searched, a search took up to about half more time than without this check. With thousands of them and only few files to search, it can take several times as long. The first such search after a start of the computer can take some seconds longer.
- When the time limit ends a search with only `--only-under` or `--no-subagents`, the answer leaves out each conversation with a copy that was not read yet. The answer says that it is incomplete. The name of a Codex file does not always tell whose copy it is. So when many of them were not read, every conversation of Codex can be missing, and the answer names Codex in a warning. A longer time limit helps.

### Older copies of a conversation

Tools and backups can leave more than one copy of a conversation. The rules read every copy that threadgrep knows. A hidden word in an older copy, or damage in it, hides the conversation, also when the newer copy is clean:

| Tool | The older copy, below the folder of the tool |
| --- | --- |
| Any tool with an [archive folder](archives.md) | A file there, or a packed file, beside the one that the tool still has |
| Every tool that keeps `.jsonl` or `.json` files | The same file with `.zst` or `.gz` at the end of its name, beside the plain one |
| Codex | `archived_sessions/`, and a second file with the same id |
| OpenCode | `storage/session/` beside `opencode.db`, and `project/*/storage/session/` beside both |
| Codex, Cline, Continue | A compressed copy of the list with the names or folders of all conversations |
| Goose | `sessions/*.jsonl` beside `sessions.db` |
| Gemini CLI, Qwen Code | `tmp/*/logs.json` and `tmp/*/checkpoint*.json`. Qwen Code also has `projects/*/chats/archive/` |
| Cline | `tasks/<id>/` beside the session that continues the task |
| Kimi CLI | `context_<number>.jsonl` beside `context.jsonl` |

threadgrep does not know a copy in a folder that is not in its config. It does not read the history of Aider when somebody compressed it in the folder of the tool, or a compressed file of Cline in an archive folder. It also does not unpack a compressed file inside a `.tar.gz`.

Some tools can name another folder for conversations in a file: Crush in `projects.json`, Pi and Qwen Code in `settings.json`. threadgrep reads the plain file and its compressed copies, and searches each folder that one of them names. It cannot find a folder that is written as a relative path or with a variable, such as `$HOME/talks`. In `projects.json` of Crush, it does not find one that begins with `~/` either. Add that folder to the config.

### When something cannot be read

What cannot be read cannot be checked. With an exclusion list, `serve` then hides every conversation that the unread part can belong to:

- A damaged line, a line above `limits.line_mb` or a file that unpacks to more than `limits.unpacked_mb` hides the conversation of that file. When the unread part can say where a conversation comes from, every conversation of that tool is hidden, and the answer does not always warn.
- A file that cannot be opened hides the conversations that its name tells.
- A link that leads nowhere hides the conversation whose file or folder it should be. When it has the place of no conversation, it hides nothing. The databases in the next line are an exception.
- Zed, OpenCode and Goose have a database that knows more about a conversation than the file or database with its text. It can say that the conversation is archived, or give it another title or folder. When there is something with the name of this database and it cannot be read, the conversations are hidden. A database of OpenCode or Goose with tables that threadgrep does not know counts as one that cannot be read. This also holds for a folder, a pipe or a link that leads nowhere in its place. `--no-archive`, `--no-subagents` and `--only-under` do the same without a list. When there is nothing with that name, nothing is hidden. A plain file that is missing at the moment when `serve` looks counts as nothing.
- When the text of Zed, OpenCode or Goose is reached through a link, `serve` looks for this database beside the real files and in the folder of the tool. The stricter answer counts.
- The database of T3 Code says which sessions of Claude Code, Codex, Gemini CLI and OpenCode are archived or belong to a subagent, and what a person did not type. When there is something with its name and the whole database cannot be read, `serve` refuses each request with a list. With `--no-archive`, `--no-subagents`, `--no-hidden` or `--only-under` alone, it then leaves out the threads of T3 Code and all sessions of these four tools. This also holds for a folder, a pipe or a link that leads nowhere in its place. `threadgrep sources` on the computer with the data names the table. A version of T3 Code can also have threads, but not the table of links that threadgrep knows, or not all of its columns. Then the threads and all sessions of these four tools are left out too, also with a list. With `--only-under` alone, nothing is left out in this second case, because the folder is in the record of each conversation. The answer of `search` says why and what helps: update threadgrep. When a version keeps this table but writes its links somewhere else, threadgrep does not notice it. When the table goes away during a request, that one answer only says that some data could not be read. With an exclusion list, `--strict`, `--only-login` or `--hide-parents`, it can then leave out every conversation, also from other tools. When there is nothing with that name, nothing is hidden. A session that only its thread in T3 Code hides is then shown, and the answer does not warn. This also holds for a short time in which the database is moved or replaced. With `--strict`, `serve` refuses the request. If you rely on what T3 Code knows to hide a session, use `--strict`. `--strict` cannot tell when an older T3 Code database is read instead, or when the database is there but its tables are still empty. Move old databases out of the folders that threadgrep reads. threadgrep does not read `state.sqlite`, the database of older T3 Code versions. With such a version, no rule can use what T3 Code knows about its threads, for example that one is archived. With `--strict`, `serve` refuses each request then. Otherwise the answer does not say so, but `threadgrep sources` on that computer names the file. If you need these rules, update T3 Code.
- When a row about a thread or its session in the database of T3 Code is damaged, `serve` hides every conversation that the row can be about. If the row does not name the session, that is every session of the tool. If the row of a thread is damaged, nobody knows which thread it belongs to. So an exclusion list or `--hide-parents` then hides all threads of T3 Code and the sessions that they run, also in the files of the other tools. `--only-under` alone does not need these rows. A row also counts as damaged when its JSON has another shape than T3 Code writes, for example a list in the place of an object. A damaged row that links a thread to its session hides the thread too. The answer warns, with one exception. When threadgrep does not know the tool in that row, an answer with an exclusion list, `--strict`, `--only-login` or `--hide-parents` does not say that the thread is missing.
- Some rows with a wrong value are not noticed, and a session that is hidden only because of its thread is then shown. This is so when the row that links the two names no thread, a thread that does not exist, or a tool that threadgrep does not know.
- threadgrep knows only the sessions that T3 Code runs with Claude Code, Codex, Gemini CLI and OpenCode. When another tool ran the session, such as Pi, a hidden thread does not hide the file of that session. To hide it, name its folder, a word in it or its title in the [exclusion list](#exclusion-list). The title must be the one in the session file, because the title of the thread in T3 Code does not count for it.
- `threadgrep sources` on the computer with the data names the database, the table and the number of the damaged row, without its content. To see the conversations again, close T3 Code, make a copy of the database and correct that row. If you delete the row, `serve` no longer hides what only this row could hide.
- A database that is reached through a hard link is not supported, because SQLite keeps its log beside the name that the writer used.
- When a folder of Claude Code belongs to one session and cannot be read, that session is hidden. When it is the folder of a project, nobody knows which sessions are in it. The sessions in other folders stay visible. A thread of T3 Code is hidden when its session is not found anywhere, because it can be in that folder.
- For the other tools, a folder that cannot be read hides all conversations of the tool. So does a file whose name does not tell the conversation.
- When a file that names another folder for conversations cannot be read, nobody knows what is in that folder. That hides all conversations of the tool. It can happen with the settings of Pi and Qwen Code and with the list of projects of Crush.
- A damaged record in a database hides the conversation that it belongs to. That includes a record of a tool call that is not complete JSON.

When it is not known which conversations a folder or a file holds, the answer warns that some data could not be read. It names no tool and no path. The caller is not told about damage in a single conversation. With `totals = true`, the answer warns about that too, unless the damage is in a text that is never shown.

Some parts of a database, such as its tool calls, are read only for conversations that match the request. If such a part cannot be read, these conversations are left out without a warning. A warning would tell the caller that something hidden matches. Run `threadgrep sources` on the serving computer to see which file it is. Repair the file, or skip it with `exclude_files`.

When only few files may be open, `serve` works with fewer threads. If it still runs out of open files, it tries that part once more alone, or the whole request when there are restrictions without an exclusion list. If that fails too, the whole request ends with the error `too many files are open to check safely; ask again`. That error can also show [that something hidden matches](#what-the-caller-learns). `ulimit -n` shows the limit of the shell that starts `serve`, and `ulimit -n 1024` raises it.

When another program has locked a database, `serve` waits for it. With an exclusion list, `--strict`, `--only-login` or `--hide-parents`, it normally waits at most 5 seconds in the whole request. Otherwise it waits at most 5 seconds for each reading. The time limit of the request always ends the wait.

With one of these four settings, `serve` tries a conversation once more when one of its databases could not be read. Before this second try, every request reads a little of each database that it needs. When that fails, or when another file is in the place of a database by then, a search warns that some data could not be read and has `incomplete: true`. `show` gives the same error for every conversation that it does not return. This does not depend on what matches. The warning can also come from a database that has nothing to do with the tools in the search, such as the sidebar of Zed.

In rare cases, a conversation is still missing without a warning, and `show` says that there is no such conversation. It happens when a lock begins after this reading and lasts longer than `serve` still waits, or when a database is replaced after it. It can also happen when two or more readings in a row fail in a thread that helps. With one failed reading, nothing is lost. Nothing hidden is shown.

With an exclusion list, a damaged database can lose conversations without a warning, in the worst case all of that database. To check one, close the tool and copy the database. Copy the file that ends with `-wal` too if there is one, because the newest data can be in it. Then run `sqlite3 <copy> "PRAGMA quick_check"`. Any line other than `ok` means damage.

`serve` refuses every request, without a search, in these cases:

- The list is missing, cannot be read, has a mistake or has no rule.
- The time limit passes before everything is checked.
- The database of T3 Code is there and cannot be read. It says which conversations of other tools belong together, so nobody can know what to hide. A database that is not there at all stops the search only in [strict mode](#strict-mode).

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

- It does not follow `include` in the configuration of a repository. A folder that was deleted has no remotes any more. Strict mode hides its conversations, except in a [deleted worktree](#deleted-worktrees) of a known project, whose remotes count.
- When the `.git` file of a git worktree has a wrong path, threadgrep does not know its repository, so a rule about that repository does not hide the worktree.
- It can only find text that the tool still stores. While T3 Code runs, it normally deletes the record of a title, branch or folder change after about one to two days. A name that a thread had only in between can then be gone, so a rule about that name no longer hides the thread. The title at creation, the current title and the messages stay, unless the thread was deleted. For threads imported from the first version of T3 Code, titles from before the import can be gone too. T3 Code can also delete old tool steps. This cleanup is off by default. When it is on, a word that was only in a deleted step hides nothing any more, and the conversation can be shown.
- It compares letters. A nickname, a translation, a misspelling, or a letter from another alphabet that looks the same is not found. Neither is a word inside an image.
- It can miss a name below two or more levels of escapes, when a program did not escape the `\`, `%` or `&` that was already in the text. One example is `&&#3574;uniper`: HTML reads the number as another letter, so the `J` is lost. In a test with such programs, 33 of 24,000 random sets of conversations showed a name that way.
- Programs that escape their own signs are tested too. With two levels, a test tries each pair of common escapes on a letter and on a space, with each choice of nearby characters, and finds every name. More levels are tested by chance only. No name got through in 2,000,000 texts with three levels, in 300,000 with four and in 60,000 with five. A rare gap is still possible there.
- It does not look at field names of only letters, digits and `_`, at ids, or at encoded data of 200 characters or more, such as a picture. A long path is not encoded data. In a database, it does not look into a binary value that is not text.
- It does not check sources that are switched off, or files that `exclude_files` skips. The caller gets nothing from them either, but a title or a word that is only there hides no copy elsewhere.
- When a Crush database is outside the folder of its project, and no list names that project, a word in the name of the project folder is not seen.
- An old session of Qwen Code has only a hash of its folder. threadgrep looks for that folder in the first line of the newer sessions. When only a later line names it, the folder is not known. A rule about folders then hides the session, and a word in the name of the folder hides nothing.
- When a damaged record has a folder that is not text, and the conversation also has a folder that can be read, most readers judge it by the readable one alone, also in strict mode.
- It cannot know that a damaged line said which other conversation started this one. That other conversation stays visible.
- A conversation that a hidden one only mentions stays visible. So does text that somebody copied from a hidden conversation, unless it contains one of the words.
- What belongs together is decided at the start of a request. Before `serve` returns a conversation, it checks everything that belongs to it. For each database, the check and the reading of the text are one step. At the end of the request, `serve` reads the text of each conversation in the answer once more. After that, it reads everything that decides about it. A message that arrives in between is not in the answer, and the next request finds it. On a large store this can take a while. A word that arrives later counts from the next request on. When a thread of T3 Code runs a conversation for the first time during the request, `serve` leaves that conversation out of this one answer. The thread can be missing from this answer too, although the caller may see it. The next answer has it. Some changes during a request can be missed for that one answer: a new subagent or fork, also when it is a thread of T3 Code and also with `--hide-parents`, a record that changes twice, and a word that moves from one store to another. An exclusion list looks up where a folder leads and which git remotes it has once per request, so a change of these during a request counts from the next one on. Which project a deleted worktree of T3 Code belongs to is also looked up once per request.
- Only an exclusion list, `--strict`, `--only-login` or `--hide-parents` makes `serve` check once more everything that belongs to a conversation. With `--no-archive`, `--no-subagents`, `--no-hidden` or `--only-under` and none of these four, `serve` only asks T3 Code once more at the end. When a session file or a list with its folder changes during a request, the session is then judged by what was read first. The next request sees the change. When this one look fails, the answer warns that some data could not be read, and conversations that T3 Code runs can be missing from it. It leaves out each one that had a link from T3 Code at the start, each one with a link that could still be read, and each one that a damaged record can be about. With `--only-under` alone, only a link from the start counts. Ask again to get them. When the time limit passes during this look, `show` ends with an error. One case stays: a link that is new and could not be read, for example because the database was locked or its table of threads went away. That conversation can be shown in this one answer, although its thread is archived or a subagent, or another agent wrote a turn that then looks like a typed one. The next request follows the change. T3 Code can also mark a turn during the request as written by another agent. `search` can then leave out the whole conversation from this one answer, also when another turn matches, and does not say so. The next request has it. A caller who may see hidden text gets such a turn. In that one search, the turn can still have the role `user`. The next one says `system`. With an exclusion list, `--strict`, `--only-login`, `--hide-parents` or `--no-subagents`, the old conversation can be missing from one answer when T3 Code gives its thread a new session during the request. `search` does not say so. The next request judges the conversation again. With `--no-subagents`, the thread itself can be missing from that answer too. After that, the old session stays hidden when its own file says that another program started it.
- OpenCode and Goose can keep a conversation in a file and in a database. When the database has another name or place than usual, `--no-archive` can miss that the conversation was archived there, and show the older copy from the file. To avoid this, keep the usual name and place of the database, or leave the old files out with `exclude_files`. When `sessions.db` of Goose has the conversation, but no message of it, the same happens, and only `exclude_files` helps.
- It cannot check a conversation file that was deleted, or that was renamed or moved so that threadgrep does not find it. Another record of the same conversation, such as its thread in T3 Code, then stays visible, also in strict mode. A copy that moves during a request can be missed too: see [Several copies of a conversation](#several-copies-of-a-conversation).
- A Codex file can have another id inside than in its name, for example after somebody renamed or copied it. `serve` leaves such a file out when `--only-under`, `--no-archive` or `--no-subagents` is on. With `--only-under` or `--no-subagents`, it counts as [a copy](#several-copies-of-a-conversation) of both conversations, so the original is left out too. With an exclusion list, `--strict`, `--only-login` or `--hide-parents`, everything that names one of the two ids is left out. `--no-hidden` or `--only-source` alone does not do this, and `--no-hidden` can then show a turn that an agent wrote. A file whose name holds no full id is not covered. To get the original back, give the odd file a name with the id that is inside it, or move it out of the folders that threadgrep reads. To avoid all this, keep the names that Codex gives its files.
- Someone with two copies of an answer, from before and after a change, can see that something changed. The size of an answer and [the time that it takes](#what-the-caller-learns) can also show this.

## Rules that come with a request

A computer that keeps old conversations for others may not be the right place for a list of private names. The caller can send such a list with each request instead. Two things are needed:

1. The forced command on the serving side has `--allow-caller-rules`. Without it, a request with rules is refused.
2. The config of the caller names the list for that host:

   ```toml
   [[hosts]]
   name = "archive"
   rules = "~/.config/threadgrep/exclude.toml"
   ```

The list has the format of the [exclusion list](#exclusion-list). It goes over standard input, inside the request.

- It is added to the rules of the serving side. A conversation is hidden when either of them hides it. Nothing in it can loosen a rule there.
- threadgrep does not write it to a file, an argument, a variable or a log. An error names the place of a mistake, such as `rules: terms section 1`, and never quotes the list. This also holds for the [cache](#a-faster-answer) and [the index](search-index.md). The caller shows an error as the other computer sends it, so send the list only to a computer that you trust.
- If the list is empty or has a mistake, the answer is an error without results. If the caller cannot read its own file, it does not ask that host and says so.
- `~` in the list is the home folder on the serving side.
- Such a request cannot also name archive folders.
- The list counts for the answer of that host. It does not change what a search shows of the caller's own computer.

**Allow this only for a caller that you trust with more than the results.** A conversation disappears when a word of the caller's list is in it, also when that word is in tool text or in a message that the caller may not see. By trying words one at a time, a caller can find out which words are there.

## A faster answer

**In 0.2.0, leave `cache` off if you use restrictions.** That version can remember wrong facts when a folder that holds transcripts is renamed and gets its old name back while `serve` reads it. A conversation that your rules should hide can then be shown until its transcript changes. Later versions do not have this fault, and they do not use what 0.2.0 remembered.

To turn the cache off in 0.2.0, remove `cache` from `[serve]`, also in a file that the command names with `--config`. If the command in `authorized_keys` has `--set serve.cache=FOLDER`, remove that too. Then delete `facts.json` in the cache folder. `serve` is slower without it.

`serve` must know which subagents and forks belong to which conversation, so it reads all transcripts for each request. With many gigabytes that takes most of the time. If you set `cache` in the `[serve]` section to a folder, `serve` keeps a file there and reads only the transcripts of Claude Code and Codex that are new or changed.

- For each transcript, the file holds its path, the id, the folders, the logins and the ids of the conversations that it belongs to. It holds no title, no message, no rule and no decision about what may be shown.
- An entry counts only while the file is the same: its device, inode, size, and the times of its last change, to the nanosecond. A transcript that changed in the last two seconds is not remembered. Another version of threadgrep starts again.
- The rules are applied anew for each request. Before a conversation is returned, everything that belongs to it is read from the real files.
- `serve` makes the folder and the file so that only your account can open them. If another account owns them or can read them, or if the file is damaged, the cache is not used. For a folder that you make yourself, run `chmod 700` on it, and keep nothing else there: a `facts.json` in it is replaced.
- On macOS, threadgrep does not look at access lists. Do not put the folder below one that gives its access on to new files. `ls -le` shows such an entry as `file_inherit`.
- A request that is stopped while it writes can leave a file `facts.json.part-` with a number. A later request removes it after an hour.
- The cache is not used with `totals = true`, because the totals need every message.

Rules cost time. They are checked on every copy of a conversation, and once more just before the answer. In tests with invented data, a search in version 0.3.0 did about a fifth to a half more work with an exclusion list than in 0.2.0. With `--only-under` or `--no-subagents`, it took up to about twice the time. Without rules, the time is about the same.

[The search index](search-index.md) helps with the rest, also with `totals = true`. Set `index` in the `[serve]` section to a folder. It remembers which lines of a transcript a search needs, but not what is in them. The last check before a conversation is returned never uses it.

## How the folder rule decides

A conversation records the folders that it ran in. threadgrep follows symlinks and `..` in each of them, and then compares. The conversation is allowed only when all its folders are inside an allowed folder.

- A conversation without a recorded folder, or with a relative one, is left out.
- A folder that no longer exists is compared as it is written. threadgrep cannot know whether it was a symlink.
- A damaged line cannot be read, so a folder that only this line names is not checked. With an exclusion list or in strict mode, the whole conversation is hidden instead.
- A git worktree outside the allowed folder is outside, even when its repository is inside.
- A subagent is judged by its own folders, and with some rules also by [the conversation that started it](#what-belongs-together).
- With `--no-subagents`, a session that another program started counts as a run without a person, unless a thread of T3 Code names it. threadgrep recognizes such runs of Claude Code, Codex and T3 Code. For other tools, it knows only the subagents that they record.
- When several threads of T3 Code ran the same session, `--no-archive` and `--no-subagents` alone go by the last one that T3 Code linked and did not delete. When that thread is allowed, the session is shown, also when an earlier one is archived or a subagent. With an exclusion list, `--strict`, `--only-login` or `--hide-parents`, one such thread is enough to hide it.

## What this does not protect

- The rule is about where a conversation ran. An agent that worked in an allowed folder can have read files elsewhere, and the conversation then contains their text.
- The caller can see everything that the rules allow, passwords in those conversations included.
- A caller can keep the computer busy for `max_seconds` per request, and can send many requests.
- With an exclusion list, `serve` also looks for hidden text in the long rows of a database, such as the output of tools. One such row needs about three times its size in memory, and `serve` can hold several of them at once. In a test with 40 rows of 64 MiB, one request needed about 520 MB. The size of a row has no limit. Each request is its own process, so several requests at the same time add up.
- While threadgrep reads a database, the tool that writes to it cannot empty its write-ahead log, so that file can grow. A request to `serve` stops after about `max_seconds`, so a higher value makes this time longer. A long search on your own computer does the same. `timeout_seconds` in `[search]` limits that one, and it has no limit by default.
- A copy of a conversation in a folder that the config leaves out is not known, so it hides nothing. That is a source with `enabled = false`, or a folder that is in neither `roots` nor `[[archives]]`.
- The files that hold the conversations belong to the user who runs `serve`. Whoever can change those files can also change the folders that they record.
- With `--no-hidden`, only the record of T3 Code tells that T3 Code or another agent wrote a turn. Later answers can show the text of the turn from the session file of the tool when the thread was deleted, when T3 Code no longer has that record, or when the database with the record is missing or damaged.

## The other direction

A host that you search is not trusted either:

- threadgrep removes control characters and escape sequences from everything that it receives. In `ref` and `also`, U+FFFD (`�`) takes their place, and a `resume` command with an unprintable character is dropped so that it cannot point at another conversation or folder. A remote message reference containing U+FFFD has no printed `show` command because the original character is unknown.
- It limits the size of an answer and the time to wait.
- In a command from a host, it keeps only the variables that say where a tool stores its data, such as `CODEX_HOME`. A variable such as `PATH` or `LD_PRELOAD` is dropped.
- It quotes every value in the commands that it prints. Read a printed command before you run it, because a host decides what is in it.
- It drops a link from a host unless it starts with `http:` or `https:`, or has the form that this computer uses for that tool.

## Queries in the config

A [custom source](custom-sources.md) can contain an SQL query. The query comes from your own config, never from a request. SQLite opens the database for reading only, and refuses every statement except one `select`. It cannot attach another database or load an extension.

## Report a problem

Use a [private security advisory](https://github.com/GeiserX/threadgrep/security/advisories/new). Do not put real conversations in a report.
