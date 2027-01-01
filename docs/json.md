# JSON formats

There are two formats. `--json` is for programs that call threadgrep. The `serve` protocol is what two copies of threadgrep speak over ssh.

Both have a `version` number, which is 1. A later version of threadgrep can add fields without a new number, so ignore the fields that you do not know. The number changes when a field is removed or gets another meaning.

When a command or the config is wrong, the exit code is 2, standard output is empty and the reason is plain text on standard error.

With `--json`, control characters and marks that reorder text or break the line are written as `\u` escapes, so a terminal does not obey them. A JSON parser returns the exact value.

Times are UTC in ISO 8601, for example `2030-01-02T10:00:00.000Z`. A value that is not known is `null`.

## Read a search in a script

Search returns JSON even with no hits (exit 1) or no computer searched (exit 3). A hit on one computer gives exit 0 even if another computer failed. Check `hosts` before you rely on the results. This Python example prints the first hit in each conversation. It also reports problems and withheld totals.

```python
import json
import subprocess

run = subprocess.run(["threadgrep", "--json", "cart empty"], stdout=subprocess.PIPE)
if run.returncode not in (0, 1, 3):
    raise SystemExit(run.returncode)
result = json.loads(run.stdout)
for host in result["hosts"]:
    coverage = host.get("coverage", {})
    if not host["ok"] or coverage["incomplete"] or coverage["warnings"] or coverage.get("totals_withheld"):
        print(host)
for chat in result["conversations"]:
    print(chat["host"], chat["hits"][0]["ref"])
raise SystemExit(run.returncode)
```

## `threadgrep --json "wording"`

```json
{
  "version": 1,
  "queries": ["cart empty"],
  "conversations": [
    {
      "host": "laptop",
      "ref": "claude:s1",
      "source": "claude",
      "title": "Why is the cart empty?",
      "folder": "/home/me/projects/shop",
      "archived": false,
      "subagent": false,
      "score": 1.31,
      "link": null,
      "resume": {
        "folder": "/home/me/projects/shop",
        "argv": ["claude", "--resume", "s1"]
      },
      "also": ["t3code:t1"],
      "hits": [
        {
          "ref": "claude:s1@12",
          "time": "2030-01-02T10:00:00.000Z",
          "role": "user",
          "text": "Why is the cart empty?"
        }
      ],
      "more": 3
    }
  ],
  "hosts": [
    {
      "host": "laptop",
      "ok": true,
      "coverage": {
        "conversations": 214,
        "messages": 9120,
        "sources": [{"source": "claude", "conversations": 214, "messages": 9120}],
        "incomplete": false,
        "outside_folder": 0,
        "unknown_folder": 0,
        "excluded": 0,
        "warnings": []
      }
    },
    {
      "host": "desktop",
      "ok": false,
      "reason": "no answer in 60 s",
      "code": "broken"
    }
  ]
}
```

