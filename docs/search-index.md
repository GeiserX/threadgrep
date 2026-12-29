# The search index

threadgrep can keep a small index, so that a search does not read every transcript to its end again. It is off by default. The answers are the same with and without it.

## Switch it on

```toml
[index]
folder = "~/.cache/threadgrep/own"

# For `serve`, which never uses the index of your own searches.
[serve]
index = "~/.cache/threadgrep/serve"
```

The next search makes the index, and each search after it adds what is new or changed. No program runs in the background. These commands work on every index that the config names:

| Command | What it does |
| --- | --- |
| `threadgrep index build` | Reads all transcripts now, so that the next search is fast already |
| `threadgrep index state` | Says where the index is, how many transcripts it knows, its size and when it was written |
| `threadgrep index delete` | Deletes it. The next search makes a new one, unless you also remove the setting |

A search that runs at the same time as `index delete` can write the index again. So end all other searches first, and look with `threadgrep index state` afterwards. For an index that must not come back, also remove the setting.

To delete an index that the config no longer names, name it once: `threadgrep --set index.folder=FOLDER index delete`.

`index` is a command only with one of these words and nothing else. `threadgrep index` and `threadgrep index of the shop` are searches.

A caller of `serve` cannot switch the index on or off.

## What is in it

Most of a transcript is text of tools, which a search leaves out. For every transcript of Claude Code and Codex, the index remembers which lines hold something else: where each line begins, how long it is, and its number. The next search reads those lines from the transcript itself and works on them as it always does. So word forms, misspellings, accents and parts of words need no special care.

