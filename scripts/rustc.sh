#!/usr/bin/env bash
# Cargo starts this in place of rustc. The compiler writes the paths of source
# files into the program, for its messages about crashes. Those of the
# dependencies are below your home folder, so they would tell your user name to
# everyone who gets the program. This replaces the home folder by /build.
#
# This needs bash. On Debian and Ubuntu, sh is dash. It drops variables with a
# hyphen in the name, such as CARGO_BIN_EXE_threadgrep-evals, and then the
# compiler does not get them.

# On a Mac the linker also writes the paths of the object files. Rust removes
# them afterwards from a release, but its tool for that is broken in some
# installations. With -S the linker does not write them.
case "$(uname) $*" in
    "Darwin "*strip=symbols*) set -- "$@" -C link-arg=-Wl,-S ;;
esac

if [ -n "$HOME" ] && [ "$HOME" != / ]; then
    # A home folder can be a link. The real folder comes last, because the last
    # match wins.
    real=$(cd "$HOME" 2>/dev/null && pwd -P)
    set -- "$@" --remap-path-prefix "$HOME=/build" --remap-path-prefix "${real:-$HOME}=/build"
fi
exec "$@"
