#!/bin/sh
# Eval variant: the same line at every prompt.
cat >/dev/null
cat <<'JSON'
{"hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": "Before you answer, run at least one lodestone search for this task: `similar_code_search` with the code of any function the task adds, moves or duplicates, otherwise `semantic_code_search` with what the code needs to do."}}
JSON