The index of your own searches also remembers the lines in which a tool is called, because [the second, looser search](configuration.md#the-second-looser-search) looks at them. It leaves them out when this search is off (`loose.below = 0`) or does not look at tools (`loose.tools = "none"`).

The index holds no text, title, folder, file name, query or rule, and nothing about what a rule hides. In the place of the path it has a number made from it. Who has the index can learn how many transcripts there are, how large they are, when they changed, and where in them the messages are. Someone who guesses the path of a transcript can check whether it is in the index.

A transcript that was deleted, or whose source you switched off, leaves the index with the next search, also when that search has `--days` or another filter. That does not happen when the search runs out of time. A filter alone removes nothing from the index. A transcript that changed and cannot be remembered any more leaves it too, but only when a search reads it. A search with a filter may not read it.

The index is written after a search, within the time limit of that search and for at most 5 seconds. The answer waits for this. If the time is not enough, the old index can stay. `threadgrep index build` has no time limit. An index has at most 64 MB, which is enough for about 200 000 transcripts. More than that is not remembered.

## Where it is

threadgrep makes a folder of its own, `.threadgrep-index`, in the folder that you name. All its files are in there:

| File | What it is |
| --- | --- |
| `made-by-threadgrep` | Says that threadgrep made the folder |
| `lines.index` | The index |
| `lines.index.RANDOM.part` | The next index, while it is written |

When the folder that you name is not there, it is made too. Nothing else in it is written or deleted.

Before each step, threadgrep checks that its folder still has its name, belongs to your account, has exactly the mode 0700 and has the first file as it was written. If not, for example because the folder is a link or somebody else made it, that search does not use an index, and nothing in the folder is written or deleted. The answer is the same, without a warning. `threadgrep index state` says what is wrong.

Only a normal file of your account with the mode 0600 and without a second name is read, replaced or deleted. Before a new index takes the place of the old one, threadgrep looks once more: the new file must be the one that it wrote, and in its place there must be nothing or an older index. It does not protect against another program of your own account that swaps files in this folder between that look and the replacement, or that puts another empty folder in the place of this one between its creation and the writing of its first file. Both are a few microseconds. Such a program could change or delete them itself.

Each file of an index begins with 24 bytes that have a checksum of their own. A search replaces `lines.index`, or removes a `.part` file that is older than an hour, only when these bytes are whole. If something damages them, or a search is stopped before it has written them, the file stays there. `threadgrep index state` names a `lines.index` that cannot be used and says what to do, and `threadgrep index delete` removes both by their names. `threadgrep index delete` names what it leaves in the folder because threadgrep did not make it. If threadgrep is stopped while it makes or deletes its folder, a folder can stay that no command accepts any more. It is empty, or it has only an empty file `made-by-threadgrep`. You can remove both by hand.

**No search reads anything in a folder with the name `.threadgrep-index`**, whatever the patterns in your config match, also when the index is off or damaged. A link with this name that leads to a folder is not followed either. Upper and lower case do not matter in this name, on any disk. Keep no conversations in such a folder. A normal file with this name is a file like all others. A file with the name `lines.index` in any other folder is a file like all others.

The folder that you name cannot be inside of one that is searched, unless that one is your home folder.

## When an entry counts

An entry counts only while the file is the same: its device, inode, size, and the times of its last change, to the nanosecond. This is checked before and after the lines are read. A file that changed in the last two seconds is not remembered. Everything else is read in full, as without an index:

- a transcript that is new or changed, also when only one line was added;
- a compressed or packed transcript, and one with a damaged or unfinished line;
- a transcript with a line longer than `limits.line_mb`;
- a search with `--include-hidden`, and `threadgrep show`;
- every search of your own with `loose.tools = "all"`, which also looks at what tools gave back;
- databases, such as those of T3 Code and OpenCode, and transcripts with a database beside them that knows more about them, as Goose and OpenCode have;
- everything, when the index is damaged, or was made by another version, on another computer or for another home folder.

An entry is remembered only after threadgrep has read the transcript twice, once in full and once with only the chosen lines, and both gave the same.

`serve` with rules uses the index only to find candidates. Before a conversation is returned, everything that belongs to it is read in full from the real files, and the rules look at all of it.

This does not end the difference in time that [the security page](security.md) describes: a search takes longer when it finds a conversation that only its tool text hides. The rest of the search is shorter with an index, so this difference is a larger part of it and easier to see.

### What a line can say without a message

The full reading learns more from a line than its text, and a rule can depend on that: when a part of a transcript cannot be read, `serve` hides every conversation it could belong to. So the index must not lose any of this for the lines that it leaves out.

| What the full reading learns | With an index | Test |
| --- | --- | --- |
| The length. A line over `limits.line_mb` is skipped and reported, also a blank one | An entry has the length of the longest line of the whole file, whatever is in it. With a smaller limit, the file is read in full | `a_line_that_is_left_out_told_nothing`, `a_blank_line_that_is_too_long_still_hides` |
| A line is not a valid record, which is reported | Such a transcript is not remembered | `a_line_that_is_left_out_told_nothing`, `a_transcript_that_is_damaged_now_leaves_it` |
| The last line is unfinished, which is reported | Not remembered | the same two |
| The last line is whole, but has no line break | When it is needed, the file is read in full | `a_line_that_is_left_out_told_nothing` |
| How many lines are before it, which is its number in a reference. Blank lines count | An entry has the number of each line | `a_line_that_is_left_out_told_nothing` |
| The file has no line, or only blank ones | Not remembered. In others, the first line that is not blank is always read | `a_line_that_is_left_out_told_nothing` |
| A folder, a title or the id of another session, in a line without a message | Such a line is remembered as needed | `a_line_that_is_left_out_told_nothing`, `every_answer_is_the_same_with_an_index` |
| The time limit passes before the end | Not remembered | `a_reading_that_the_time_limit_ends_is_not_remembered` |
| The file changes while it is read | Not remembered, and read again in full | `a_file_that_changes_while_it_is_read_is_read_again` |
| Another folder has the name of the folder of the transcript for a moment | Not remembered when the file in that other folder was read | `a_folder_that_is_another_one_for_a_moment_teaches_nothing` |
| The disk reports an error in this part of the file | Not seen in a line that is left out | none, see below |

The first test compares the readings with and without an index for 32 kinds of lines in more than a thousand files, and with limits around the length of each line.

These changes cannot be seen:

- one that sets every one of these values back, which needs control over the clock of the computer or direct access to the disk;
- one on a disk that does not record such times correctly, as some network disks do;
- one that a program makes through a memory map, until the system writes it to the file.

A part of the file that the disk cannot read any more is not seen either, when no needed line is in it. A search without an index reports it, and `serve` then hides what this transcript could belong to. With an index, that part was read before in the same state of the file, and it named no other conversation. Everything that belongs to a conversation is still read in full before it is returned, and damage there hides it.

The checksums in the index find damage. They do not stop a program that runs as your account and writes a false index on purpose. Such a program could make a search miss something. It could also hide from `serve` that two conversations belong together, so that a rule does not reach the second one. A program that runs as your account can read all your conversations anyway.

## Why this design

Four designs were compared on a large invented store: one of SQLite with groups of three letters, one with words, one with the groups of three letters of each conversation, and the places of the lines, which is the one here.

- The first three hold the words of the conversations, or enough to test for them. The places of the lines say nothing about what was written, and need much less room on the disk.
- An index with words finds no parts of words. One with groups of letters finds no misspellings, or still leaves most of the transcripts to read for a common word.
- Any of the first three would have to find exactly what the search finds, with word forms, accents and scripts without spaces.
- The order of the results depends on how many messages there are and how many hold each term, so the search looks at every message in any case. With the places of the lines that costs little, because so little of a transcript is messages.

### What gets faster

- The first search with an index takes about as long as one without, because it still reads everything.
- Later searches read only the lines with messages. They are fastest while the system still has these lines in memory.
- `serve` with a list gains less. The best conversations are still read in full for the last check.
- Databases are read as before. For your own searches, a large database of OpenCode can be most of what is left.
- The memory that a search needs stays about the same.

### A proof that a word is not there

An index could also remember which groups of letters a transcript has. When a group of a hidden word is missing, that transcript need not be checked for it. This was measured and left out. A large transcript has almost all groups of three letters, so for a list with several words almost nothing can be proven. Longer groups prove more, but such an index is many times larger and says much about what was written.
