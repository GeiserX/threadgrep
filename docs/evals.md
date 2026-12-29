# Search quality

`evals/` measures how well threadgrep finds a conversation that somebody half remembers. It writes invented conversations in the formats the tools use and records the rank of each answer. The 1,130 queries cover 18 classes and two sets with no answer (`none` and `none_mixed`).

## Run it

```sh
cargo run --release -p threadgrep-evals                                # tune split, 1000 conversations
cargo run --release -p threadgrep-evals -- --check evals/floor.toml    # compare with the lowest accepted results
cargo run --release -p threadgrep-evals -- --set scoring.min_share=0.3 # try a setting
cargo run --release -p threadgrep-evals -- --json                      # also lists every query that did not come first
cargo run --release -p threadgrep-evals -- --hard --seeds 6            # the harder exam, mean of six seeds
cargo build --release && cargo run --release -p threadgrep-evals -- --perf
```

`--size` sets the number of conversations, `--seed` writes another corpus, and `--split` takes `tune`, `held-out` or `all`. Your own config file and environment variables have no effect on the results.

`--check` ends with exit code 1 and names each result that is below the floor. Size, split and seed come from `evals/floor.toml` unless you give a flag. Another seed writes other conversations and can move a class by one to five queries. So each floor is the mean of the seeds 1 to 6, minus 0.05, rounded down, and never above the lowest of the six. A floor below 0 is written as 0. The two limits for questions without an answer hold for seed 1 only: with the seeds 3 to 5, `none` has one more false hit than its limit allows.

## How many answers do hiding rules cost?

Run `cargo run --release -p threadgrep-evals -- --rules` to compare the same visible conversations with and without an exclusion list.
The check uses the `recall`, `reword` and `none_everyday` questions. It accepts `--split`, `--seed`, `--set` and `--json`.

For each question the check draws up to 100 conversations that contain at least one search word or a form of it.
It draws from the titles and messages of the topics, siblings, scenarios and decoys. It keeps the target even if no word matches.
It writes everything as Claude Code conversations to keep the source and file format the same.

The check keeps half, a tenth or a hundredth of the matches, rounded up.
For each visible match it adds 1, 9 or 99 hidden conversations containing the whole question.
This hides 50%, 90% or 99% of the matches. When there are no matches it adds none.
The run fails if these additions change even one byte of the search answer with rules on.

Read `lost` for the number of targets in the first five without rules that fell out with rules on.
`gained` counts the reverse. For `none_everyday`, compare the numbers of searches that returned anything.
Each store contains only the sampled conversations, so compare each pair within its row. The ordinary evaluation uses a larger mix of sources and unrelated conversations.

## What is in the corpus

- **64 topics**, written by hand: web, databases, mobile, CI, servers, data, games, hardware, planning, office work and everyday subjects. 50 are in English, 10 in Spanish, 2 in French, 1 in German and 1 in Portuguese.
- **A sibling for each topic**: a second conversation on the same subject with another outcome. A search that returns the sibling and not the topic is a miss.
- **308 structural scenarios** (154 `tune`, 154 `held-out`) in `evals/scenarios/`: conversations with tool calls (`tool_text`), custom project folder names (`folder_name`), rough-date/project filters with same-context decoys (`context`), near-duplicate forks and copies (`near_dup`), 40 to 60 message multi-task sessions with one buried exchange (`long`), and parent/subagent pairs (`subagent`).
- **16 long working sessions** in [long_work.toml](../evals/long_work.toml). Each question has a separate store with the right answer and five short conversations about a similar problem. This keeps the message counts in the main corpus and speed test unchanged.
- **Distractors** up to the wanted size. They are built from sentence templates, share common words with the topics, and share the named project pool with `context` scenarios so filters alone cannot identify the answer. Tests check that no distractor answers a query.
- **Noise**, as in real files: tool output, thinking, injected instructions and subagent files.

