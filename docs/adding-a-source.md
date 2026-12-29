# Write an adapter

An adapter is one file in `src/sources/`. It turns the data of one tool into conversations. The search, the filters, the folder rules and the output are the same for all tools.

If the tool keeps plain JSON lines or a simple SQLite database, [a config section](custom-sources.md) can be enough.

## Before you start

Ship an adapter only for a format that you can confirm in the published source code of the tool. Link the files that define it in the first comment of the module. If the format is not published, open an issue first.

## Steps

1. Copy the adapter that is closest to your tool. `src/sources/codex.rs` reads JSON lines. `src/sources/t3code.rs` reads SQLite.

2. Fill in the description of the source:

   | Method | Returns |
   | --- | --- |
   | `id` | The name in commands and references. It can never change later |
   | `label` | The name of the tool |
   | `default_roots` | The folders where the tool keeps its data on macOS and Linux, with its environment variables |
   | `files` | Patterns for the files below a root. `*` stays inside a folder name, and `**` crosses folders |
   | `archive_files` | Patterns for an archive folder, or `None` for a database |
   | `reads_compressed` | False when a compressed copy of a file must not be read in the folder of the tool. The default is true, and `files` then needs only the plain names |
   | `is_one_state` | False when one file can hold several conversations, or when `read` looks after a compressed copy itself |
   | `opens_compressed` | True when the tool itself continues from a file that is compressed like this |
   | `packs` | True when `read` opens nothing but the transcript with `records`. A `.tar.gz` of each conversation can then be read |
   | `id_in_name` | The id of the conversation, when the file name contains it |
   | `resume`, `link` | Templates, when the tool has a command or a link that opens a conversation |
   | `root_variable` | The environment variable that points the tool to another root |
   | `may_hold` | False when a file certainly does not hold a conversation. `show` then skips it. The default compares `id_in_name` |
   | `dated_by_file` | False when a message can be newer than its file, because its time is stored elsewhere. The default is true for files and false for a database |
   | `unreadable` | Data of this tool that is present and has a format that you cannot read, with the reason. `threadgrep sources` prints it |
   | `owners` | Every conversation, as `source:id`, that a file can belong to. `None` when its name does not tell |
   | `links`, `drives_others` | The conversations of other tools that this tool started. Only T3 Code has them |

3. Write `read`. It gets one file or database and passes each conversation to `sink`:

   ```rust
   let mut c = Conversation::new(ID, stem(&unit.path));
   records(ID, unit, ctx, |line_number, line| {
       let v: serde_json::Value = serde_json::from_str(line).ok()?;
       // add the folder, the title and the messages to c
       Some(())
   });
   sink(c);
   ```

   `records` reads plain and compressed files, skips lines that are too long, and counts the lines for which you return `None`. For a database, use `db::read` and check the tables with `db::has_columns` first.

4. Add the module and the adapter to `src/sources/mod.rs`, in the `mod` list and in `builtin()`. If the tool is in the list `NO_ADAPTER` there, remove it.

5. Add the tool to the table of [supported tools](usage.md#supported-tools), to the table of [archive folders](archives.md), and to `CHANGELOG.md`.

6. Run `cargo test`. Some tests go through all adapters and name what is missing in yours.

## Rules for `read`

- Text that a person typed has `Role::User`. Pass it through `injected::typed` first, because tools put their own notices into the user's turn. If your tool has wrappers that are not in `src/injected.rs`, add them there.
- What the agent said has `Role::Assistant`.
- Thinking, tool input and output, system prompts and summaries are hidden. Add them only when `ask.hidden` is set, with `.hidden()`.
- Leave the title empty when the tool has none.
- Record every working folder. The folder rule of `serve` needs all of them.
- Mark subagents and archived conversations, and set `parent` when the tool records it.
- Never fail silently. The next section has the ways to report a problem.
- Never panic. Use no `unwrap`, no indexing with a number from the file, and no recursion without a limit.
- Never write, and never create a file.

## What the exclusion list needs

The [exclusion list](security.md#exclusion-list) of `serve` hides conversations. It can only do that if your adapter tells it everything that is stored, and everything that could not be read.

- **Let it hear every record before you leave anything out.** `records` does this for text files. `records_of_many` is for a file with several conversations. For a database, call `db::listen` first with the columns that hold the id of a conversation. For anything else, call `ctx.hear` for the whole file or `ctx.hear_about` for one conversation. Both take a `Spot`, which says to which message a record belongs. `Spot::Whole` is always safe.
- **Let it hear shared files too.** A list of titles or a second database can say something about many conversations. For each entry or row about yours, pass on all of it, also the fields that you do not use. `Listing` does this for a list that is read once.
- **Honour `ask.id`.** The list reads each conversation that would be returned once more, by its id. With an index this must not read the whole database.
- **Report what was not read.** Choose the call by what can be missing:

  | Call | Use it when |
  | --- | --- |
  | `ctx.warn` | Something in this file was not read. The list hides every conversation that the file can belong to |
  | `ctx.lose` with `ctx.note` | You know the one conversation that misses something |
  | `ctx.lose_source` | It can belong to any conversation of a tool |
  | `ctx.note` alone | The problem hides no text, title or folder |

  When in doubt, use `ctx.warn`.
- **Read other files with the helpers.** `side_file` reads a file beside the conversation, and `names_in` lists a folder. Both report what they cannot read. If the files of a conversation are not in a folder with the name of its transcript, say in `beside` where they are. Everything there counts for the exclusion list. The test in `tests/beside.rs` fails for a new source until it names these folders.
- **Name the relatives.** Call `c.relate` with the id of every other conversation that this one was copied from or belongs to. Set `parent` for the one that started it. If the tool does not record the origin of a fork, say so in the [table of forks](security.md#forks).
- **Return what nobody sees.** Also return conversations that the tool deleted and those without a message, with `gone` set, unless `ctx.may_leave_out()` is true. A rule can hide them, and then it also hides their relatives and their other copies.
- **Let SQLite compare ids.** A database can store an id as a number or ignore capitals. Ask with `where id = ?1`, and do not compare the ids again in Rust. Read the id of an origin with `db::origin`, which hides the conversation when the origin cannot be compared.
- **Account for every file.** When rules are active, each file that your adapter lists must lead to a conversation, a warning or a reason. If nothing comes out of a file on purpose, call `ctx.leave_out` with the reason. If you say nothing, a test stops and names the tool and the file. A released build treats the file as one that cannot be read, so the rules hide what it can be about.
- **Pass on older copies.** A tool can leave an older copy of a conversation beside a newer one. Skip it only when `ctx.may_leave_out()` is true. Otherwise return it with `gone` set. Nobody sees it then, but a word in it still hides the conversation.
- **Set every title.** Use `retitle` when a later record changes the title, so that the old one still counts. If old titles take more reading, do it only when `ask.old_titles` is set.

## Tests

Put the tests in the module. `sources::testing` has the helpers. The minimum is:

- a conversation in each layout that the tool has used
- hidden text only when it is asked for
- the folder, and subagents and archived conversations if the tool has them
- an unknown database version, or damaged lines, that give a warning while the rest is read
- `survives_damage`, which feeds hundreds of damaged files to an adapter for text files

Invent the content of the fixtures. Never copy a real conversation, a real path or a real id into a test.

Before you trust a test, break the line that it covers and watch the test fail.
