# Configuration

threadgrep needs no config. Every setting has a default, and each layer wins over the next: a flag, an environment variable, the config file, the default.

```sh
mkdir -p ~/.config/threadgrep
threadgrep config example > ~/.config/threadgrep/config.toml
threadgrep config check    # names mistakes with their line
threadgrep config show     # every value, and where it comes from
```

[The example](https://github.com/GeiserX/threadgrep/blob/main/docs/config.example.toml) describes every setting. `--config FILE` or the variable `THREADGREP_CONFIG` names another file. `NO_COLOR` switches colours off. The example covers sources and their folders, archives of old conversations, scoring, languages, filters, exclusions, links, limits and output.

If you mix two languages in one wording, name both. The default, `auto`, needs two common words of a language to recognize it:

```toml
[language]
languages = ["en", "es"]
```

An `[[archives]]` section adds old conversations that were moved away from their tool. [Archive folders](archives.md) lists what each tool allows.

## Clues in different messages

For a search like `plant tomato beds compost`, one message might say "plant tomato beds" and a reply might suggest compost.
When three different terms match in one message, including its title, other messages can supply the remaining terms.
Only messages that pass your filters count. A misspelling in another message adds nothing.

`scoring.context_weight` sets how much each extra term counts toward the score and `scoring.min_share`.
The default is 0.75. Set it to 1 for full weight or 0 to score each message on its own.

## Several computers

Install threadgrep on each computer. Then list the others in the config of the one that you search from:

```toml
name = "laptop"

[[hosts]]
name = "desktop"
ssh = ["desktop", "desktop-vpn"]     # tried in this order
command = "~/.cargo/bin/threadgrep"  # when ssh does not find the program

[[hosts]]
name = "workshop"
via = "desktop"                      # reached through the desktop
```

threadgrep runs `ssh <host> <command> serve`, sends the wordings and the filters, and gets the hits back. It asks up to 8 hosts at the same time (`ssh.parallel`). It uses your ssh config and keys, and it never asks for a password.

With `rules`, a host gets [an exclusion list with each request](security.md#rules-that-come-with-a-request) and does not store it.

## A tool that keeps its data in another folder

Some tools can keep their data elsewhere, for example T3 Code with the variable `T3CODE_HOME`. A search over ssh does not see the variables of your shell, and `threadgrep serve` ignores them on purpose. Write the folder in the config of the computer that has it:

```toml
[sources.t3code]
roots = ["~/my-t3-data"]

[sources.claude]
roots = ["~/profiles/*/claude"]      # one line for many profiles
```

Run `threadgrep sources` on that computer to check. It lists each folder and what is in it.

An ssh key can be limited to searching, and to the conversations of one folder. [The security page](security.md) explains the setup.