| Field | Meaning |
| --- | --- |
| `sorted` | Present only when ordered by `date` or `oldest`: `by` (`date` or `oldest`), `pool` (the per-computer score pool size), and `full` (`true` when at least one computer returned `pool` matches) |
| `conversations` | The best conversations, best first. When `serve` checks [what belongs together](security.md#what-the-caller-learns), it chooses them from a limited number of candidates. A conversation that would rank just inside the limit can then be missing |
| `ref` | The name for `threadgrep show`: `source:id`, or `source:id@message` for a hit. When several conversations have one id, `~` and eight characters follow the id |
| `folder` | The first folder that the conversation ran in |
| `score` | Higher is better. Compare scores only within one search, and not between normal and weak results. When two computers give the same score, the result of this computer comes first |
| `weak` | `true` when only the [second, looser search](configuration.md#the-second-looser-search) found it. It can have another subject. Weak results come after all others. Otherwise the field is absent |
| `link` | Opens the conversation in its tool |
| `resume` | A command that continues the conversation. `argv` is a list of words, `folder` is where to run it, and `env`, when present, holds variables to set. Quote the words before you give them to a shell |
| `unpack` | Present when `resume` works only after somebody unpacks the transcript. It is the path of the compressed file on the computer that has it. When that computer has [restrictions](security.md#restrictions), it is only the ending of the file, `.zst` or `.gz` |
| `mark` | A checksum of the first message and its time. It helps distinguish conversations with the same reference |
| `parent_mark` | The same with the conversation that started it. Only for a subagent whose name is not unique. Compare it instead of `mark` when both results have it. `serve` leaves it out when a rule can hide the conversation and still show the subagent. Older versions do not send it. When one of the two results does not have it, `mark` alone cannot prove that they are the same, so threadgrep shows them as one only when all of their hits are the same |
| `also` | Other records of the same conversation |
| `role` | `user`, `assistant`, `system` or `tool`. The last two need `--include-hidden`, except that a weak result can have a `tool` hit. `show` then needs `--include-hidden` to show that message |
| `text` | The part of the message around the words. It is empty when no searched word is in the message, for example when only the title or the folder has it |
| `subagent` of a hit | `true` when a subagent of the conversation said it. `ref` then names the subagent. Otherwise the field is absent |
| `more` | Messages that are not in `hits` and have at least one of the words themselves |
| `hosts` | Every computer that was asked |
| `ok` | `false` when that computer was not searched. `reason` and `code` say why, and `warnings` may say more |
| `incomplete` | `true` when a time limit ended the search early. A computer with an exclusion list, `--strict`, `--only-login` or `--hide-parents` answers with an error instead. For such a computer, `true` means that a database could not be read in time, or that another file took its place during the request. `warnings` says then that some data could not be read. A file that is no database, or is damaged from the start, can be only in `warnings`. With other restrictions, only `warnings` says that a database could not be read |
| `outside_folder`, `unknown_folder` | Conversations that a folder rule of that computer left out. They are 0 unless it has `serve.totals = true` |
| `excluded` | Conversations that an exclusion list of that computer hides, wholly or in part, for something that a search could show. The two numbers above are then 0 |
| `totals_withheld` | `true` when that computer does not tell how much it searched. All numbers are then 0, `sources` is empty, and there is no warning about damage in a single conversation. Otherwise the field is absent |
| `warnings` | What could not be read there: `source`, `message`, `count` and, when it may be shown, one `example` path |
| `hints` | What can help to search again: `source`, `message` and `count`. Absent when there is nothing to say, and in older versions |
| `weak` in `coverage` | `incomplete` and `warnings` of only the second search, when it did not finish or could not read something. Weak results can then be missing, and the others are all there. Otherwise the field is absent |

A computer without restrictions can send two hints. Text output shows them as `NOTE` lines.

- `search` names the words that no searched message has, when others of the request were found. Filters such as `--role` and `--since` limit what is searched. The message has up to ten of them, and `count` is the number of all. Another form of a word or a small slip counts as a match. A short word inside a longer one does not. The hint is left out when something could not be read.
- `subagents` appears when there are fewer than three normal results, and fewer than `--limit`. `count` is the number of files that were left out because another tool started them as subagents. It is taken before the filters, also `search.exclude_folders`, so `--subagents` can find less than that.

Both are about the normal results. The [second search](configuration.md#the-second-looser-search) can still find other words for the same thing. On your own computer it also looks into those files, unless `loose.subagents` is off.

For each successful host, check `coverage.incomplete` and `coverage.warnings`. With `coverage.totals_withheld: true`, the computer does not say what it left out. For a failed host, check `reason` and any `warnings` on the host itself.

## `threadgrep --json show REF`

Check the exit code before parsing. If `show` fails, it writes the reason to standard error and leaves standard output empty. Exit 1 means it could not find the conversation or message.

The object has `version`, `host`, `ref`, `source`, `title`, `folder`, `archived`, `subagent`, `link`, `resume`, `unpack` and `warnings` as above, and these fields:

| Field | Meaning |
| --- | --- |
| `messages` | A list of `message` (its name in the conversation), `time`, `role`, `text` and `target`, which is `true` for the message in the reference |
| `earlier`, `later` | How many messages come before and after the ones in the list |

## `threadgrep --json sources`

| Field | Meaning |
| --- | --- |
| `sources` | For each source: `source`, `name`, `enabled`, `roots`, `files`, `bytes`, `conversations` and `messages` |
| `unreadable` | Data that is present and has no adapter, as lists of name, path and reason |
| `warnings` | As above |
| `hosts` | Names of the other computers in the config |

## The `serve` protocol

The caller sends one line and gets one line back. The smallest request is:

```json
{"version": 1, "search": {"queries": ["cart empty"]}}
```

`search` accepts these fields. All of them except `queries` have defaults:

| Field | Type | Default |
| --- | --- | --- |
| `queries` | 1 to 16 texts of at most 1000 characters | |
| `since`, `until` | Milliseconds since 1970. `until` itself is excluded | `null` |
| `sources`, `folders`, `exclude_folders`, `exclude_conversations` | Lists of texts | `[]` |
| `role` | `any`, `user` or `assistant` | `any` |
| `archived` | `include`, `exclude` or `only` | `include` |
| `subagents`, `hidden` | True or false | `false` |
| `limit`, `hits` | Conversations, and hits for each | 10, 3 |
| `snippet_chars`, `title_chars` | Lengths | 260, 100 |
| `seconds` | Time limit. The serving side can set a lower one. It ignores this field when it [checks what belongs together](security.md#what-the-caller-learns) | `null` |
| `scoring`, `language` | The sections of the config with the same names | The defaults |
| `archives` | Archive folders on the serving side. Usually refused, see [security](security.md) | `[]` |

`show` accepts `ref`, `before`, `after`, `hidden`, `seconds` and `archives`.

Beside `search` or `show`, a request can have `rules`: the text of an [exclusion list](security.md#rules-that-come-with-a-request), which counts for this request alone. If the field is there, it must hold a valid list with at least one rule. `null` and an empty text are errors. The code is `refused` when the serving side does not accept rules, and also when the request names archive folders. It is `bad_request` when the list has a mistake.

The client omits `scoring.context_weight` at its default of 0.5 so older hosts can still answer. They score each message on its own.

Weak results are in `search.weak` and not in `search.conversations`. They have the same form, without a `weak` field of their own, because their place is the mark. A client that does not know the list shows the normal results only. threadgrep itself puts both lists together and sets `weak` in its own `--json` output. When `loose.below` is 0 on the asking computer, it drops the weak results of others.

A request with a field that the serving side does not know is refused. An old version can thus not ignore a filter that a new one relies on.

The answer has `version`, `tool` and one of these three:

- `search`: an object with `conversations`, `searched` and, if there are any, `weak`. The first two are the `conversations` and the `coverage` from above, without `host`.
- `show`: the object from above, without `version` and `host`.
- `error`: an object with `code`, `message` and, if there are any, `warnings`.

| Code | Meaning |
| --- | --- |
| `bad_request` | The request is not valid, or several conversations have the id that `show` asks for |
| `refused` | The serving side does not allow it |
| `nothing_to_search` | There is no conversation store that can be read. With `--only-under`, `--no-subagents`, `--no-archive`, `--no-hidden`, `--only-login`, `--hide-parents` or an exclusion list, `serve` sends an empty answer instead, because the error would tell that nothing is hidden. With `--strict`, the error is `broken` when a store that must be there is missing. Otherwise, the answer is empty too. When only the first four are on, the error stays with `serve.totals = true`. Without it, a warning with the source `serve` then says that there is no conversation, or that the options leave all of them out |
| `not_found` | `show`: there is no such conversation, or the caller may not see it |
| `broken` | The serving side has a problem, for example in its config |

`serve` reads its settings and folders without the environment variables of the session. [The security page](security.md#what-the-caller-controls) says how to name another folder.

`serve` exits with 0 when it handled the request, with 2 when the answer is an `error`, and with 3 when it could not write the answer or its last time limit passed.
