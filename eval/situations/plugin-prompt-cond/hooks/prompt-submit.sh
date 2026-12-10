#!/bin/sh
# Eval variant: a conditional line at every prompt.
cat >/dev/null
cat <<'JSON'
{"hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": "If this task involves writing, reviewing, refactoring or locating code, run at least one lodestone search before you answer: `similar_code_search` with the code of any function the task adds, moves or duplicates, otherwise `semantic_code_search` with what the code needs to do."}}
JSON
