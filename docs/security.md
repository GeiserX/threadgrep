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
| `--max-seconds N` | `max_seconds` | End every request after this time. The default is 50 |
| | `max_results` | Most conversations in one answer. The default is 100 |
| | `request_kb` | Largest request. The default is 64 KB |

## What the caller controls

The caller controls the bytes on standard input. threadgrep treats them as data: it never passes a wording to a shell, to SQL or to a pattern language.

- A request has no field for a restriction. An unknown field is refused.
- `serve` ignores the `THREADGREP_*` environment variables, because an ssh server can be set to accept variables from the caller. The variables that the tools use for their own folders, such as `CLAUDE_CONFIG_DIR`, still count. Do not let your ssh server accept those.
- A request for a source that is not allowed is refused. A filter for a folder that is not allowed finds nothing.
- `show` gives the same answer for a conversation that does not exist and for one that the caller may not see.
- Conversations that a rule leaves out are dropped before anything is counted, so scores do not depend on them. Two numbers are reported: how many conversations are in other folders, and how many have no known folder.
- When a restriction is set, warnings do not contain paths. The caller can see how many conversations and messages it may search in each tool that it asks for.
- The config of the serving side can name archive folders. A caller can name some only when `serve` runs with `--allow-caller-roots`, and that flag cannot be combined with a restriction.
- A request must arrive within 10 seconds.
- If the config is not valid, or if a folder in a rule does not exist, `serve` refuses every request. The answer does not say why, because the reason can quote the config. Run `threadgrep config check` on that computer to see it.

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
```

Name the file with `--exclude-file` in the forced command, or with `exclude_file` in the `[serve]` section. Then run `threadgrep config check --set serve.exclude_file='"~/.config/threadgrep/exclude.toml"'` to see whether it is valid.

- Matching ignores case, accents, spacing and punctuation. `Juniper Bay` also finds `juniper-bay`, `JUNIPERBAY` and `juniper_bay_api`. The same goes for titles and folder names.
- When two sections apply to a conversation, the stricter one counts.
- The list applies to every source, to subagents, to archives and to `show`. `show` answers for a hidden conversation as if it did not exist.
- If one record of a conversation is hidden, its copies in other tools, its subagents and the conversation that started it are hidden too.
- A word is also looked for in thinking, tool text and injected text, although the caller does not get them. This reads much more. `hidden_text = false` at the top of the file switches it off for speed.
- With a folder rule, a conversation without a known folder is hidden. A git worktree counts as part of its repository, as long as it still exists.
- The answer holds one number: how many conversations were left out, wholly or in part. It is the same for every request, so a caller cannot use it to test for a word. Subagents and copies are counted separately.

`serve` refuses every request, without a search, in these cases:

- The file is missing, cannot be read, has a mistake or has no rule.
- The time limit passes before all conversations are checked.
- A conversation database cannot be read, because a title in it could hide a conversation in another tool.

The list has limits:

- It compares letters. A nickname, a translation, a misspelling, or a letter from another alphabet that looks the same is not found. Neither is a word inside an image.
- It checks the text that threadgrep reads from each tool. A damaged line is skipped, and so is its content.
- A conversation that a hidden one only mentions stays visible.
- Someone with two copies of an answer, from before and after a change, can see that something changed. The time that an answer takes can also differ.

## How the folder rule decides

A conversation records the folders that it ran in. threadgrep follows symlinks and `..` in each of them, and then compares. The conversation is allowed only when all its folders are inside an allowed folder.

- A conversation without a recorded folder, or with a relative one, is left out and counted.
- A folder that no longer exists is compared as it is written. threadgrep cannot know whether it was a symlink.
- A damaged line cannot be read, so a folder that only this line names is not checked.
- A git worktree outside the allowed folder is outside, even when its repository is inside.
- A subagent is judged by its own folders.

## What this does not protect

- The rule is about where a conversation ran. An agent that worked in an allowed folder can have read files elsewhere, and the conversation then contains their text.
- The caller can see everything that the rules allow, passwords in those conversations included.
- A caller can keep the computer busy for `max_seconds` per request, and can send many requests.
- The files that hold the conversations belong to the user who runs `serve`. Whoever can change those files can also change the folders that they record.

## The other direction

A host that you search is not trusted either:

- threadgrep removes control characters and escape sequences from everything that it receives.
- It limits the size of an answer and the time to wait.
- It quotes every value in the commands that it prints. Read a printed command before you run it, because a host decides what is in it.

## Queries in the config

A [custom source](custom-sources.md) can contain an SQL query. The query comes from your own config, never from a request. SQLite opens the database for reading only, and refuses every statement except one `select`. It cannot attach another database or load an extension.

## Report a problem

Use a [private security advisory](https://github.com/GeiserX/threadgrep/security/advisories/new). Do not put real conversations in a report.
