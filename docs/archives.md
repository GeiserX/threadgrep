# Archive folders

An `[[archives]]` section names a folder with old conversations that were moved away from their tool. This is what each tool allows:

| Source | Archive folder | Compressed | What the files need |
| --- | --- | --- | --- |
| `claude` | Yes | Yes | Their name. A subagent also needs its folder `<session>/subagents/` |
| `codex` | Yes | Yes | Their name |
| `gemini` | Yes | Yes | Their name. A subagent also needs its folder `chats/<session>/` |
| `qwen` | Yes | Yes | Their name. A subagent also needs its folder |
| `pi` | Yes | Yes | Nothing |
| `aider` | Yes | Yes | The name `.aider.chat.history.md`, each in a folder of its own |
| `continue` | Yes | Yes | Their name. The messages have no date without `sessions.json` beside them |
| `kimi` | Yes | Yes | The folder of each session |
| `cline` | Yes | No | The folder of each task or session |
| `t3code`, `opencode`, `crush`, `goose`, `zed` | No | | They keep a database |
| Custom, `jsonl` | Yes | Yes | What its `files` say |
| Custom, `sqlite` | No | | It is a database |

"Compressed" means zstd (`.zst`) or gzip (`.gz`), one file at a time. A `.tar` or `.zip` file is not read.

For a tool that keeps a database, name the folder of the old copy as a further root instead:

```toml
[sources.opencode]
roots = ["~/archive/opencode"]
```

Its conversations then count as current ones, not as archived.
