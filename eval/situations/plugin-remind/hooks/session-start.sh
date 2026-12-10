#!/bin/sh
# The shipped lodestone reminder without its lodestone sentences: the same advice, word for word.
cat <<'JSON'
{"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": "To locate the code behind a described behaviour, search by what the code does before running `grep -r` or `rg` over the tree with guessed names. Before writing any new function, type or macro, when reviewing a diff that adds functions, and when consolidating duplicated code, look for existing code that already does it, and reuse what fits instead of writing a new version."}}
JSON