The conversations are spread over Claude Code, Codex and T3 Code. The same seed always writes the same text files.

A corpus of fewer than 750 conversations cannot hold all topics and scenarios, so it gets an even part of them. Above 1000 conversations, at most 16 queries of each class run, and the output says so.

## The queries

Each of the 64 topics has one query of each core class and each of the four extra query-shape classes (`reword`, `bilingual`, `rare`, `split`). The 308 standalone scenarios cover six structural classes:

| Class | Queries (per split) | What the person remembers |
| --- | --: | --- |
| exact | 32 | words that occur in the conversation |
| phrase | 32 | 3 to 7 words exactly as they were written |
| vague | 32 | the subject, in mostly different words |
| typo | 32 | the right words with one or more misspellings |
| order | 32 | the right words in another order or another form, such as "failing" for "fails" |
| cross | 32 | the subject in another language |
| sibling | 32 | the detail that tells the topic from its sibling |
| reword | 32 | a half-remembered paraphrase: 1 or 2 real words mixed with 3 to 5 different words |
| bilingual | 32 | English and Spanish mixed in one query |
| rare | 32 | 4 or 5 common words plus one rare word |
| split | 32 | words spread across 2 or 3 different messages. No message has them all, also not together with the title |
| tool_text | 30 | a file name, command or flag that appears only in tool calls, never in prose |
| folder_name | 30 | a project or repo name that appears only in the workspace folder path, never in prose |
| context | 24 | a short, broad query plus a rough date window (20 to 30 days) and/or a project folder |
| near_dup | 20 | the detail that separates a branch or continuation from near-duplicate forks or copies |
| long | 20 | one relevant exchange buried in a 40 to 60 message session whose title is about an unrelated task |
| long_work | 8 | one relevant message among 60 to 800 that mention the subject, competing with five conversations of one to five messages each |
| subagent | 30 | a parent conversation with a spawned subagent (15 with the detail in the parent, 15 only in the subagent) |

Each half of `long_work` has four literal questions and four rewordings. The five short conversations describe the same symptom under different conditions. The seed sets where the answer appears in the long conversation.

There are also two separate unanswerable sets:

- **`none`** (21 per split, strict limit `0.05`): queries on subjects that do not exist in the corpus.
- **`none_mixed`** (30 per split, separate limit `0.62`): near-miss queries that combine real corpus terms from two unrelated topics so no single conversation answers them.

