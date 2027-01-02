# Changelog

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Security

- A conversation that a search leaves out by name or by folder is now left out as a whole. Before, `exclude_conversations` with the name of a Claude Code or Codex session still found its thread in T3 Code, and both settings could find what a subagent of a subagent did. `exclude_folders` also counts for the worktrees that T3 Code made for a project in such a folder, and for other copies of a conversation.
- A compressed file in a format from before zstd 0.8 is no longer unpacked. That needed old C code that is not made for files from elsewhere.
- An exclusion list finds a word, a title and a folder name also when terminal colours or links are stored inside it. The answer leaves these codes out, so a caller could read the name that the list should hide.
- An exclusion list takes `ς` and `σ`, `ß` and `ss`, `ı` and `i`, `œ` and `oe`, and `æ` and `ae` for the same letters, so a name in capitals is found too. White letters on black circles or squares and blank letters no longer hide a name from a rule. A pattern ignores marks of the writing direction and other signs without a width. With `whole_words = true`, a word is also found right before a sign such as `™` or `²` and inside Japanese or Chinese text.
- An exclusion list resolves more escapes: bytes as git, Python and shells write them (`\303\272`, `\xc3\xba`), a single byte in a link (`%FA`), `\u{fa}`, `\U000000fa` and `&#154;`. Before, a file name that git had quoted did not match.
- `except_folders` no longer counts for a folder that a link or `..` leads out of the exception.
- `--no-archive` also leaves out the archived sessions of Codex and Qwen Code when their archive folder, or a file in it, is a link.
- An exclusion list also finds a word in the folder of a Claude Code session when the transcript is a link, lies in an archive or belongs to another project folder.
- The names of sessions in the lists of Codex, Continue and Cline also count for a file that was moved to an archive or to another root. Before, such a session was shown although its name was on the list.
- A `roots` rule also counts for a link between two other links on the way to a file.
- With `--no-subagents`, the title and the folder of a Claude Code session no longer come from a subagent that is stored in the same file.
- A subagent in the folder of a hidden session of Claude Code, Qwen Code or Gemini CLI is hidden too when its records name another session.
- A rule with `hide = "messages"` also hides a message of Gemini CLI, Continue, Cline, Kimi CLI and OpenCode when the word is in a tool result or an attachment in the same record. A title that is the start of a hidden message is no longer shown.
- An exclusion list also counts for earlier titles and texts in the log of changes of OpenCode, and for the thread of a Goose session with its other sessions.
- A conversation whose id begins with `-` has no command to continue it. The id could be read as an option of the tool, such as one that skips questions. In a `resume` template of your own, this holds for every word that begins with a placeholder.
- A character that threadgrep takes out of a conversation's name becomes U+FFFD (`�`), and a command to read or continue a conversation is omitted when any of its words or its folder would need replacement. Until now, removing or replacing characters could point a command at another conversation or folder.
- A printed command quotes a word that begins with `=`, which zsh replaces by the path of a program. A folder that begins with `-` gets `./` in front, so that `cd` does not take it for an option.
- `--json` writes control characters and marks that reorder text as `\u` escapes, so that a terminal does not obey them. A program reads the same values as before.
- Errors and the output of `index` and `config` no longer have escape sequences from an argument or a config value. `name` and the names of hosts cannot have control characters or marks that reorder text.
- A config file, a settings file of Claude Code, the installation id of T3 Code and the list of projects of Crush are read up to 4 MB, and a name in a packed conversation up to 4096 bytes. Before, a link to a file without an end or a small compressed list could use up the memory. A pipe in the place of one of the files of a tool, or beside a database, no longer holds up a search.
- An exclusion list needs much less memory for a long text that begins with many levels of escapes: 113 MB in place of 1204 MB for a text of 12 MB in a test. The same goes for an answer of another computer with many small values: 29 MB in place of 1001 MB for 10 MB.
- `exclude_folders` and `--exclude-folder` also leave out a folder that a conversation recorded through a link, or the other way around. Before, such a conversation was found.
- Check existing [search filters](docs/configuration.md#leave-conversations-out-of-searches) with `threadgrep config check`. Empty entries and spaces around an entry now cause an error. Use full paths in place of `~user`, `.` or `..` path components. The setting `exclude_conversations` rejects message references such as `claude:s1@3`. This also affects literal ids that end in `@` and a number.
- `serve` removes the files that stopped requests left in the folder of `serve.cache`. In this folder, old files named `facts.` and a number are from earlier versions, and you can delete them.

### Changed

- A search needs less processor time: about 20 to 35 % less with `--subagents`, with or without `--include-hidden`, on two histories of 10 and 13 GB. The answers are the same. [A search index](https://github.com/GeiserX/threadgrep/blob/main/docs/search-index.md) still helps a repeated search with `--subagents` more. A search with `--include-hidden` does not use it.

### Fixed

- Greek text now matches regardless of letter case when a word ends in final sigma (`ς`). Before, an uppercase query missed lowercase words ending in `ς`, and the other way around.
- Transcript files that begin with a UTF-8 byte order mark are now read normally. Before, JSON transcripts were skipped, JSON lines transcripts lost their first line, and Aider histories lost their first session's date.
- Packed `.tar.gz` archives with non-file entries that carry data (such as GNU dump directories or Solaris extended headers) no longer fail with a checksum error and skip the transcripts that follow.
- `threadgrep show` and `threadgrep resume` now open Gemini CLI and Qwen Code checkpoints whose names contain `@`. Before, a search printed a reference that `show` could not find.
- OpenCode SQLite sessions whose `time_created` column is empty or stored in Unix seconds are no longer skipped by `--since`, and messages with an empty column fall back to the timestamp inside their JSON record.
- With `--since`, a weak match in a recent subagent still loads its older parent conversation when the parent is not excluded. Before, the date cutoff left out the parent file before promotion.
- Crush reads `projects.json` when it begins with a UTF-8 byte order mark or contains an unpaired UTF-16 surrogate escape. Before, all registered projects were missed.
- Kimi CLI metadata files (`state.json`, `metadata.json`, `kimi.json`) with a UTF-8 byte order mark or an unpaired UTF-16 surrogate escape no longer lose their title, folder or archived state.
- Gemini CLI and Qwen Code no longer show stale messages from a compressed `logs.json` copy when the plain `logs.json` beside it has a UTF-8 byte order mark or an unpaired UTF-16 surrogate escape.
- Compressed Aider history files (`.aider.chat.history.md.gz` and `.zst`) in a configured project folder now keep their project folder so `--folder` finds them.
- Loose name matching and excerpt placement no longer skip a valid whole match that overlaps an earlier rejected one (such as `foo/foo` in `xfoo/foo/foo`).
- Coloured excerpts now highlight overlapping whole-word matches and keep trailing combining marks inside the highlight instead of placing the reset sequence before them.

## [0.3.0] - 2026-12-31

### Update if you use `serve` with restrictions

In 0.2.0, `threadgrep serve` can return a conversation that your rules should hide. This happens only in certain cases, such as a conversation that is stored twice, or a damaged row in a database. "Leaks of `serve` in 0.2.0" below lists the cases that this version closes.

- Install this version on every computer that answers with `serve`.
- Until then, [switch `serve.cache` off](https://github.com/GeiserX/threadgrep/blob/v0.3.0/docs/security.md#a-faster-answer) if you use restrictions.
- Some limits stay open. "Known limits" below and [docs/security.md](https://github.com/GeiserX/threadgrep/blob/v0.3.0/docs/security.md#what-the-list-cannot-do) name them.

If you only search on your own computer, or let nobody else use `serve`, these cases do not affect you.

### What is new for a search

- When a search finds little, it looks again with looser rules and marks what it finds as `(weak match)`. A search for something that does not exist can now show such results. `loose.below = 0` switches this off.
- `threadgrep recent` lists your newest conversations, and `threadgrep resume` continues one.
- Profiles and saved searches keep settings that you use often.
- An index on disk, off by default, makes repeated searches of a large history faster.

### Added

- A second, looser search when the first one finds little. It accepts other words for the same thing in English and Spanish, other forms of a word, more misspellings, parts of long words and of names such as `refreshLeader`, the name of the project folder, file names and commands in tool calls, and what subagents said. It adds up to 5 results after the normal ones and marks them: `(weak match)` in the text, `"weak": true` in JSON. An exact name, such as a file or an error code, stands first among them. It does not change the normal results. [`[loose]`](https://github.com/GeiserX/threadgrep/blob/v0.3.0/docs/configuration.md#the-second-looser-search) has the settings, `loose.min_score` leaves out the weakest, and `loose.below = 0` switches it off.
- `threadgrep serve` returns weak results in a list of their own, `search.weak`. An older version ignores it and shows what it showed before. The rules of `serve` hold in both searches, which share one reading and one check of each conversation.
- `coverage.weak` in JSON says what only the second search could not finish or read. The normal results are whole then.
- A search names the words that no searched message has, when it found others of the request. With few results, it also says how many linked subagent files it left out. JSON has both in `coverage.hints`. A computer with restrictions says neither. Thanks to [@HALCONDEORO](https://github.com/HALCONDEORO) ([#45](https://github.com/GeiserX/threadgrep/pull/45)).
- `parent_mark` in JSON tells two subagents apart that have the same name, the same first words and the same time.
- A hit from a subagent of the conversation has `"subagent": true` in JSON.
- Named profiles (`fast`, `balanced`, `thorough`, plus custom `[profiles.<name>]` with `extends`, `--profile` and `THREADGREP_PROFILE`). `threadgrep serve` never uses profiles, and any `[serve]` key inside a profile is refused.
- `threadgrep config init`, `threadgrep config list [FILTER]`, `threadgrep config completions <bash|zsh|fish>`, and nearest-name suggestions for mistyped settings.
- `search.since` and `search.until` in config (accepting ISO dates and plain relative dates such as `yesterday`, `today`, `7d`, `3 days ago`), `[searches.<name>]` saved searches (`--saved`), `output.sort` (`--sort score|date|oldest`), `output.group` (`--group`), `output.format = "compact"`, `output.template`, and `output.columns`.
- `threadgrep recent` to browse recent conversations without a query, `threadgrep resume REF [--print]`, bare/prefix id resolution in `show` and `resume`, excerpt match highlighting following `--color`, no-match filter diagnostics, mistyped-command hints, and a read-only Claude Code `cleanupPeriodDays` hint in `threadgrep sources`.
- [A search index](https://github.com/GeiserX/threadgrep/blob/v0.3.0/docs/search-index.md), off by default. It makes repeated searches of large histories faster and holds no text. `index.folder` switches it on for your own searches and `serve.index` for `serve`. `threadgrep index` builds it, shows its state or deletes it.
- The evaluation has a harder exam, `--hard`, with questions in other words and other languages.

### Changed

- Results with the same shown score now come in a fixed order: the newest first. Before, a difference in the third decimal decided, which looked like no order at all.
- A text in the results always contains a searched word. A conversation that only its title matched has an empty text, and `more` counts only messages that have a word themselves.
- With several wordings, one of a common word counts less, because it is found whole in many conversations and hid better results. A single rare word or name still counts in full. Nothing changes with one wording or with [wordings of about the same content](https://github.com/GeiserX/threadgrep/blob/v0.3.0/docs/configuration.md#several-wordings).
- The same wording given several times is searched once. Many repetitions ended with an error before.
- With `--only-under` alone, `serve` no longer tells the caller how many conversations are outside the folder or have no known folder. Both numbers are 0. To send them again, set `totals = true` in the `[serve]` section of the computer that answers.
- With an exclusion list, `serve` checks one long transcript with several threads. Until now, one thread did all of it while the others waited. If such a transcript has a text with too many levels of escapes, it is read a second time. The conversation is hidden if one of its files changes until then, or changed less than 2 seconds before.
- A request to `serve` with rules takes longer than in 0.2.0. The rules are now checked on every copy of a conversation, and once more just before the answer. In tests with invented data, a search did about a fifth to a half more work with an exclusion list. With `--only-under` or `--no-subagents`, it took up to about twice the time. A search without rules takes about the same time as before.
- `threadgrep recent` and `threadgrep resume` are now subcommands; to search for the literal word `recent` or `resume`, use `threadgrep search recent` or `threadgrep search resume`.
- `--color` before and after the command is an error now, as it is for `--config`. Until now, the first one was ignored. The same goes for the new `--profile` and `--format`.
- When a search finds no match (and no host withholds totals under `serve`), text output now explains which active filters excluded results and suggests helpful flags such as `--include-hidden` and `--subagents`.

### Fixed

- A reference to a subagent could open another subagent with the same name, the same first words and the same time.
- Kimi Code: a message was left out when an earlier one of the other speaker, or a hidden text, was the same. It is now a hit of its own, so such a conversation can have more messages and another score.
- Results that are equal in score, time and id are always in the same order. Until now, it could change from one search to the next.
- `serve` ends with an error when reading its config takes longer than 30 seconds. Until now, it could wait forever.
- When a thread is in two databases of T3 Code, its title, its folder and its mark as a subagent no longer depend on which database is larger. `show` takes them from the same database as a search.
- The cache of `serve` has a checksum for each transcript. Until now, one damaged byte could go unnoticed.
- When few files may be open, threadgrep uses fewer threads. A request to `serve` that still runs out of open files ends with an error. Until now, it left out conversations without a warning.
- With an exclusion list, a conversation was missing without a warning when another program locked its database for longer than 5 seconds while `serve` checked it. Now `serve` tries it once more, and when a database still cannot be read, the answer says so, whatever matches. It can still happen without a warning when the lock begins late in the request: see [docs/security.md](https://github.com/GeiserX/threadgrep/blob/v0.3.0/docs/security.md#when-something-cannot-be-read). `show` ends with an error when the time limit passes, and no longer says that there is no such conversation.
- When the database of OpenCode was a link, `show` said that two conversations have the same name although there was only one.
- `threadgrep sources` did not name a folder in the place of a database, or links of T3 Code that cannot be read, although the warning of `serve` says that it does.
- With restrictions, sessions of OpenCode were left out when a broken database of another tool was in the same folder.
- With restrictions, a thread of Zed could be left out of one answer while another program changed the link to the sidebar database.

#### Leaks of `serve` in 0.2.0

In 0.2.0, a caller could get or notice something that your rules hide in these cases. This version closes them. Where a part stays open, "Known limits" below says so.

- With `serve.cache`, `serve` could remember the folder and the origin of a session from another file. That happened when a folder on the way to a transcript was renamed and got its old name back while `serve` read it. `serve` could then show a conversation that the exclusion list hides because of its fork. Now the cache remembers only what was read from the file that is there, and it is made again after the update.
- A session that is hidden only because of its thread in T3 Code was returned when there was a folder or a broken link in the place of the T3 Code database. With `--no-archive`, `--no-subagents`, `--no-hidden` or `--only-under` alone, this also happened when `serve` could not read the database. Now the session is left out, and with an exclusion list the request ends with an error.
- With `--no-archive`, the older file copy of an archived conversation of OpenCode or Goose was returned when the database had tables that threadgrep does not know. Now it is left out.
- With `--no-archive`, an archived conversation was returned when the folder `threads` of Zed or `storage` of OpenCode, or a session file of Goose, was itself a link. An exclusion list also missed a word that only the sidebar database of Zed has.
- With `--only-under` or `--no-subagents`, a conversation that is stored twice was returned when only one of the copies was allowed. Now every copy that threadgrep knows must pass the rules. This includes a copy that the search leaves out, a thread that T3 Code deleted, and the older one that OpenCode, Goose or Cline leaves beside a new one. A copy that is a file without any readable message hides the conversation too, when its path says whose copy it is.
- A conversation that is hidden only because of a row in the T3 Code database could be returned when that row was damaged. This was so with `--no-archive`, `--no-subagents` and `--no-hidden`, and for the parent of a subagent with an exclusion list or `--hide-parents`. Now `serve` hides every conversation that the row can be about, and normally warns. `threadgrep sources` names the row. Most rows whose JSON has another shape than T3 Code writes count as damaged too.
- With an exclusion list, `--only-login`, `--strict` or `--hide-parents`, a conversation could be returned when another copy of it does not pass and has other capitals in its name. Now capitals make no difference there.
- With the rule `titles`, a session of OpenCode could be returned when only its row from version 2 had the hidden title and its messages were in files. Now both titles count.
- A conversation that is hidden only because of its thread in T3 Code could be shown, without a warning, when the database has threads but no table of links that threadgrep knows. This was so with `--no-archive`, `--no-subagents`, `--no-hidden` and an exclusion list. No version of T3 Code stores its data like that until now, but a later one can. Now `serve` leaves out the threads of T3 Code and all sessions of Claude Code, Codex, Gemini CLI and OpenCode. The answer says why, and that updating threadgrep helps.
- With an exclusion list, `--strict`, `--only-login` or `--hide-parents`, `serve` could return a new message although something that hides the conversation was written just before it, during the same request. Now `serve` checks once more, after it has read the new message.
- A Codex file can have another id inside than the full id in its name. Such a copy did not count for the conversation that it belongs to. Now `serve` leaves the file out when `--only-under`, `--no-archive`, `--no-subagents`, `--only-login`, `--hide-parents`, `--strict` or an exclusion list is on. With `--only-under`, `--no-subagents`, `--only-login`, `--hide-parents`, `--strict` or an exclusion list, it also leaves out the conversation with the other id.
- With `--only-under`, `--no-subagents`, `--no-archive` or `--no-hidden`, a computer without any conversation store told so with the error `nothing_to_search`, and a computer that hides all of its conversations did not. Now both send the same empty answer, with a warning that there is no conversation or that the options leave all of them out.
- With one of these options, an answer named a tool although all of its conversations are hidden. Now such a tool is like one that is not there. When a database of T3 Code cannot be read, the conversations that are hidden for it are not counted any more. `totals = true` in the `[serve]` section keeps the numbers and the error of the entry before.

### Known limits

In these cases, `serve` can still return or tell something that your rules should hide:

- A copy of the conversation is packed, unpacked, moved or emptied during the request. That one answer can then have the conversation. So do not search while a job packs or moves conversations. See [Several copies of a conversation](https://github.com/GeiserX/threadgrep/blob/v0.3.0/docs/security.md#several-copies-of-a-conversation).
- Something that hides the conversation changes during the request. An example is a new fork with a word of the list, or a new subagent in a hidden folder with `--hide-parents`. Another one is a new folder for the project of a deleted worktree. That one answer can then have the conversation, with a new message too. [What the list cannot do](https://github.com/GeiserX/threadgrep/blob/v0.3.0/docs/security.md#what-the-list-cannot-do) names more such changes. The next request sees them.
- A copy has another file name, and only the id inside could show whose copy it is, but threadgrep cannot read that file. This is so for a custom source with `fields.id` and for a file of Pi with a name of your own. It is also so for Aider and for `logs.json` of Gemini CLI and Qwen Code. For a custom source without `fields.id`, a file with another name is always another conversation.
- The copy is a Codex file whose name has no full id, such as `rollout-copy.jsonl`, and you use `--only-under`.
- The copy is a compressed file of Cline in an archive folder. threadgrep does not read it, so it hides nothing.
- OpenCode or Goose has its database under another name or in another place than usual, or the database of Goose has no message of the conversation. With `--no-archive`, the older file copy of an archived conversation can then be shown.
- The database of T3 Code is moved or replaced, so that it is not there for a moment. A session that only its thread in T3 Code hides can then be shown. `--strict` refuses the request instead.
- T3 Code ran the session with a tool that threadgrep does not know there, such as Pi. A hidden thread does not hide the file of that session.
- A row in the database of T3 Code has a wrong value that looks right, or a later version of T3 Code writes its links to another place. See [When something cannot be read](https://github.com/GeiserX/threadgrep/blob/v0.3.0/docs/security.md#when-something-cannot-be-read).
- The time limit ends a search with `--only-under` or `--no-subagents`. The warning can then name Codex although all of its conversations are hidden.

[docs/security.md](https://github.com/GeiserX/threadgrep/blob/v0.3.0/docs/security.md#what-the-list-cannot-do) has the full list of limits.

In these cases, a conversation that the caller may see can be missing:

- A damaged row in the database of T3 Code names a tool that threadgrep does not know. With an exclusion list, `--strict`, `--only-login` or `--hide-parents`, its thread is then missing without a warning.
- With an exclusion list, `--strict`, `--only-login` or `--hide-parents`, a conversation can be missing from one answer, without a warning, when another program locks its database for some seconds late in the request. Asking again helps. See [When something cannot be read](https://github.com/GeiserX/threadgrep/blob/v0.3.0/docs/security.md#when-something-cannot-be-read).
- With `--no-archive`, `--no-subagents`, `--no-hidden` or `--only-under`, a conversation can be missing from one answer when T3 Code changes its records during the search. The answer does not always say so. Asking again helps. See [docs/security.md](https://github.com/GeiserX/threadgrep/blob/v0.3.0/docs/security.md#what-the-list-cannot-do).
- With an exclusion list, `--strict`, `--only-login`, `--hide-parents` or `--no-subagents`, a conversation can be missing from one answer, without a warning, when T3 Code gives its thread a new session during the search. The next search checks it again.

## [0.2.0] - 2026-12-28

### Update before you use `serve` with restrictions

In 0.1.0, `threadgrep serve` does not check everything that belongs to a conversation. It can return conversations or messages that your rules should hide.

- **Do not rely on an exclusion list in 0.1.0.** It is not a protection there.
- `--only-under` and `--no-hidden` also have gaps in 0.1.0.
- Install 0.2.0 on every computer that answers with `serve`. Until then, remove the `serve` line from `authorized_keys` if a caller must not see everything.
- Update the computer that asks, too. Version 0.1.0 shows zeros when a computer does not tell how much it searched.

If you only search on your own computer, or let nobody else use `serve`, the leaks do not affect you. "Leaks of `serve` in 0.1.0" below lists each case.

### Added

- `--source` can name a source that only another computer has. Each computer checks the name itself.
- `serve --strict` hides every conversation whose folder, origin or records are not fully known, and refuses to answer when a store is missing.
- `serve --only-login` allows some accounts only. `--login-of` names a file with the login of each conversation, and `serve.login_of` can also be a command.
- `serve --hide-parents` also hides a conversation when one of its subagents is hidden for its folder, its origin or its login.
- `serve --no-subagents` never answers about subagents and runs without a person.
- `patterns` in the exclusion list: regular expressions beside words.
- [Packed conversations](https://github.com/GeiserX/threadgrep/blob/v0.2.0/docs/archives.md#packed-conversations): an archive folder can hold a `.tar.gz` for each conversation of Claude Code, Codex and Pi, with the files beside its transcript.
- A transcript that somebody compressed with zstd or gzip is found in the folder of its tool, for every tool that writes `.jsonl` or `.json` files. Until now this worked only for Codex with zstd. The command that continues the conversation says how to unpack the file first. For OpenCode it says this only for the session file, and not for a compressed file with a message or a part. 0.1.0 does not know that, and shows the command alone when it asks a newer computer.
- A caller can send an exclusion list with one request, when `serve` runs with `--allow-caller-rules`. `rules` under `[[hosts]]` names the file. The list only hides more, and the serving side does not store it. See [the security page](https://github.com/GeiserX/threadgrep/blob/v0.2.0/docs/security.md#rules-that-come-with-a-request).
- `serve.cache` names a folder where `serve` remembers which transcripts belong together, so that it reads only new and changed ones. It is off by default.
- A deleted worktree of T3 Code can count as part of its project. It must have been in the worktree folder of T3 Code, and the records there must prove which project it was. `serve.worktrees` names further folders.

### Fixed

- With hiding rules, `serve` could miss a conversation when a rare word carried too little weight. It now checks misses against the visible messages when it runs short of hits.
- The exclusion list also looks at git remotes and at the title of a project in T3 Code. It checks every file in the folders of a conversation, such as the long tool results of Claude Code. The name of a file never decides that it goes unchecked.
- The `read:` line in the results keeps `--config` and `--include-hidden`, so that the command finds the same message.
- A link from another computer is dropped unless it has the whole form of a link that this computer uses. Until now only its first part was compared.
- `config check` no longer says that a folder pattern such as `~/profiles/*/claude` does not exist.
- A subagent of Claude Code or Qwen Code that names no session belongs to the session whose folder it is in.
- A broken link below the folder of a tool hides only the conversation that it belongs to. Until now it hid every conversation of that tool. A project folder of Claude Code that cannot be read no longer hides the sessions in other folders, and the answer says that something could not be read.
- A search no longer reads Codex runs without a person to their end, only to leave them out. A request to `serve` with rules is faster too, and more so with `serve.cache`.
- An exclusion list no longer reads the tool text of every conversation before each answer. `serve` ranks first and then checks only the conversations that it is about to return, with everything that belongs to them. In a large T3 Code database, a search with these rules can take longer than in 0.1.0, because everything is checked once more directly before it is shown.
- With `hidden_text = false`, a word that is only in tool text hides a conversation only from a caller who gets hidden messages.
- Settings of Pi and Qwen Code that cannot be read are reported. Comments in them are allowed, and a compressed copy counts too. The same goes for a compressed list of projects of Crush.
- A folder that is reached by a link and also in the usual way is read for both. Until now, some of its conversations could be missing. A circle of links no longer makes `serve` slow.
- `--include-hidden` finds a reminder that a tool put into a typed message. A typed message that begins with `<system-reminder>`, without the closing tag, is no longer hidden.
- A pipe with the name of a transcript is reported. Until now it was skipped without a word.
- A session of Cline that continues an old task shows the messages from before, also when the folder of that task is there but empty.
- A search in a large T3 Code database reads several threads at the same time.
- Checking a large family of conversations in a database reads upcoming rows ahead of the check, so the disk stays busy while the single check runs.
- A root such as `~//data`, or one that starts with a pattern, such as `chat-*`, is searched.
- `show` finds a session of Pi whose file name has another id than the session in it.
- An escape such as `\ud83d` that somebody typed in Aider is shown as it is.
- Messages of Goose from the same second are shown in the right order.
- A pipe with the name of a list, such as `session_index.jsonl` of Codex, no longer blocks a search.
- A pipe in place of a database no longer blocks a search.
- The excerpt of a long message shows the match when the word there is misspelled or crosses an inner border of the text. A hit always has an excerpt, also with `user_boost = 0.0`.
- `--since` and `--until` refuse an impossible time zone such as `+00:99`.
- A wording without a letter or digit is a usage error with `--host` too, and ends with 2. The time limit of a computer also holds when its connection stays open after the answer.
- `--since` finds a task of Cline whose first file is old and empty, when the file beside it has newer messages.
- The size limit for a thread of Zed also counts for a thread that is not compressed.

#### Leaks of `serve` in 0.1.0

Do not use `serve` of 0.1.0 with an exclusion list as a protection. It does not check the files beside a transcript, or older copies in another database or archive. Please update. In 0.1.0, a caller could get or notice something that the list hides in these cases:

- With `--set` before and after the command, as in `threadgrep --set A=1 serve --set B=2`, the first one was ignored without a warning, also when it was a restriction. Now every `--set` counts, with every command. With `--config` on both sides, the first file was ignored in the same way. That is an error now. Check the command in `authorized_keys` if it has one of these options before the word `serve`.
- When the database of the Zed sidebar was reached through a link, its newest entries were not read, so a hidden name or folder in them did not hide the thread. The same goes for the mark that a thread is archived. With a linked database of Goose, a session that was just imported and archived there came back from its older file, although `--no-archive` hides it.
- With `--no-archive`, an archived conversation of Zed, OpenCode or Goose was returned when the database that knows about the archive could not be read. Now it is left out, and the answer says that something could not be read.
- A conversation in an allowed folder was returned although it was a fork or a subagent of one that `--only-under` keeps from the caller. Now it is hidden with an exclusion list, `--strict`, `--only-login` or `--hide-parents`. With `--only-under` alone, each conversation still counts by itself.
- A name that was escaped four times or more, or with several kinds of escapes inside each other, was not seen. The same goes for a name with an HTML entity such as `&percnt;`, or with one that has no `;`.
- A word in a path of 200 characters or more without a dot, or in a database text with a zero byte, was not seen.
- A word in a transcript that somebody compressed in the folder of its tool was not seen, except in a `.zst` file of Codex. The thread in T3 Code that ran the session, and other conversations that belong to it, stayed visible.
- A word that was only in a compressed copy of a list or a small file of the tool was not seen. This was so for the names of Codex, the tasks or sessions of Cline and Continue, and the project folders of Kimi CLI, Gemini CLI and Qwen Code. An archived conversation of Kimi CLI stayed visible with `--no-archive` when that mark was only in a compressed file.
- A word, title or folder that was only in the common task list of Cline was not seen, when the task also had its own file `history_item.json`.
- A word that is only in an older copy of a conversation was not seen, when the tool keeps that copy beside a newer one. This was so for Goose, OpenCode, Gemini CLI and Qwen Code.
- When the settings file of Pi or Qwen Code was damaged or could not be read, a store that it names was not checked, and nothing said so. A word that was only in the copy there was not seen.
- When the list of projects of Crush gave the same data folder to two projects, neither of them was checked. A word in the folder of one of them was not seen.
- The list of projects of Crush can give the `.crush` folder of one project to another project. That other project was not checked, so a rule about its folder, or a word in it, did not hide the conversation.
- When the config and the list of projects of Crush gave the same data folder by two different paths, the project was not known. A word in its folder was not seen.
- When the list of projects of Crush was damaged, or had an entry for a data folder without its project, the folder was not known. A word in it was not seen.
- A session of Gemini CLI or Qwen Code can have the hash of another folder than its project. That folder was not checked, so a rule about it, or a word in it, did not hide the conversation.
- When nothing tells which folder such a hash is of, a rule about folders did not hide the session. The same goes for the typed messages in `logs.json` and for a saved chat (`checkpoint-*.json`), when the folder of their project has such a hash as its name. Now the folder counts as not known.
- Kimi CLI names the folder of a project by a hash. When its list of projects did not have that folder, a rule about folders judged only the further folders of the session. Now the folder counts as not known.
- A git worktree is a part of its repository. When the `.git` file of the worktree was empty, had no `gitdir:` line, was larger than 8 KB or not readable, a `roots` rule about the folder of the repository did not hide a store in the worktree. Now the store is hidden.
- The list of sessions of Continue can still have the folder that a session had before. A rule about that folder did not hide the session.
- A session of Continue, its entry in the list, or a task record of Cline can have a folder that is no text. It was read as an entry without a folder, so a rule about folders did not hide the conversation. Now the folder counts as not known.
- Two projects of Qwen Code can share one folder in its store. The folder of an old session was then not always known, and a word in it was not seen.
- When a link and the usual path both led to a folder, it was sometimes read in only one of the two ways. A word in a conversation that only the other way finds was not seen, so a copy of that conversation stayed visible.
- An older copy of a conversation of OpenCode 2 stayed visible after the conversation was archived or moved to another folder, although `--no-archive` or `--only-under` hides the newer copy.
- A session of OpenCode that was archived or moved to another folder came back from its older JSON files, although `--no-archive` or `--only-under` hides it, when the database did not have its messages.
- A subagent of OpenCode was returned to a caller who did not ask for subagents, when only the database knew that it is one, and its messages were only in the older JSON files.
- A second folder in one message of OpenCode was not checked, and neither was the folder of a message whose role threadgrep did not know.
- When the config leaves out the database of OpenCode, what it says about the folder and the archive mark of a session was not checked. The session came back from its older JSON files, although a rule about folders, `--no-archive` or `--only-under` hides it.
- What a list or a database says that many conversations share was not checked, except for a few fields. This was so for the lists of Cline, Codex and Continue, and for the sidebar of Zed. A title there was not checked either in Zed.
- A session of Cline that continues an old task was judged without the folder of that task.
- A subagent of Cline without the usual header counted as a conversation of its own, and stayed visible when its session was hidden.
- A word in a database text that is almost JSON was not seen, when an escape or a line break in the same text is not valid.
- An older title of a thread in T3 Code was not seen when the database stores the id of the thread as a number.
- A word, title or folder name with several marks on one letter, as in Hebrew and Arabic, was not found when the conversation stored those marks in another order. Some other scripts have this too. Ordinary accents on Latin letters are not affected.
- A fork or a subagent of a hidden conversation stayed visible when the two stored the id of that conversation with its accents or marks in different forms.
- A database row can store the id of its conversation with the accents or marks in another form. A word or an old title in such a row was not seen.
- A word in a T3 Code table with both a `thread_id` and a `stream_id` column was not seen when only `stream_id` named the conversation.
- A word in a field that threadgrep does not know, in a part of an OpenCode message, was not seen when only the message, and not the part itself, named the conversation.
- A word in a database table was not seen when SQLite generates the id column of that table, or when the name of the column has other capitals.
- While a program wrote to its database, one check could read two states of it. A word that moved from one table to another at that moment was not seen, and the conversation could be shown.
- While a program wrote to its database, a session that T3 Code runs could be shown with the old title of a thread that was hidden at that moment.
- While a program wrote to its database, a session could be shown although a thread of T3 Code that had just started to run it was hidden.
- The title of a T3 Code thread without messages could be shown for its session although a rule hides that title.
- While a program wrote to its database, a subagent could be shown although the conversation that started it was hidden at that moment.
- With `hide = "messages"`, a message stayed visible when the word was only in an attachment, a reminder, a linked pull request or a tool result that belongs to the message.
- A damaged record of a tool call in T3 Code was skipped, so a word in it did not hide the conversation.
- With `hide = "messages"`, the number of excluded conversations changed when a caller also asked for hidden text. So the caller could learn that a hidden text has the word.
- `show` with `--no-hidden` returned messages that another agent wrote in the name of the user through T3 Code.
- The number of conversations in other folders followed the date in a request, so a caller could learn when one of them changed.
- A caller could tell the name of a source that is switched off in the config from an unknown name.
- A caller could tell a computer with only hidden conversations from an empty one, because only the empty one answered "no conversation store found". Now both give the same answer.
- A caller could set a short time limit, and learn from the error how much hidden text there is. Now `serve` ignores that limit when it checks an exclusion list.
- The number of excluded conversations included tools that the caller may not search, and `show` read those tools before it refused.
- The totals could show over time that something hidden was added or changed. They are now withheld, see below.

The time that an answer takes can still differ. [docs/security.md](https://github.com/GeiserX/threadgrep/blob/v0.2.0/docs/security.md#what-the-caller-learns) says when.

### Changed

- When three search terms match together, words in other messages of the same conversation also count. Set `scoring.context_weight = 0` to score each message on its own.
- With an exclusion list, `--strict`, `--only-login` or `--hide-parents`, `serve` no longer tells how much it searched, how much it left out and whether something could not be read. Set `serve.totals = true` to tell it again. `--json` has `totals_withheld: true` for such a computer. Update the computer that asks too: 0.1.0 does not know this field and shows the zeros as real numbers.
- An empty search, an unknown computer and an unknown `THREADGREP_` variable now say what to do next. A mistyped source name also suggests your custom sources.
- `excluded` counts what a title, a folder, a store or a visible message hides. Conversations that only their tool text hides are not mentioned.

## [0.1.0] - 2026-12-25

The first release.

**The macOS program has no Apple signature.** macOS can refuse to open it when you download it with a browser. If you trust the download, remove the mark that the browser added, in the folder of the program:

```sh
xattr -d com.apple.quarantine threadgrep
```

You can also open System Settings > Privacy & Security and choose Open Anyway. A download with `curl` does not get this mark. `checksums.txt` has the SHA-256 of each archive.

### Added

- Search in the history of T3 Code, Claude Code, Codex and other tools by several wordings at once.
- Sources that are described in the config: JSON lines and SQLite.
- Archive folders, plain or compressed.
- `show`, `sources` and `config` commands, and `--json` output.
- Search on other computers over ssh, and `threadgrep serve` with restrictions for a forced command.
- An exclusion list for `serve`, which hides conversations or messages by folder, title, store and words.
- `*` and `?` in the folders of a source or an archive, so that one line covers many profiles.
- `--all-hosts`, which searches all computers although the config has `local = true`.
- `scoring.form_weight`: another form of a word counts a little less than the word itself.
- `limits.unpacked_mb`, `serve --home` and `serve --variable`.
- An evaluation of search quality and speed.
- A skill for AI agents.

### Fixed since the first commit

- A program that is built in the folder of the repository does not hold the path of your home folder.
- A source that you ask for and that is not on the computer is named. Warnings also come with "no conversation store found".
- A date filter does not skip a file because its modification time is old.
- Conversations with the same id get different references, and `show` opens each of them.
- A conversation is found by the title that is shown for it, also when another tool gave it.
- Damaged messages of T3 Code are counted.
- `serve` ignores all environment variables of the session. Before, a caller could name another config where the ssh server accepts variables.
- The exclusion list hides a conversation when a part of it could not be read, and the whole tool when nobody can say which conversation it was.
- The exclusion list looks at everything that a tool stored, at old titles, and at every link that leads to a file. It resolves HTML entities, other escapes and wide letters.
- A compressed file has a size limit, and the time limit counts while it is read.
- `show` takes about the same time for a hidden conversation as for one that does not exist.
- A link from another computer is dropped when it opens something else than a web page or the tool.
- The exclusion list also looks at deleted threads and at threads without a message. If it hides one, it hides the conversations that belong to it.
- The exclusion list hides a fork together with its origin, for the tools that record the origin. See [docs/security.md](https://github.com/GeiserX/threadgrep/blob/v0.1.0/docs/security.md#forks).
- The exclusion list resolves HTML numbers with many zeros and characters that JSON writes as two escapes.
- A command from another computer can set only the variables that say where a tool stores its data.
- `config check` refuses a custom SQL query with `load_extension` or `fts3_tokenizer` also when a table is missing.
- A custom SQL query cannot use the functions for `pragma` or load a tokenizer.
- Spanish wordings ignore "entre" and "sin".
- Archives of Continue, Gemini CLI and Cline can be compressed in more cases. See [docs/archives.md](https://github.com/GeiserX/threadgrep/blob/v0.1.0/docs/archives.md).
