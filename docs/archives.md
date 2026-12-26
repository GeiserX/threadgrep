# Archive folders

An `[[archives]]` section names a folder with old conversations that were moved away from their tool. This is what each tool allows:

| Source | Archive folder | Compressed | Packed | What the files need |
| --- | --- | --- | --- | --- |
| `claude` | Yes | Yes | Yes | Their name. A subagent also needs its folder `<session>/subagents/` |
| `codex` | Yes | Yes | Yes | Their name |
| `gemini` | Yes | Yes | No | Their name. A subagent also needs its folder `chats/<session>/` |
| `qwen` | Yes | Yes | No | Their name. A subagent also needs its folder |
| `pi` | Yes | Yes | Yes | Nothing |
| `aider` | Yes | Yes | No | The name `.aider.chat.history.md`, each in a folder of its own |
| `continue` | Yes | Yes | No | Their name. The messages have no date without `sessions.json` beside them |
| `kimi` | Yes | Yes | No | The folder of each session |
| `cline` | Yes | No | No | The folder of each task or session |
| `t3code`, `opencode`, `crush`, `goose`, `zed` | No | | No | They keep a database |
| Custom, `jsonl` | Yes | Yes | No | What its `files` say |
| Custom, `sqlite` | No | | No | It is a database |

"Compressed" means zstd (`.zst`) or gzip (`.gz`), one file at a time. "Packed" means a `.tar.gz` file that holds one conversation and the files beside it. A `.zip` file, or a `.tar.gz` with several conversations, is not read.

## Packed conversations

The 0.1.0 release skips packed files even when `config check` accepts this pattern. Use a [source build](getting-started.md#build) with packed archive support. Check for `{name}` in `threadgrep config example`.

Name the files with `{name}` in the place of the name that the transcript has, without `.jsonl`:

```toml
[[archives]]
path = "~/archive/packed"
source = "claude"
files = ["**/{name}.*.tar.gz"]
```

This finds `session-1.2030-01-02.tar.gz` and reads `session-1.jsonl` inside it. Start in the folder that holds the transcript. Choose a new archive name to avoid overwriting a file. If there is a `session-1` folder beside it, add `session-1` after the transcript on the tar command line.

```sh
mkdir -p ~/archive/packed
tar czf ~/archive/packed/session-1.2030-01-02.tar.gz session-1.jsonl
threadgrep sources
threadgrep --archived only "cart empty"
```

Put the transcript first. A search reads only up to that file and extracts nothing to disk. Use words from the transcript in your search.

- One conversation can have several files, each with a later state of it. Only one state counts. If the tool still has the conversation, that copy counts. Otherwise the state whose transcript was changed last counts, and an unpacked copy in an archive folder is one of the states.
- When a file is cut off or damaged, threadgrep reports it and leaves the conversation out. A search does not read what comes after the transcript, so it cannot see damage there. `threadgrep sources` reads each file to its end and compares the checksum.
- Subagents in the file are not searched.
- The [exclusion list](security.md#exclusion-list) and [strict mode](security.md#strict-mode) read the whole file and every older state, subagents included. If any of them is damaged or contains a hidden word, the conversation is hidden. An older state also hides it when its folder, its login or its origin breaks a rule. A subagent in the file does that only with `--hide-parents`.

For a tool that keeps a database, name the folder of the old copy as a further root instead:

```toml
[sources.opencode]
roots = ["~/archive/opencode"]
```

Its conversations then count as current ones, not as archived.