A weak result counts as found in the classes above, because the [second search](configuration.md#the-second-looser-search) is there to find it. For a question without an answer, normal results and weak ones are counted apart. The limits hold for the normal ones, which have no mark that warns the reader.

When only a subagent said the detail, a result counts if it is the parent conversation. That is what the person looks for and can continue, and the hit in it names the subagent. A result that is the subagent itself does not count.

The classes do not measure what orders two good matches on every individual factor. `tests/ranking.rs` checks each factor with one pair of conversations.

## The two splits

Topics, scenarios and unanswerable queries belong to `tune` and `held-out` in balanced halves, with the same language mix in both. Use `tune` to try settings. Use `held-out` only to report a result and for `--check`. If you choose a setting by its held-out result, that result no longer says how the search does on new queries.

## Results

Current defaults, held-out split, 1000 conversations, mean of the seeds 1 to 6. "First search only" is the Top 1 with `loose.below = 0`. It is the same as before there was a second search.

| Class | Top 1, first search only | Top 1 | Top 3 | Top 10 | Top 1, lowest and highest seed |
| --- | --: | --: | --: | --: | --- |
| exact | 1.00 | 1.00 | 1.00 | 1.00 | 1.00 |
| phrase | 1.00 | 1.00 | 1.00 | 1.00 | 1.00 |
| sibling | 1.00 | 1.00 | 1.00 | 1.00 | 1.00 |
| context | 1.00 | 1.00 | 1.00 | 1.00 | 1.00 |
| long | 1.00 | 1.00 | 1.00 | 1.00 | 1.00 |
| long_work | 1.00 | 1.00 | 1.00 | 1.00 | 1.00 |
| near_dup | 0.97 | 0.97 | 1.00 | 1.00 | 0.95 to 1.00 |
| order | 0.91 | 1.00 | 1.00 | 1.00 | 1.00 |
| split | 0.89 | 1.00 | 1.00 | 1.00 | 1.00 |
| bilingual | 0.82 | 1.00 | 1.00 | 1.00 | 1.00 |
| folder_name | 0.00 | 1.00 | 1.00 | 1.00 | 1.00 |
| subagent | 0.50 | 1.00 | 1.00 | 1.00 | 1.00 |
| reword | 0.91 | 0.94 | 0.99 | 0.99 | 0.91 to 0.97 |
| tool_text | 0.00 | 1.00 | 1.00 | 1.00 | 1.00 |
| typo | 0.74 | 0.80 | 0.94 | 0.94 | 0.78 to 0.84 |
| rare | 0.62 | 0.79 | 0.89 | 0.95 | 0.78 to 0.81 |
| cross | 0.03 | 0.54 | 0.76 | 0.81 | 0.47 to 0.59 |
| vague | 0.01 | 0.04 | 0.07 | 0.07 | 0.00 to 0.06 |
| **all** | 0.66 | 0.88 | 0.92 | 0.92 | 0.87 to 0.89 |

Top 1, 3 and 10 are the shares of queries whose conversation is among the first 1, 3 or 10 results.

Questions without an answer:

| Set | Questions | Normal results, first search only | Normal results | Only weak results |
| --- | --: | --: | --: | --: |
| `none`, seeds 1 to 6 | 21 | 0.05 to 0.10 | 0.05 to 0.10 | 0.62 to 0.76 |
| `none_mixed`, seeds 1 to 6 | 30 | 0.50 to 0.60 | 0.50 to 0.60 | 0.33 to 0.47 |

So the normal results are as reliable as before, and a search for something that does not exist now often shows weak matches. That is the price of the second search.

`loose.min_score` decides how many. On the tune split, with the seeds 1 and 2, "nothing" is the share of the questions without an answer that return nothing, among those for which the first search finds nothing either:

| `loose.min_score` | Nothing | Top 1 | Top 3 | Nothing, harder exam | Top 1, harder exam | Top 3, harder exam |
| --: | --: | --: | --: | --: | --: | --: |
| 0 | 0.11 | 0.90 | 0.93 | 0.39 | 0.40 | 0.47 |
| 0.25 (default) | 0.20 | 0.90 | 0.93 | 0.41 | 0.39 | 0.45 |
| 0.32 | 0.42 | 0.90 | 0.92 | 0.59 | 0.35 | 0.40 |
| 0.4 | 0.61 | 0.89 | 0.92 | 0.77 | 0.34 | 0.38 |

## The harder exam

The questions above were known when the second search was built. `--hard` asks others, which were written separately: 34 conversations with a question for each class that fits, five more questions for each of the 64 topics, and 80 questions without an answer. No word was added to the word list because of their results. The same author wrote the list and the questions, so expect less from real ones.

Held-out split, 1000 conversations, mean of the seeds 1 to 6. The first column of results is with `loose.below = 0`:

| Class | Questions | Top 1, first search only | Top 1 | Top 3 | Top 10 | What the person remembers |
| --- | --: | --: | --: | --: | --: | --- |
| vague2 | 64 | 0.09 | 0.27 | 0.36 | 0.43 | the subject, in other words |
| cross2 | 96 | 0.00 | 0.19 | 0.25 | 0.27 | the subject, in another language |
| later | 17 | 0.15 | 0.38 | 0.50 | 0.51 | the story, months later |
| synonym | 17 | 0.00 | 0.09 | 0.09 | 0.12 | only other words for the same things |
| cross | 17 | 0.00 | 0.62 | 0.72 | 0.72 | the title, in another language |
| slips | 17 | 0.81 | 0.97 | 1.00 | 1.00 | the words, with several misspellings |
| forms | 17 | 0.82 | 1.00 | 1.00 | 1.00 | other forms of the words |
| tool | 9 | 0.22 | 0.83 | 0.94 | 0.96 | a file name or command of a tool call |
| agent | 8 | 0.00 | 0.88 | 0.94 | 1.00 | what only a subagent said |
| folder | 17 | 0.00 | 0.79 | 0.91 | 0.95 | the name of the project folder |
| rare | 17 | 0.58 | 0.91 | 0.97 | 1.00 | one rare word between common ones |
| **all** | 296 | 0.16 | 0.44 | 0.51 | 0.54 | |

There are two kinds of questions without an answer, 20 of each in a split. When no conversation has the subject (`far`), 0.05 return a normal result and 0.41 only weak ones. When the question is close to a real subject (`near`), 0.31 return a normal result and 0.53 only weak ones. The second search does not change the normal ones.

## The same exams with new seeds

The tables above use seeds from 1 to 6, and these were known during the work on 0.3.0. So both exams ran once more before the release, with the seeds 11 to 16. Nobody had used these before, and nothing was changed after the run. A new seed writes another corpus around the same questions, so this shows how much the results depend on the corpus. It does not show how the search does with new questions.

Held-out split, 1000 conversations, all questions together:

| Exam | Seeds | Top 1, first search only | Top 1 | Top 3 | Top 10 |
| --- | --- | --: | --: | --: | --: |
| Normal | 1 to 6 | 0.66 | 0.88 | 0.92 | 0.92 |
| Normal | 11 to 16 | 0.67 | 0.89 | 0.92 | 0.92 |
| Harder | 1 to 6 | 0.16 | 0.44 | 0.51 | 0.54 |
| Harder | 11 to 16 | 0.16 | 0.44 | 0.51 | 0.53 |

In Top 1, every class of the normal exam is at most about 0.03 away from its value above. In the harder exam, `later` rises from 0.38 to 0.45, and every other class stays within about 0.03. The questions without an answer return about as much as before: a normal result for 0.05 to 0.10 of `none`, 0.50 to 0.63 of `none_mixed`, 0.05 of `far` and 0.31 of `near`.

## Time and memory

Time and memory of the program for one search with three wordings, median of three runs, on an Apple silicon Mac that was busy with other work:

| Conversations | Files | Time | Peak memory |
| --: | --: | --: | --: |
| 100 | 0.7 MB | 9 ms | 11 MB |
| 1000 | 8.9 MB | 28 ms | 16 MB |
| 10000 | 107 MB | 197 ms | 61 MB |

Real stores hold much more tool output for each conversation, so compare the size of the files and not the number of conversations.

This table is without the [second search](configuration.md#the-second-looser-search), as with `loose.below = 0`. What the second search adds, in CPU time, is below. These ratios come from invented data and differ on other stores.

- When the first search finds enough, your own search costs almost nothing more. `serve` with an exclusion list can need about a quarter more when it reads more text than `loose.keep_mb` holds.
- When the second search runs, your own search needs up to about twice as much as the first search alone. `serve` with an exclusion list needs up to about a third more, because both searches share one reading. With large sessions and a first search that finds nothing, it can need several times as long as the first search alone. Only the second search then has conversations to check.
- With an exclusion list, `--strict`, `--only-login` or `--hide-parents`, `serve` reads each conversation in the answer twice more at the end, because [it can change during the request](security.md#what-the-list-cannot-do). With about ten conversations of 2 MB in the answer, a search takes about 1.3 to 1.7 times as long as without this, and `show` about 1.5 times. With small conversations there is no clear difference.
- With `loose.keep_mb = 0`, the second search reads everything again. Your own search then needs two to three times as much as the first one alone, and less memory than with the default.
- With `loose.tools = "none"` and `loose.subagents = false`, the second search adds less than half of the first one.
- With `loose.tools = "all"`, it can need several times as much when most of the text is tool output.
- The memory grows by the text that is kept for the second search. `loose.keep_mb` and `loose.keep_database_mb` limit it.

To measure the program on invented stores, build it and run the evaluation with `--perf`, as in [Run it](#run-it). Its search needs the second one, so the times are higher than in the table. `--binary FILE` measures another version. To see the difference on your own store, run the same search with and without the second one:

```sh
time threadgrep "words that you remember"
time threadgrep --set loose.below=0 "words that you remember"
```

## Where it is weak

- **`vague` (0.04) and `vague2` (0.27):** We looked at 20 misses of `vague` in the tune split. In 8 the question shares no word with the conversation, also not through the word list. In 5 it shares one common word, and more than 100 other messages have that word too. In 7 the right conversation is on place 2 to 23, behind others that share a word by accident. A longer word list helps only the second group, and little. The last group needs somebody who reads the results, which an agent does. The first needs a search by meaning, or a wording with a word that was really written.
- **`cross` (0.54), `cross2` (0.19) and `synonym` (0.09):** The word list has common words, in English and Spanish only, and none that means the same only in some cases. A question about cooking or a rare trade finds little.
- **`typo` (0.80):** A word with fewer than four letters is never corrected, and with three wrong letters no word is.
- **`none_mixed` (up to 0.60 false hits):** Queries that combine words from two unrelated topics still pass `min_share` on one topic more than half the time.

The measurements below are of the first search alone.

**Only the common endings of a word match.** "failing" finds "fails", because `scoring.word_forms` compares words without -s, -es, -ed, -ing and -ies. "decision" does not find "decide". With `scoring.context_weight=0` on the tune split, this setting raised the order class from 0.31 to 0.81 in the top 3, without more false hits.

A message with only another form of a word counts it at `scoring.form_weight`, which is 0.9. With `scoring.context_weight=0` on the tune split, the values 0.9 and 1.0 gave the same results with three seeds. 0.5 gave them with one of the three. So the corpus does not decide between 0.9 and 1.0. At 0, the order class fell from 0.81 to 0.72 in the first place. The setting is there so that a message with the word itself comes first when two are otherwise equal.

**Most misses are empty answers, not wrong ones.** A message must hold 40% of a wording (`scoring.min_share`), and rare words count more. A lower limit finds more and also returns more for queries without an answer. The tune split gave these results with `scoring.context_weight=0`.

| `scoring.min_share` | order, top 3 | typo, top 3 | vague, top 3 | False hits |
| --: | --: | --: | --: | --: |
| 0.4 (default) | 0.81 | 0.94 | 0.00 | 0.05 |
| 0.3 | 0.94 | 0.97 | 0.09 | 0.43 |
| 0.2 | 1.00 | 1.00 | 0.09 | 0.95 |

**Scattered clues can still miss.** Three terms must match in one message, including its title, before [other messages count](configuration.md#clues-in-different-messages). On the held-out split, this raised the share of queries with the right conversation in the first place from 0.62 to 0.66. The false hits of `none_mixed` went from 0.53 to 0.57.

`scoring.context_weight` is 0.5. On the tune split, 0.75 gave the same first places for 1000 conversations and 0.02 more for 500, with more false hits of `none_mixed`. With 500 held-out conversations, 0.75 also returned something for 2 of the 21 `none` queries, which is over the limit.

What this means for a search: give several wordings, use the words that were probably written, and add one in the other language if you work in two. If you know the project folder, pass `--folder`. If you remember only what a tool gave back, try `--include-hidden`.

## What the numbers do not say

The conversations are invented and tidier than real ones. With 20 to 32 queries in a class, one query moves a result by 0.03 to 0.05. Use the numbers to compare two versions of threadgrep, not as a promise about your own history.
