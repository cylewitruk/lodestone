#!/usr/bin/env python3
"""Paired comparison of arms over tasks, with 95% bootstrap intervals over tasks: the difference
in success rate in percentage points (the mean over tasks of each task's success-rate
difference), and the change in cost, peak context and so on in percent (geometric mean over tasks
of each task's ratio).

`warm` is the cost with the first call's cache write priced as a cache read: one task inside a
session whose prompt prefix is already cached, where a headless run starts cold. Prices per token
are fitted from the runs' own reported costs. `peak` is the largest prompt the session's own model
saw, i.e. how much context the run ended up holding.

Usage: paired.py <out-dir> <situation> [<situation> ...] [--arms none,remind,shipped]

Free-form control tasks have no automatic grade (None); check those replies by hand.
"""
import argparse
import math
import random
import statistics
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from run import tasks  # noqa: E402
from score import grade, parse  # noqa: E402

PAIRS = [("shipped", "remind"), ("shipped", "none"), ("remind", "none"),
         ("tip", "shipped"), ("tip", "remind"), ("tip", "none")]
RATIOS = ["cost", "warm", "peak", "secs", "calls", "greps", "reads"]
KINDS = ["inputTokens", "cacheCreationInputTokens", "cacheReadInputTokens", "outputTokens"]


def mean(xs: list[float]) -> float:
    return sum(xs) / len(xs)


def boot(vals: list[float], n: int = 10000) -> tuple[float, float]:
    """95% bootstrap interval of the mean."""
    xs = sorted(mean([random.choice(vals) for _ in vals]) for _ in range(n))
    return xs[int(0.025 * n)], xs[int(0.975 * n)]


def solve(a: list[list[float]], b: list[float]) -> list[float]:
    """Solve a x = b by Gauss-Jordan elimination with partial pivoting."""
    n = len(b)
    m = [row[:] + [v] for row, v in zip(a, b)]
    for c in range(n):
        p = max(range(c, n), key=lambda r: abs(m[r][c]))
        m[c], m[p] = m[p], m[c]
        for r in range(n):
            if r != c:
                f = m[r][c] / m[c][c]
                m[r] = [x - f * y for x, y in zip(m[r], m[c])]
    return [m[i][n] / m[i][i] for i in range(n)]


def prices(runs: list[dict]) -> dict[str, dict[str, float]]:
    """Per model, the price of each token kind that occurs, by least squares over the runs'
    reported per-model costs (exact: the costs are computed from list prices)."""
    rows: dict[str, list] = {}
    for r in runs:
        for model, u in r["models"].items():
            rows.setdefault(model, []).append(([u.get(k, 0) for k in KINDS], u["costUSD"]))
    out = {}
    for model, rs in rows.items():
        used = [i for i in range(len(KINDS)) if any(x[i] for x, _ in rs)]
        a = [[sum(x[i] * x[j] for x, _ in rs) for j in used] for i in used]
        b = [sum(x[i] * y for x, y in rs) for i in used]
        out[model] = dict(zip((KINDS[i] for i in used), solve(a, b)))
    return out


