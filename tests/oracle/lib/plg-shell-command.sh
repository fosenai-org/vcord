#!/bin/sh
# Shared argv → POSIX shell command helper. Does not eval.
# shellcheck disable=SC2148

posix_argv_join() {
  python3 -S -c 'import shlex,sys; print(shlex.join(sys.argv[1:]))' "$@"
}
