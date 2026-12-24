//! The line a prompt hook adds, and which prompts get it.

/// What `UserPromptSubmit` adds at each prompt a person typed: without it, many agents answer from
/// a text search alone even after the reminder.
pub const LINE: &str = "If this task involves writing, reviewing, refactoring or locating code, run at least one lodestone search before you answer: `similar_code_search` with the code of any function the task adds, moves or duplicates, otherwise `semantic_code_search` with what the code needs to do.";

/// Tags of the blocks Claude Code and its desktop app submit as prompts of their own, or put ahead
/// of what the user typed.
const AUTOMATED: [&str; 4] = [
    "system-reminder",
    "task-notification",
    "side-sessions-event",
    "ci-monitor-event",
];

/// Whether `prompt` holds nothing but blocks the harness wrote. Anything unrecognised counts as
/// typed.
pub fn is_automated(prompt: &str) -> bool {
    let mut rest = prompt.trim();
    if rest.is_empty() {
        return false;
    }

    while let Some(after) = AUTOMATED.iter().find_map(|tag| after_block(rest, tag)) {
        rest = after.trim_start();
    }

    rest.is_empty()
}

/// What follows the `<tag>…</tag>` block that `text` starts with.
fn after_block<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let body = text.strip_prefix(&format!("<{tag}>"))?;
    let (_, after) = body.split_once(&format!("</{tag}>"))?;
    Some(after)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harness_blocks_alone_are_automated() {
        for prompt in [
            "<task-notification>\n<task-id>b1</task-id>\n</task-notification>",
            "<system-reminder>\nThe session \"x\" ended a turn.\n</system-reminder>\n",
            "<system-reminder>a</system-reminder>\n<side-sessions-event>b</side-sessions-event>",
            "<ci-monitor-event>CI failed</ci-monitor-event>",
        ] {
            assert!(is_automated(prompt), "{prompt}");
        }
    }

    #[test]
    fn typed_text_is_not_automated() {
        for prompt in [
            "",
            "add a retry helper",
            // The desktop app puts its reminders ahead of what the user typed.
            "<system-reminder>\nLinked sessions now: none\n</system-reminder>\nYes, push and PR",
            "<bash-input>ls</bash-input>",
            "<task-notification> without an end",
            "why did I get <task-notification>x</task-notification>?",
        ] {
            assert!(!is_automated(prompt), "{prompt}");
        }
    }
}
