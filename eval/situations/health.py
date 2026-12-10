#!/usr/bin/env python3
"""Check run transcripts for harness faults that would skew an arm without failing the run.

Usage: health.py <out-dir>   (every transcript under it; exits 1 when any run has a problem)

`run.py` checks each run as it finishes and prints the problems on its status line.
"""
import json
import re
import sys
from pathlib import Path

LODESTONE = "mcp__lodestone__"
# Arms whose plugin adds a SessionStart reminder, and whether it must mention lodestone.
REMINDER = {"hook": True, "shipped": True, "remind": False}
# A result line's location: `path:line:col`.
LOCATION = re.compile(r"^(\S+?):\d+:\d+\s", re.M)


def uses_lodestone(arm: str) -> bool:
    return arm not in ("none", "remind")


def text(content) -> str:
    if isinstance(content, str):
        return content
    return "\n".join(c.get("text", "") for c in content or [] if isinstance(c, dict))


def issues(path: Path, arm: str) -> list[str]:
    """Problems in one run's transcript; empty when the run is healthy."""
    events = []
    for line in path.read_text().splitlines():
        try:
            events.append(json.loads(line))
        except json.JSONDecodeError:
            continue
    out = []
    init = next((e for e in events if e.get("subtype") == "init"), None)
    result = next((e for e in events if e.get("type") == "result"), None)
    if init is None:
        return ["no init event"]
    if result is None:
        out.append("no result")
    elif result.get("is_error"):
        out.append(f"run error: {str(result.get('result'))[:80]}")

    repo = Path(init.get("cwd", "."))
    servers = {s["name"]: s.get("status") for s in init.get("mcp_servers", [])}
    tools = [t for t in init.get("tools", []) if t.startswith(LODESTONE)]
    if uses_lodestone(arm):
        if servers.get("lodestone") != "connected":
            out.append(f"lodestone MCP {servers.get('lodestone', 'absent')}")
        if not tools:
            out.append("no lodestone tools")
    elif servers.get("lodestone") or tools:
        out.append("lodestone leaked into a control arm")

    reminders = [text(json.loads(e["output"])["hookSpecificOutput"].get("additionalContext"))
                 if (e.get("output") or "").startswith("{") else ""
                 for e in events if e.get("subtype") == "hook_response" and e.get("hook_event") == "SessionStart"]
    reminders = [r for r in reminders if r]
    if arm in REMINDER:
        if not reminders:
            out.append("no SessionStart reminder")
        elif REMINDER[arm] and not any("lodestone" in r for r in reminders):
            out.append("reminder does not mention lodestone")
    elif arm == "none" and reminders:
        out.append("reminder leaked into arm none")

    calls = {c["id"]: c["name"] for e in events if e.get("type") == "assistant"
             for c in e.get("message", {}).get("content", []) if c.get("type") == "tool_use"}
    for e in events:
        content = e.get("message", {}).get("content") if e.get("type") == "user" else None
        for c in content if isinstance(content, list) else []:
            if c.get("type") != "tool_result" or not calls.get(c.get("tool_use_id"), "").startswith(LODESTONE):
                continue
            body = text(c.get("content"))
            if c.get("is_error"):
                out.append(f"lodestone error: {body[:80]}")
                continue
            elsewhere = [p for p in LOCATION.findall(body) if not (repo / p).exists()]
            if elsewhere:
                out.append(f"lodestone result outside {repo.name}: {elsewhere[0]}")
    return list(dict.fromkeys(out))  # one line per kind of problem


def main() -> None:
    out = Path(sys.argv[1])
    bad = 0
    for path in sorted(out.rglob("*.jsonl")):
        found = issues(path, path.parent.name)
        if found:
            bad += 1
            print(f"{path.relative_to(out)}: {'; '.join(found)}")
    print(f"{bad} runs with problems")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