def warm(r: dict, price: dict[str, dict[str, float]]) -> float:
    """The run's cost with its first call's cache write priced as a cache read."""
    main = max(r["models"], key=lambda m: r["models"][m]["costUSD"], default=None)
    p = price.get(main, {})
    return r["cost"] - r["first_write"] * (p.get(KINDS[1], 0) - p.get(KINDS[2], 0))


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("out", type=Path)
    ap.add_argument("situations", nargs="+")
    ap.add_argument("--arms", default="none,remind,shipped")
    args = ap.parse_args()
    arms = args.arms.split(",")
    pairs = [(a, b) for a, b in PAIRS if a in arms and b in arms]
    random.seed(1)

    runs: dict[tuple[str, str], dict[str, list[dict]]] = {}  # (situation, task) -> arm -> runs
    kind: dict[tuple[str, str], str] = {}
    positive: list[tuple[str, str]] = []
    for sit in args.situations:
        for t in tasks(sit):
            key = (sit, t["id"])
            kind[key] = t.get("situation", sit)
            if t.get("answers") or t.get("accept"):
                positive.append(key)
            for arm in arms:
                for p in sorted((args.out / sit / arm).glob(f"{t['id']}.r*.jsonl")):
                    r = parse(p)
                    r["correct"] = grade(sit, t, r["final"])
                    runs.setdefault(key, {}).setdefault(arm, []).append(r)
    controls = [k for k in kind if k not in positive]
    every_run = [r for by_arm in runs.values() for rs in by_arm.values() for r in rs]
    price = prices(every_run)
    for r in every_run:
        r["warm"] = warm(r, price)

    def of(key, arm) -> list[dict]:
        return runs.get(key, {}).get(arm, [])

    def acc(key, arm) -> float | None:
        rs = of(key, arm)
        return mean([bool(r["correct"]) for r in rs]) if rs else None

    print(f"tasks: {len(positive)} positive, {len(controls)} controls\n")
    print("| Positives correct | " + " | ".join(arms) + " |")
    print("| ---- " * (len(arms) + 1) + "|")
    groups: dict[str, list] = {"all": positive}
    for k in positive:
        groups.setdefault(k[0], []).append(k)
        groups.setdefault(kind[k], []).append(k)
    for g, ks in groups.items():
        cells = [f"{sum(bool(r['correct']) for k in ks for r in of(k, a))}/{sum(len(of(k, a)) for k in ks)}"
                 for a in arms]
        print(f"| {g} | " + " | ".join(cells) + " |")

    def diff(a, b, ks) -> str:
        d = [acc(k, a) - acc(k, b) for k in ks if acc(k, a) is not None and acc(k, b) is not None]
        lo, hi = boot(d)
        pts = lambda x: f"{round(100 * x):+d}"
        return (f"{pts(mean(d))} points [{pts(lo)}, {pts(hi)}] "
                f"({sum(x > 0 for x in d)} gained, {sum(x < 0 for x in d)} lost)")

    print()
    for a, b in pairs:
        print(f"{a} vs {b}: all {diff(a, b, positive)}")
        for sit in args.situations:
            print(f"    {sit}: {diff(a, b, [k for k in positive if k[0] == sit])}")

    print("\nControls (None = check by hand):")
    for k in controls:
        print(" ", k, {a: [r["correct"] for r in of(k, a)] for a in arms})

    def change(a, b, field) -> str:
        """Percent change a / b: geometric mean over tasks of the per-task mean ratio."""
        logs = []
        for k in kind:
            xa, xb = [r[field] for r in of(k, a)], [r[field] for r in of(k, b)]
            if xa and xb and mean(xa) > 0 and mean(xb) > 0:
                logs.append(math.log(mean(xa) / mean(xb)))
        lo, hi = boot(logs)
        pct = lambda x: f"{round(100 * (math.exp(x) - 1)):+d}%"
        return f"{pct(mean(logs))} [{pct(lo)}, {pct(hi)}]"

    print("\n| Change, paired over all tasks | " + " | ".join(f"{a} vs {b}" for a, b in pairs) + " |")
    print("| ---- " * (len(pairs) + 1) + "|")
    for f in RATIOS:
        print(f"| {f} | " + " | ".join(change(a, b, f) for a, b in pairs) + " |")

    def every(arm) -> list[dict]:
        return [r for k in kind for r in of(k, arm)]

    print("\n| Totals | " + " | ".join(arms) + " |")
    print("| ---- " * (len(arms) + 1) + "|")
    for label, fn in [
        ("runs", lambda rs: str(len(rs))),
        ("cost", lambda rs: f"${sum(r['cost'] for r in rs):.2f}"),
        ("warm-start cost", lambda rs: f"${sum(r['warm'] for r in rs):.2f}"),
        ("wall s", lambda rs: f"{sum(r['secs'] for r in rs):,.0f}"),
        ("median peak context", lambda rs: f"{statistics.median([r['peak'] for r in rs]) / 1000:.1f}k"),
        ("searched", lambda rs: f"{sum(r['searches'] > 0 for r in rs)}/{len(rs)}"),
        ("incomplete", lambda rs: str(sum(not r["complete"] for r in rs))),
    ]:
        print(f"| {label} | " + " | ".join(fn(every(a)) for a in arms) + " |")
    for a in arms:
        correct = sum(bool(r["correct"]) for k in positive for r in of(k, a))
        if correct:
            print(f"cost per correct answer, {a}: ${sum(r['cost'] for r in every(a)) / correct:.3f}")


if __name__ == "__main__":
    main()
