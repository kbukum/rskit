#!/bin/sh
# Run a command without the repository variables git exports to hooks. A child that inherits
# GIT_DIR runs `git init` or `git config` against the repository being committed or pushed.
#
# --keep-index keeps GIT_INDEX_FILE for read-only scans of the staged changes.
vars=$(git rev-parse --local-env-vars) || exit 1
if [ "$1" = "--keep-index" ]; then
    shift
    vars=$(printf '%s\n' "$vars" | grep -vx GIT_INDEX_FILE)
fi
# shellcheck disable=SC2086 # one variable name per word
unset $vars
exec "$@"
