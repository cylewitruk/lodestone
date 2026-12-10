#!/bin/sh
# Eval variant: a line naming the lodestone search that fits the prompt.
prompt=$(cat)
if printf '%s' "$prompt" | grep -q -e 'diff --git' -e '```diff'; then
  line='This prompt contains a diff. Before reviewing it, pass every function or type the diff adds to lodestone'"'"'s `similar_code_search`, in one call, to check whether the repository already has an equivalent.'
elif printf '%s' "$prompt" | grep -q -i -E '(move|moving|extract) `|consolidat|duplicat|refactor'; then
  line='Before answering, pass the code of the function this task is about to lodestone'"'"'s `similar_code_search`, to find existing code that does the same job.'
else
  line='Before writing code or grepping for guessed names, search with lodestone'"'"'s `semantic_code_search`: one sentence on what the code does, plus a few guessed names.'
fi
printf '{"hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": "%s"}}\n' "$(printf '%s' "$line" | sed 's/"/\\"/g')"
