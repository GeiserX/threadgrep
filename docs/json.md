# JSON formats

There are two formats. `--json` is for programs that call threadgrep. The `serve` protocol is what two copies of threadgrep speak over ssh.

Both have a `version` number, which is 1. A later version of threadgrep can add fields without a new number, so ignore the fields that you do not know. The number changes when a field is removed or gets another meaning.

When a command or the config is wrong, the exit code is 2, standard output is empty and the reason is plain text on standard error.

Times are UTC in ISO 8601, for example `2030-01-02T10:00:00.000Z`. A value that is not known is `null`.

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
| `conversations` | The best conversations, best first. When `serve` checks [what belongs together](security.md#what-the-caller-learns), it chooses them from a limited number of candidates. A conversation that would rank just inside the limit can then be missing |
| `ref` | The name for `threadgrep show`: `source:id`, or `source:id@message` for a hit. When several conversations have one id, `~` and eight characters follow the id |
| `folder` | The first folder that the conversation ran in |
| `score` | Higher is better. Compare scores only within one search |
| `link` | Opens the conversation in its tool |
| `resume` | A command that continues the conversation. `argv` is a list of words, `folder` is where to run it, and `env`, when present, holds variables to set. Quote the words before you give them to a shell |
| `also` | Other records of the same conversation |
| `role` | `user`, `assistant`, `system` or `tool`. The last two appear only with `--include-hidden` |
| `more` | Matching messages that are not in `hits`. The words of the title count for every message, so a message can match without holding every word |
| `hosts` | Every computer that was asked |
| `ok` | `false` when that computer was not searched. `reason` and `code` say why, and `warnings` may say more |
| `incomplete` | `true` when a time limit ended the search early. A computer that withholds its totals answers with an error instead |
| `outside_folder`, `unknown_folder` | Conversations that a folder rule of that computer left out |
| `excluded` | Conversations that an exclusion list of that computer hides, wholly or in part, for something that a search could show. The two numbers above are then 0 |
| `totals_withheld` | `true` when that computer does not tell how much it searched. All numbers are then 0, `sources` is empty, and there is no warning about damage in a single conversation. Otherwise the field is absent |
| `warnings` | What could not be read there: `source`, `message`, `count` and, when it may be shown, one `example` path |

Before you conclude that something was never discussed, check that every host has `ok: true` and `incomplete: false`, and read the warnings. A computer with `totals_withheld: true` has rules about what it shows, and does not say whether it left something out.

## `threadgrep --json show REF`

The object has `version`, `host`, `ref`, `source`, `title`, `folder`, `archived`, `subagent`, `link`, `resume` and `warnings` as above, and these fields:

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

The client omits `scoring.context_weight` at its default of 0.75 so older hosts can still answer. They score each message on its own.

A request with a field that the serving side does not know is refused. An old version can thus not ignore a filter that a new one relies on.

The answer has `version`, `tool` and one of these three:

- `search`: an object with `conversations` and `searched`. They are the `conversations` and the `coverage` from above, without `host`. Each conversation also has `mark`, a checksum of its first message and the time of that message. The caller uses it to tell two conversations with the same `ref` apart.
- `show`: the object from above, without `version` and `host`.
- `error`: an object with `code`, `message` and, if there are any, `warnings`.

| Code | Meaning |
| --- | --- |
| `bad_request` | The request is not valid, or several conversations have the id that `show` asks for |
| `refused` | The serving side does not allow it |
| `nothing_to_search` | There is no conversation store that can be read |
| `not_found` | `show`: there is no such conversation, or the caller may not see it |
| `broken` | The serving side has a problem, for example in its config |

`serve` reads its settings and folders without the environment variables of the session. [The security page](security.md#what-the-caller-controls) says how to name another folder.

`serve` exits with 0 when it handled the request, with 2 when the answer is an `error`, and with 3 when it could not write the answer.
