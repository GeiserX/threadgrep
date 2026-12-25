# Search quality

`evals/` measures how well threadgrep finds a conversation that somebody half remembers. It writes a corpus of invented conversations as real store files, runs 490 queries through the search engine and counts where the right conversation lands.

## Run it

```sh
cargo run --release -p threadgrep-evals                                # tune split, 1000 conversations
cargo run --release -p threadgrep-evals -- --check evals/floor.toml    # compare with the lowest accepted results
cargo run --release -p threadgrep-evals -- --set scoring.min_share=0.3 # try a setting
cargo run --release -p threadgrep-evals -- --json                      # also lists every query that did not come first
cargo build --release && cargo run --release -p threadgrep-evals -- --perf
```

`--size` sets the number of conversations, `--seed` writes another corpus, and `--split` takes `tune`, `held-out` or `all`. Your own config file and environment variables have no effect on the results.

`--check` ends with exit code 1 and names each result that is below the floor. Size, split and seed come from `evals/floor.toml` unless you give a flag. The floors belong to that seed: another seed writes other conversations and can move a class by two or three queries.

## What is in the corpus

- **64 topics**, written by hand: web, databases, mobile, CI, servers, data, games, hardware, planning, office work and everyday subjects. 50 are in English, 10 in Spanish, 2 in French, 1 in German and 1 in Portuguese.
- **A sibling for each topic**: a second conversation on the same subject with another outcome. A search that returns the sibling and not the topic is a miss.
- **Distractors** up to the wanted size. They are built from sentence templates and share common words with the topics. A test checks that no distractor answers a query.
- **Noise**, as in real files: tool output, thinking, injected instructions and subagent files.

The conversations are spread evenly over Claude Code, Codex and T3 Code. The same seed always writes the same text files.

A corpus of fewer than 192 conversations cannot hold all topics, so it gets an even part of them. The output says so. Above 1000 conversations, at most 16 queries of each class run, and the output says that too.

## The queries

Each topic has one query of each class:

| Class | What the person remembers |
| --- | --- |
| exact | words that occur in the conversation |
| phrase | 3 to 7 words exactly as they were written |
| vague | the subject, in mostly different words |
| typo | the right words with one or more misspellings |
| order | the right words in another order or another form, such as "failing" for "fails" |
| cross | the subject in another language |
| sibling | the detail that tells the topic from its sibling |

There are also 42 queries that no conversation answers. They sound like the corpus. Any result for them is a false hit.

The queries were written before their author read the scoring code.

The classes do not measure what orders two good matches: the factors for an exact phrase, for your own messages and for the length, and the date. `tests/ranking.rs` checks each of them with one pair of conversations.

## The two splits

Topics belong to `tune` and `held-out` in turns, so both have the same mix of languages. Use `tune` to try settings. Use `held-out` only to report a result and for `--check`. If you choose a setting by its held-out result, that result no longer says how the search does on new queries.

## Results

**Measured with the current defaults**, held-out split, 1000 conversations, seed 1:

| Class | Queries | Top 1 | Top 3 | Top 10 | MRR | Empty |
| --- | --: | --: | --: | --: | --: | --: |
| exact | 32 | 1.00 | 1.00 | 1.00 | 1.00 | 0.00 |
| phrase | 32 | 1.00 | 1.00 | 1.00 | 1.00 | 0.00 |
| sibling | 32 | 0.88 | 1.00 | 1.00 | 0.94 | 0.00 |
| typo | 32 | 0.72 | 0.84 | 0.84 | 0.78 | 0.12 |
| order | 32 | 0.78 | 0.81 | 0.84 | 0.80 | 0.16 |
| cross | 32 | 0.03 | 0.03 | 0.03 | 0.03 | 0.91 |
| vague | 32 | 0.00 | 0.00 | 0.00 | 0.00 | 0.88 |
| all | 224 | 0.63 | 0.67 | 0.67 | 0.65 | 0.29 |

Top 1, 3 and 10 are the shares of queries whose conversation is among the first 1, 3 or 10 results. MRR is the mean of 1 / rank. Empty is the share of queries that returned nothing at all.

Of the 21 held-out queries without an answer, none returned anything.

Time and memory of the program for one search with three wordings, median of three runs, on an Apple silicon Mac that was busy with other work:

| Conversations | Files | Time | Peak memory |
| --: | --: | --: | --: |
| 100 | 0.9 MB | 11 ms | 8 MB |
| 1000 | 10.3 MB | 43 ms | 12 MB |
| 10000 | 108 MB | 260 ms | 37 MB |

Real stores hold much more tool output for each conversation, so compare the size of the files and not the number of conversations.

## Where it is weak

**Vague and cross-language queries find almost nothing.** threadgrep compares words. It does not know that "bills" and "invoices" mean the same, or that "factura" is an invoice. The floor for these two classes is 0, so `--check` does not protect them.

**Only the common endings of a word match.** "failing" finds "fails", because `scoring.word_forms` compares words without -s, -es, -ed, -ing and -ies. "decision" does not find "decide". On the tune split this setting raised the order class from 0.31 to 0.81 in the top 3, without more false hits.

A message with only another form of a word counts it at `scoring.form_weight`, which is 0.9. On the tune split, every value from 0.5 to 1.0 gave the same results with three seeds, so the corpus does not decide this value. At 0, the order class fell from 0.81 to 0.72 in the first place. The setting is there so that a message with the word itself comes first when two are otherwise equal.

**Most misses are empty answers, not wrong ones.** A message must hold 40% of a wording (`scoring.min_share`), and rare words count more. A lower limit finds more and also returns more for queries without an answer. On the tune split:

| `scoring.min_share` | order, top 3 | typo, top 3 | vague, top 3 | False hits |
| --: | --: | --: | --: | --: |
| 0.4 (default) | 0.81 | 0.97 | 0.00 | 0.05 |
| 0.3 | 0.94 | 0.97 | 0.09 | 0.33 |
| 0.2 | 1.00 | 1.00 | 0.12 | 0.71 |

**Details from different messages do not add up.** A conversation scores as high as its best single message. When a query takes one word from the question and one from an answer, the sibling can come first.

What this means for a search: give several wordings, use the words that were probably written, and add one in the other language if you work in two. If nothing fits, try `--set scoring.min_share=0.25`.

## What the numbers do not say

The conversations are invented and tidier than real ones. One person wrote the topics and the queries. With 32 queries in a class, one query moves a result by 0.03. Use the numbers to compare two versions of threadgrep, not as a promise about your own history.
