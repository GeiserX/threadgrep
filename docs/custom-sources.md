# Add a tool with config only

If a tool keeps its conversations as JSON lines or in a SQLite database, you can describe it in [your config](configuration.md). It then works like a built-in source, with its own name in results, filters and references.

After each change, run `threadgrep config check`. Then run `threadgrep sources`, which shows how many conversations and messages were found.

## JSON lines

Say that a tool writes one file per chat, with lines like this one:

```json
{"kind": "message", "chat": {"dir": "/home/me/projects/shop"}, "at": "2030-01-02T10:00:00Z", "who": "human", "body": [{"text": "Why is the cart empty?"}]}
```

Save the line as `~/.notes/chats/first.jsonl`. Create the folder first and use a new file. Add this section to your config.

```toml
[custom.notes]
kind = "jsonl"
name = "Notes"
roots = ["~/.notes/chats"]
only = { "kind" = ["message"] }
fields = { folder = "chat.dir", time = "at", role = "who", text = "body[].text" }
resume = "notes open {id}"
```

Run `threadgrep --source notes "cart empty"`, then `threadgrep show 'notes:first@1'`. Replace `notes` with your own source name when you adapt the example. Use lowercase letters, digits and hyphens. Remove `resume` if your tool has no command to reopen a chat.

- A field is a path into the line. `a.b` goes into an object, and `a[].b` takes `b` from each item of a list and joins the texts.
- `text` and `role` are required. `id`, `title`, `folder` and `time` are optional.
- Without `id`, each file is one conversation, and its name is the path below the root without the ending.
- With `id`, a compressed file beside the plain one adds only the conversations that the plain file does not have. When both are compressed, the newer file counts.
- `time` can be an ISO 8601 text, or a number of seconds, milliseconds, microseconds or nanoseconds since 1970.
- `only` reads just the lines whose field has one of the listed values.
- `files` selects the files below each root. The default is every `.jsonl`, `.jsonl.zst` and `.jsonl.gz` file.

## SQLite

Write one `select` that returns a row for each message, in the order of the conversation:

```toml
[custom.chatdb]
kind = "sqlite"
roots = ["~/.chatdb/chat.db"]
query = """
select c.id, c.title, c.folder, m.created_at as time, m.role, m.text, m.id as key
from messages m join chats c on c.id = m.chat_id
order by m.created_at
"""
```

The names of the columns matter. `id`, `role` and `text` are required. `title`, `folder`, `time` and `key` are optional. `key` names the message in references. Without it, threadgrep uses the number of the row, which can change when older messages are deleted.

SQLite runs the query on a connection that can only read. A query that tries to write, to attach another database or to run a second statement is refused.

When a root is a folder, every `.db`, `.sqlite` and `.sqlite3` file below it is read. `files` selects others.

## Roles

These names mean you: `user`, `human`. These mean the agent: `assistant`, `agent`, `ai`, `model`. Messages with any other role are hidden text, which `--include-hidden` searches. Each list replaces the defaults for that role. Keep every name your tool uses.

```toml
roles = { user = ["me"], assistant = ["bot"] }
```

## Links and commands

`link` and `resume` are templates. They can use `{id}`, `{source}`, `{folder}`, `{title}` and `{root}`. In `resume`, write the command as you would type it. A value that is filled in always stays one word, whatever it contains. When a value at the start of a word begins with `-`, the conversation gets no command, because the tool could take the word for an option. `--go={id}` has no such limit.

## On another computer

Configure the source where the files live. Search with `threadgrep --host desktop "cart empty"`. `--source notes` works too: each computer checks the name against its own config, and the end of the results names a computer that does not know it.

## When this is not enough

One conversation per JSON file, binary formats, or a folder name that is stored in another file need [an adapter](adding-a-source.md).
