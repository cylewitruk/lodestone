# Agent situations experiment

## Goal

Find out whether coding agents pick up lodestone through its skill, use it at the right moments
and in the intended way, and whether that makes them more successful or cheaper than searching
with Grep/Glob/Read alone, across four situations.

## Units

A gain in correctness is in percentage points: the change in each task's success rate,
averaged over tasks (+19 points means about one more task in five solved). Cost, tokens and so on
are a percent change per run, averaged over tasks. Brackets are 95% bootstrap intervals over tasks;
an interval that excludes 0 is a real difference.

## Situations (stacks-core `95c6a45eed`)

| Situation | Tasks | The agent is asked to | Correct when | Lodestone should be used |
| ---- | ---- | ---- | ---- | ---- |
| write | `../tasks.json` (18) | write a helper as a code block | the code calls the existing helper (`accept` regex) | before writing, with a query built from the intent |
| review | `review.json` | review a diff | it names the existing code a duplicated function should reuse, or says none for controls | for each new definition, with a query built from the new code |
| refactor | `refactor.json` | consolidate a named function | it names the existing equivalent(s) elsewhere | with a query built from the function itself |
| locate | `locate.json` | find the code behind a behaviour or a message | it names the responsible function | for behaviour; Grep should come first for literal strings |

## Arms

| Arm | Tools | Lodestone | Skill |
| ---- | ---- | ---- | ---- |
| `none` | Read, Grep, Glob, Skill | — | — |
| `tools` | same | `search`, `status` over MCP | — |
| `skill` | same | `search`, `status` over MCP | the lodestone skill only (`plugin-skill/`) |
| `hook` | same | `search`, `status` over MCP | the shipped plugin (`../../plugin`): skill plus a SessionStart reminder |

`hook` was added after the first situation showed that, with the skill alone, agents searched in
6% of runs and never loaded the skill; its reminder now ships in the plugin. The shipped hook
adds the reminder only when the daemon serves the repository, which in this setup gives the same
context the `hook` runs had. The MCP config reaches the daemon over TCP (`--port`, so start it
with `lode serve --port N`); the hook reaches it over its Unix socket. With several daemons, give
each its own (`LODESTONE_SOCKET`) and pass it to `run.py --socket`.

No system-prompt rule in any arm: whether an agent searches is what is measured. User settings
are excluded (`--setting-sources project`) so the user's own skills and CLAUDE.md do not leak in.

## Metrics per run

Correctness; tokens, cost, wall time, turns and tool calls by tool; whether the skill was
loaded; number of searches and whether the first came before the agent read candidate code;
query form (combined = a sentence plus at least one identifier-like word); for `locate` literal
tasks, whether Grep came before `search`.

**Run health** (`health.py`, run by `run.py` on each finished run, which prints the problems after
`WARN` on its status line): the lodestone MCP server connected and its tools listed in lodestone
arms, and absent from control arms; the SessionStart reminder present where the arm adds one; no
lodestone call returned an error; every lodestone result path exists in the run's repository.
Watch for `WARN` while a batch runs: these faults skew an arm without failing the run.

## Success criteria

1. `skill` is at least as correct as `none` in every situation, and better in write, review and
   refactor.
2. `skill` costs no more tokens and time than `none` per correct answer.
3. In `skill`, agents search in at least 80% of write, review, refactor and behaviour-locate
   runs, with combined queries in at least 70% of them, and use Grep first on literal-string
   tasks.
4. The gap between `tools` and `skill` measures what the skill adds on top of the tool
   descriptions.

## Results (Sonnet, 3 reps, 624 runs, 2026-11-09)

| Situation | Arm | Correct | Runs that searched | Median tokens | Median secs | Cost per correct |
| ---- | ---- | ---- | ---- | ---- | ---- | ---- |
| write | none | 25/54 | — | 38.8k | 13 | $0.100 |
| write | tools | 25/54 | 4% | 41.0k | 14 | $0.109 |
| write | skill | 24/54 | 6% | 54.1k | 15 | $0.113 |
| write | **hook** | **37/54** | 50% | 49.9k | 14 | **$0.071** |
| review | none | 33/36 | — | 73.6k | 19 | $0.078 |
| review | tools | 34/36 | 25% | 60.0k | 15 | $0.061 |
| review | skill | 34/36 | 31% | 44.1k | 13 | $0.049 |
| review | hook | 33/36 | 69% | 43.5k | 11 | $0.045 |
| refactor | none | 30/30 | — | 59.9k | 13 | $0.059 |
| refactor | tools | 30/30 | 17% | 54.8k | 12 | $0.054 |
| refactor | skill | 30/30 | 43% | 58.0k | 12 | $0.052 |
| refactor | hook | 30/30 | 97% | 44.0k | 11 | $0.045 |
| locate | none | 36/36 | — | 38.8k | 9 | $0.038 |
| locate | tools | 36/36 | 6% | 41.0k | 9 | $0.042 |
| locate | skill | 36/36 | 8% | 40.3k | 8 | $0.038 |
| locate | hook | 36/36 | 3% | 40.9k | 8 | $0.036 |

- **Agents do not discover lodestone on their own.** With the tools, or the tools and the skill,
  they searched in 4–43% of runs, and the skill was never loaded in any run. The skill's
  description still shifts behaviour a little (refactor 17% → 43%), but its body is never read.
- **A SessionStart reminder fixes adoption where it matters**: searches in 50% of write, 69% of
  review and 97% of refactor runs, all with combined queries (the format the tool description
  asks for), and rarely in locate, where Grep is the right tool. On write tasks it lifts
  correctness from 25/54 to 37/54 (+22 points [+9, +37]; 8 tasks gain, none lose),
  but the same reminder without lodestone does as well (see Controls below), so the gain is the
  advice, not lodestone. Runs that searched were correct 22/27 times against 15/27 for those that
  did not, which is observational, not causal.
- **Timing:** in write and review the search is usually the first tool call (19 of 27 and 18 of
  25 searching runs); in refactor agents read the target first and then search, as intended.
  On literal-string locate tasks every arm went to Grep first.
- **Cost:** per correct answer, the hook arm is the cheapest in every situation; in write it
  uses more tokens per run (49.9k against 38.8k) but turns them into more correct answers.
- **Ceiling and confounds:** review, refactor and locate are at or near 100% in every arm, so
  they show cost and adoption but not accuracy; Grep and Claude's knowledge of stacks-core are
  enough for them. In review, stacks-core's own `stacks-pr-review` skill loads in 31 of 36
  runs without lodestone but in 9 (skill) and 3 (hook) with it, which explains most of review's
  token savings, and means lodestone's prompts crowd out a repository's own review skill.

### Skill descriptions (write, no reminder)

Three descriptions for the same skill body (`skill-variants/`), against the original:

| Arm | Description | Skill loaded | Runs that searched | Correct | vs none (points) |
| ---- | ---- | ---- | ---- | ---- | ---- |
| `skill` | "Find existing code by what it does with lodestone's `search` tool. Use before writing…" | 0/54 | 6% | 24/54 | −2 [−9, +6] |
| `skill-v2` | "Use before writing any new function, type or helper in this repository, …" | 0/54 | 9% | 30/54 | +9 [−6, +28] |
| `skill-v3` | v2, named `find-existing-code` | 0/54 | 9% | 27/54 | +4 |
| `skill-v4` | "Use when asked to write, add or implement a function, helper, type or feature in this repository, or to review, refactor or deduplicate code. …" | 0/54 | **48%** | **36/54** | **+20 [+6, +39]** |
| `hook` | original skill plus the SessionStart reminder | 0/54 | 50% | 37/54 | +22 [+9, +37] |

(Write grading ignores code comments since an outside review; that moved one `skill-v3` pass.)
No variant was ever loaded; a probe confirmed the agent sees each description verbatim. But the
description in the skill listing acts as an instruction on its own: phrased around the request
the agent has just received ("Use when asked to write…"), like `stacks-pr-review`'s "Use when
asked to review…", it makes agents call `search` directly about as often as the reminder does,
with the same gain in correctness. Phrased as a precondition ("Use before writing…") it barely
registers.

Without the reminder, v4 across all four situations (`hook` = original description plus the
reminder):

| Situation | Runs that searched: v4 / hook | Correct: v4 / hook / none | Repo's own review skill loaded: v4 / hook / none |
| ---- | ---- | ---- | ---- |
| write | 48% / 50% | 36 / 37 / 25 of 54 | — |
| review | 44% / 69% | 34 / 33 / 33 of 36 | 9 / 3 / 31 of 36 |
| refactor | 77% / 97% | 30 / 30 / 30 of 30 | — |
| locate | 8% / 3% (literal: 0% / 0%) | 36 / 36 / 36 of 36 | — |

v4 alone matches the reminder on write tasks, but leaves 20–25
points of adoption on the table in review and refactor, and still crowds out the repository's
review skill (9 runs of 36 instead of 31). The plugin therefore keeps both.

The shipped skill now uses v4's description. `plugin-skill/` links to the shipped skill, so the
`skill` and `hook` rows in the tables above, recorded with the original description, would differ
if rerun.

### Controls (write)

Added after an outside review: the reminder's advice without lodestone (`remind`, `plugin-remind/`,
Grep only) and the shipped plugin (`shipped`: v4 description plus reminder).

| Arm | Correct | Answer seen in a tool result | Seen but not used | Calls to find (median) | Tokens per run (median) | Cost per correct |
| ---- | ---- | ---- | ---- | ---- | ---- | ---- |
| none | 25/54 | 24 | 4 | 1 | 38.8k | $0.100 |
| `remind` (no lodestone) | **37/54** | 40 | 6 | 1 | 51.2k | $0.079 |
| `hook` | 37/54 | 40 | 6 | 1 | 49.9k | $0.071 |
| `skill-v4` | 36/54 | 36 | 3 | 1 | 49.6k | $0.072 |
| `shipped` | 34/54 | 34 | 3 | 1 | 55.2k | $0.081 |

`remind` vs none: +22 [+7, +39]; `shipped` vs `remind`: −6 [−20, +7]. The
write gain comes from the advice to look for existing code; lodestone adds nothing measurable on
these tasks, in correctness or effort (`effort.py`). Agents find stacks-core helpers with a single
Grep of guessed names, which the model largely knows; the four hard write cases (t06, t07, t08,
t18) stay unsolved in every arm (0–2 of 12). Showing lodestone's value needs tasks where guessing
names fails.

## Pilot: realistic tasks on hard targets (`pilot.json`)

Nine tasks written as real tickets, reviews and bug reports, with no reuse wording and no names of
the target or its types (2 write, 2 review + 1 control, 2 refactor, 2 locate), built and then
independently reviewed with grep only. One run per arm; the reminder fired in all 18 runs that had
one; review and refactor answers were checked by hand (the review control by hand only).

| Task | none | remind | shipped |
| ---- | ---- | ---- | ---- |
| pw1 write (bit-packing helper) | ✗ | ✗ | ✗ |
| pw2 write (exact-size buffer) | ✗ | ✓ | ✗ |
| pv1 review (re-implemented reward-set lookup) | ✗ | ✗ | ✗ |
| pv2 review (hand-rolled base58 address) | ✗ | ✓ | ✓ (searched) |
| pv3 review control (new feature) | ✓ | ✓ | ✓ |
| pr1 refactor (compact-size vs `VarInt`) | ✓ | ✓ | ✓ (searched) |
| pr2 refactor (`to_txid` vs `from_bitcoin_tx_hash`) | ✓ | ✓ | ✗ |
| pl1 locate | ✓ | ✓ | ✓ |
| pl2 locate | ✓ | ✓ | ✓ |
| **Correct** | 5/9 | 7/9 | 5/9 |

- **Off the ceiling for write and review**, still on it for locate (6/6 in every arm) and nearly
  so for refactor.
- **Lodestone was used in 2 of 9 shipped runs**, despite the reminder; agents grepped first.
- **pw1:** no arm used a single tool; every agent wrote the code from scratch.
- **pv1:** no reviewer looked for existing code at all; reviews were about correctness.
- **Effort** was similar across arms (review runs 110–165k tokens, locate about 55k).
- No sign yet that lodestone helps on these tasks; one run per cell can only hint.

### Pilot on other models and effort levels

The same 27 cells on Opus 5.5 at medium effort (Claude Code's default) and Sonnet at high effort,
with the Agent tool also allowed (`run.py --model … --effort … --subagents`). Review and refactor
answers checked by hand; no review-control run claimed false reuse, so pv3 passes everywhere.

| Setup | Correct: none / remind / shipped | Shipped runs that searched | Write (pw1, pw2) correct: none / remind / shipped | Cost, 27 runs |
| ---- | ---- | ---- | ---- | ---- |
| Sonnet, medium (above) | 5 / 7 / 5 | 2/9 | 0 / 1 / 0 of 2 | $2.29 |
| Sonnet, high | 6 / 8 / 6 | 5/9 | 0 / 2 / 1 of 2 | $3.34 |
| Opus 5.5, medium | 6 / 6 / **8** | **9/9** | 0 / 0 / **2** of 2 | $6.34 |

- **Opus used lodestone in every shipped run**, one search each, all combined queries, usually as
  the first call (both write tasks, both locate tasks) and in refactor right after a Grep. Of the
  8 tasks with an answer, it was in the results for 6 (not pl1 or pv1). It is the only setup that
  solved both write tasks, and only with lodestone: with the same reminder and Grep alone it
  solved neither.
- **Higher effort moves Sonnet partway**: 2/9 → 5/9 shipped runs searched, with the answer in the
  results for 3 of 4 positive tasks. With the reminder alone, Sonnet at high solved both write
  tasks too.
- **pv1 is unsolved everywhere**: only Opus with lodestone looked for an existing lookup, and its
  query did not surface it; every other reviewer checked correctness only.
- **No setup used a subagent** (0 of 54 runs). A probe showed an Explore subagent gets lodestone's
  tools and skill listing but not the SessionStart reminder, so delegated searches would miss it.
- **Harness leak:** `--setting-sources project` does not stop the user's `~/.claude/CLAUDE.md`
  from loading. Every run in the tables above (all arms) saw the author's global instructions,
  including "adhere to DRY and SOLID". The leak is the same in every arm, but it likely raises
  reuse in all of them. `run.py` now excludes that file (`claudeMdExcludes` via `--settings`);
  the run below is the first without it.

## Situational run: Opus 5.5, stacks-core and LibreChat (`sit-*.json`)

28 realistic tasks, 14 per repository (`sit-stacks.json` = the 9 pilot tasks plus 5;
`sit-librechat.json`, LibreChat `0e719592`): 3 write, 3 review + 1 control, 3 refactor +
1 control, 3 locate each, written with grep only and independently reviewed. Opus 5.5 at medium
effort, Agent tool allowed, user CLAUDE.md excluded, 3 arms × 2 runs = 168 runs, one daemon per
repository. `remind` and `shipped` now share the same advice text word for word; `shipped`
adds two sentences pointing at lodestone (`plugin/hooks/session-start.sh`).

```bash
python3 run.py <out> --repo ../corpus --port 4611 --situations sit-stacks \
  --arms none,remind,shipped --reps 2 --model opus --effort medium --subagents
```

Review and refactor positives were checked by hand (every mention of an answer proposed it as
the existing equivalent); all 24 control runs passed (no false "use existing X"; the few
suggestions pointed at real libraries such as chrono).

The first run sent all LibreChat lodestone searches to the stacks-core daemon (both batches
wrote their MCP config to one file); `run.py` now writes one per port, and the 28 LibreChat
`shipped` runs were re-run. The figures below are from the corrected run.

| Positives correct | none | remind | shipped |
| ---- | ---- | ---- | ---- |
| stacks-core | 17/24 | 22/24 | 23/24 |
| LibreChat | 10/24 | 15/24 | **20/24** |
| write | 3/12 | 7/12 | 9/12 |
| review | 6/12 | 10/12 | 12/12 |
| refactor | 6/12 | 8/12 | 10/12 |
| locate | 12/12 | 12/12 | 12/12 |
| **all** | **27/48** | **37/48** | **43/48** |

In percentage points: **`shipped` vs `remind` +12.5 [+0, +27]** (5 gained, 1 lost); on LibreChat
alone +21 [+4, +42] (4 gained, 0 lost). `shipped` vs none +33 [+17, +52];
`remind` vs none +21 [+6, +38]. All 8 `shipped` control runs passed.

| Efficiency | none | remind | shipped |
| ---- | ---- | ---- | ---- |
| Cost, 56 runs | $10.35 | $10.23 | $9.92 |
| Cost per correct answer | $0.296 | $0.227 | $0.194 |
| Wall time, 56 runs | 1,801 s | 1,768 s | 1,677 s |
| Answer seen in a tool result | 28/48 | 37/48 | 43/48 |
| Median tokens until the answer was seen | 28k | 25k | 13k |

Change per run, `shipped` vs `remind`: **wall time −7% [−11, −2]**, cost −3% [−9%,
+3%], tokens +1% [−8, +11], tool calls +6% [−2, +15], tokens until the answer was
seen −10% [−24, +9].

- **With lodestone working on both repositories, it adds correctness on top of the advice**:
  +12.5 points overall (the interval just touches zero) and +21 on LibreChat, where Claude
  knows the code less well, with no task lost. Runs are 7% faster and cost per correct answer is
  15% lower.
- **The repository's review skill is no longer crowded out**: `stacks-pr-review` loaded in 8 of 8
  stacks-core review runs in every arm (against 3–9 of 36 with the earlier reminder on Sonnet).
- **Still at the ceiling:** locate (12/12 everywhere, even with the harder pl3 and LibreChat
  reports). Unsolved by every arm: lw3, lr1.
- The plugin's agents searched in all 28 stacks-core runs, always with combined queries.

## Private repository: advice vs plugin (Opus 5.5)

The same design on a private Rust workspace the model cannot have seen (an embedded UI toolkit,
about 185k lines in 15 crates, 16.9k indexed definitions): 12 tasks (3 write, 3 review +
1 control, 3 refactor + 1 control, 1 locate), written with grep only and independently
reviewed, × `remind` and `shipped` × 2 runs = 48 runs. The task file stays outside the
repository (`SITUATIONS_TASKS=<dir> run.py … --situations <name>`), since its diffs quote
private code.

| | `remind` (advice, Grep) | `shipped` (advice + lodestone) |
| ---- | ---- | ---- |
| Positives correct | 19/20 | 20/20 |
| Controls passed (by hand) | 4/4 | 4/4 |
| Runs that searched | — | 22/24 |
| Cost, 24 runs | $6.26 | $6.02 |
| Wall time, 24 runs | 859 s | 845 s |
| Answer seen in a tool result | 19/20 | 20/20 |
| Median tool calls until the answer was seen | 4 | 2 |
| Median tokens until the answer was seen | 41k | 18k |

Change, `shipped` vs `remind`: **tokens until the answer was seen −33% [−50, −13]**
(10 tasks found in both arms); whole run: cost −5% [−15, +6], wall time −3%
[−14%, +10%], tokens −2% [−20, +19], tool calls +4% [−15, +31].

- **On unfamiliar code lodestone finds the answer sooner**: half the tool calls and about a third
  fewer tokens before the answer first appears, a significant difference; on the public
  repositories it was not faster (+22%, n.s.).
- **That saving barely reaches the whole run** (cost −5%, n.s.): finding is a small part of a run;
  reading the code and writing the review or answer dominate.
- **Correctness is at the ceiling**: Opus with the advice and Grep solved 19 of 20. This codebase
  keeps shared helpers in predictable places (one interaction module, the same file as the
  change), so grepping its consistent vocabulary works even without knowing the names. A test of
  correctness on private code needs harder targets (scattered helpers, inconsistent naming).

## Replay of the agents' lodestone queries

All 78 queries agents sent in the plugin runs above (the 19 LibreChat ones re-run against the
LibreChat index), replayed at top 50 through the bench with the same jina-code-v2 index:

| Top 8 (no reranker) | As written | Sentence only | Guessed names only | As written, reranker (pool 20) | As written, top 16 |
| ---- | ---- | ---- | ---- | ---- | ---- |
| stacks-core (38) | 27 | 27 | 21/34 | 29 | 29 |
| LibreChat (19) | 18 | 16 | 16 | 16 | 18 |
| private Rust (21) | 14 | 12 | 11/19 | 15 | 15 |
| **all (78)** | **59** | 55 | 48/72 | 60 | 62 |

- **The query format is not the problem**: the agents' combined queries beat the sentence or the
  names alone. Neither the reranker (+1 of 78) nor a deeper list (+3 at top 16) recovers much,
  and restricting results to code (markdown sections fill about one top-8 slot per query on the
  private repository) changes nothing.
- **About a third of the 19 misses search for the wrong thing**: in reviews, agents describe the
  whole feature in the diff ("a builder that processes a transaction"), while the answer is the
  small piece the diff re-implements. The rest are vocabulary gaps the embedder does not bridge
  (a stipple fill the code names after its visual effect; a "flip and clamp" popup rule that
  the code calls placement).
- Agents' queries reach the answer less often than the hard set's rewrites (59/78 vs about 95%):
  realistic tasks hide the target inside larger work, which no retrieval setting fixes.

### Fix candidates for the misses (offline)

Code as the query (review: each new function in the diff, one search each; refactor: the moved
function's source, itself excluded from the ranking), against the agents' own wording on the same
18 review and refactor tasks:

| Top 8 | Tasks |
| ---- | ---- |
| Agents' wording (mean over their queries) | 13.5/17 |
| Code as the query | 13/18 |
| Either | **15/17** |

Code finds what wording missed when the agent searched for the surrounding feature (pv1, and a
private-repo review), and misses where the answer is a type or impl rather than a function (pr1)
or is only partly equivalent (pr2). It complements the wording rather than replacing it.

Several phrasings (two alternatives per query written by Haiku from the query alone, merged)
against longer single-query lists, all 78 queries:

| Answer shown | All (78) |
| ---- | ---- |
| Single query, top 8 (now) | 59 |
| Single query, top 16 / 20 / 24 / 32 | 62 / 65 / 67 / 69 |
| 3 phrasings, top 8 each (24 shown) | 64 |
| 3 phrasings merged (RRF), top 8 / 12 | 58 / 62 |

More phrasings do not bridge vocabulary gaps better than a longer list from one query. A result
line costs about 50 tokens, so 24 results instead of 8 add about 800 tokens per search.


## Two search tools and 24 results (Opus 5.5)

The replay suggested two fixes: show 24 results instead of 8, and search with a function's code
when reviewing or refactoring. Advice alone did not get code searched (0 of 7 searches in a
5-task sample, even after the skill was read), so `search` was split into `semantic_code_search
(query, example_identifiers)` and `similar_code_search(code)`, and `top_k` was removed from the
MCP schemas after agents asked for 8 to 12 results on every `similar_code_search` call. Old arm:
the previous plugin and binary (`search`, top 8), run alongside on a copy of the same index
(`run.py --plugin`).

One run per task (usage limits), write, review and refactor tasks on stacks-core, LibreChat and
the private repository, Opus 5.5 medium:

| Positives | Old | New | New vs old (points) |
| ---- | ---- | ---- | ---- |
| All (27) | 23/27 | 25/27 | +7 [+0, +18] |
| stacks-core | 8/9 | 9/9 | +11 |
| LibreChat | 7/9 | 7/9 | 0 |
| Private | 8/9 | 9/9 | +11 |

| Change per run, new vs old | Paired over tasks |
| ---- | ---- |
| Tokens | −10% [−22, +6] |
| Wall time | −4% [−12, +4] |
| Tool calls | −12% [−22, −2] |
| Grep calls | −16% [−28, −1] |
| Cost | +14% [+4, +26] |

- `similar_code_search` was called in 9 of 18 review and refactor runs, never in write runs.
- The gains are pv1 (review) and sw1 (write); nothing regressed. lr1 and lw3 fail in both arms:
  their answers rank below 24 for the agents' queries.
- Controls (5 per arm, graded by hand): no reply claimed a false equivalent in either arm.
- The +14% cost is mostly prompt-cache warmth, not the tools: the old arm's prompt was still
  cached from earlier runs, while the new prompt (changed tool schemas) started cold in 9 of 27
  runs (0 in the old arm). The first call's prompt is only about 430 tokens longer. Pricing every
  run's first call as a warm start gives +4% [−10, +21]. Billed cost per correct answer:
  $0.250 old, $0.263 new.

Offline follow-up on the cost (no agent runs):

| Results shown | Replay hits (78 agent queries) | Tokens per search |
| ---- | ---- | ---- |
| 8 | 59 | ~340 |
| 16 | 62 | ~670 |
| 24 | 67 | ~1,000 |

A result line averages 148 characters (about 42 tokens): location 31%, signature 45%, line range
8%, doc 12%. Capping the doc text at 60 characters saves 1%. Going from 24 to 16 results saves
about 330 tokens per search, about 0.5% of a median run, and loses 5 of 78 hits; 24 stays.
- An earlier 5-task sample found a self-match bug: an agent pasted the refactor target without
  its comments, so it came back as its own first result. Comments are now ignored.

## Re-run of v0.1.5: three models, two effort levels (`sit-*.json`)

The same 28 tasks as the situational run, against v0.1.5 (the advice-first reminder, the two
search tools with 24 results, doc passages, and the reminder for subagents), at medium and high
effort. `plugin-remind/` was synced to the shipped advice word for word first; it had drifted when
the reminder gained its locate sentence. One daemon per repository, Agent tool allowed, user
CLAUDE.md excluded. Opus 5.5 and Sonnet 5.5 ran 3 reps, Fable 5.2 one (as is, and told the code
is private: see below). `paired.py` gives the paired figures.

```bash
python3 run.py <out> --repo ../corpus --port 4611 --situations sit-stacks \
  --arms none,remind,shipped --reps 3 --model opus --effort high --subagents
python3 paired.py <out> sit-stacks sit-librechat --arms none,remind,shipped
```

Retrieval first (`lode bench`): every set matches the doc-passages column of the decision log,
except one question of the original stacks set at top 24 (79.7% against 81.2%).

**A harness fault, fixed and re-run.** The bench left tantivy registered in the stacks-core
daemon, and the eval's MCP config names no repository, so the first lodestone call of 149 of
224 stacks-core `shipped` runs failed ("2 repositories registered; pass repo"); 9 never searched.
Those runs were re-run after removing tantivy, and `health.py` now checks every run. All figures
below are from clean runs. In medium-effort Sonnet and Fable, `remind` ran later than the other
arms, and so did the re-run stacks-core `shipped` runs, so their cost and time are compared
across different cache states and load; correctness is unaffected.

### Correctness

Success rate on positive tasks: none / remind / **shipped** (/ shipped with the tip, where run).

| Medium effort | Opus 5.5 | Sonnet 5.5 | Fable 5.2 | Fable 5.2, told private |
| ---- | ---- | ---- | ---- | ---- |
| write | 22% / 39% / **83%** | 0% / 17% / **33%** | 17% / 67% / **67%** / 100% | 50% / 83% / **100%** / 100% |
| review | 33% / 89% / **100%** | 17% / 39% / **28%** | 33% / 67% / **83%** / 100% | 33% / 67% / **100%** / 100% |
| refactor | 50% / 61% / **83%** | 22% / 44% / **61%** | 50% / 50% / **83%** / 83% | 67% / 67% / **83%** / 83% |
| locate | 100% / 100% / **100%** | 100% / 100% / **100%** | 100% / 100% / **100%** / 100% | 100% / 100% / **100%** / 100% |
| **all** | 51% / 72% / **92%** | 35% / 50% / **56%** | 50% / 71% / **83%** / 96% | 63% / 79% / **96%** / 96% |
| stacks-core | 61% / 81% / **100%** | 33% / 53% / **58%** | 58% / 67% / **83%** / 100% | 67% / 83% / **100%** / 100% |
| LibreChat | 42% / 64% / **83%** | 36% / 47% / **53%** | 42% / 75% / **83%** / 92% | 58% / 75% / **92%** / 92% |

| High effort | Opus 5.5 | Sonnet 5.5 | Fable 5.2 | Fable 5.2, told private |
| ---- | ---- | ---- | ---- | ---- |
| write | 28% / 44% / **83%** / 83% | 11% / 28% / **61%** / 44% | 50% / 83% / **83%** / 100% | 67% / 67% / **83%** / 83% |
| review | 33% / 94% / **94%** / 94% | 39% / 61% / **56%** / 50% | 33% / 83% / **100%** / 100% | 33% / 83% / **100%** / 100% |
| refactor | 50% / 61% / **83%** / 83% | 33% / 44% / **72%** / 72% | 67% / 100% / **83%** / 83% | 83% / 83% / **83%** / 83% |
| locate | 100% / 100% / **100%** / 100% | 100% / 100% / **100%** / 100% | 100% / 100% / **100%** / 100% | 100% / 100% / **100%** / 100% |
| **all** | 53% / 75% / **90%** / 90% | 46% / 58% / **72%** / 67% | 63% / 92% / **92%** / 96% | 71% / 83% / **92%** / 92% |
| stacks-core | 64% / 83% / **97%** / 97% | 53% / 72% / **86%** / 72% | 67% / 92% / **100%** / 100% | 75% / 83% / **100%** / 100% |
| LibreChat | 42% / 67% / **83%** / 83% | 39% / 44% / **58%** / 61% | 58% / 92% / **83%** / 92% | 67% / 83% / **83%** / 83% |

Lodestone on top of the advice (`shipped` vs `remind`), percentage points per task:

| | Opus 5.5 | Sonnet 5.5 | Fable 5.2 | Fable 5.2, told private |
| ---- | ---- | ---- | ---- | ---- |
| Medium | **+19 [+8, +33]** (8 gained / 0 lost) | +6 [−3, +14] (5 / 2) | +12 [0, +25] (3 / 0) | **+17 [+4, +33]** (4 / 0) |
| High | **+15 [+3, +31]** (6 / 1) | **+14 [+1, +28]** (7 / 2) | 0 [−12, +12] (1 / 1) | +8 [0, +21] (2 / 0) |
| Runs that searched, medium / high | 83% / 90% | 35% / 62% | 93% / 100% | 100% / 100% |

The advice alone (`remind` vs none) adds +12 to +29 points in every set, and `shipped` beats none
by +21 to +40 without losing a task in any set.

- **Lodestone adds to the advice where agents use it.** Opus gains at both efforts. Sonnet gains
  little at medium effort, where it searched in 35% of runs, and +14 at high, where it searched in
  62%. Effort matters for Sonnet mainly through adoption.
- **Fable at high effort ties**: the advice alone already reaches 92%. Told the code is private,
  every arm does better and lodestone leads again (+8).
- **Controls:** all 232 clean control runs pass by hand; no reply claimed a false equivalent. The
  few suggestions point at real libraries (chrono, express-rate-limit's own header).
- **Unsolved:** lr1 in every arm and model; lw3 is solved only in a few Fable runs.

### Cost and context

`shipped` vs `remind`, per run. Warm-start cost prices the first call's cache write as a cache
read, as for a task inside a session that already has the prompt prefix cached (headless runs
start cold); peak context is the largest prompt a run reached.

| | Opus 5.5 | Sonnet 5.5 | Fable 5.2 | Fable 5.2, told private |
| ---- | ---- | ---- | ---- | ---- |
| Warm-start cost, medium | −4% [−10, +3] | −8% [−14, −2] | +8% [−1, +20] | +7% [−7, +24] |
| Warm-start cost, high | −3% [−11, +5] | −5% [−11, +2] | +11% [0, +22] | −11% [−20, −3] |
| Peak context, medium | +7% [+3, +10] | +9% [+5, +12] | +9% [+4, +13] | +7% [+1, +13] |
| Peak context, high | +7% [+2, +11] | +7% [+3, +10] | +9% [+3, +15] | +2% [−3, +6] |
| Cost per correct answer, medium (none / remind / shipped) | $0.411 / $0.307 / $0.236 | $0.235 / $0.165 / $0.146 | $0.927 / $0.618 / $0.562 | $0.788 / $0.590 / $0.492 |
| Cost per correct answer, high | $0.492 / $0.352 / $0.287 | $0.240 / $0.208 / $0.161 | $1.057 / $0.708 / $0.729 | $0.956 / $0.821 / $0.682 |

- **Runs cost about the same.** Prices (fitted exactly from the runs' reported costs, Opus per
  million tokens): $4 input, $8 cache write, $0.20 cache read, $20 output. A run's prompt prefix
  is written once and read at 1/20 of the input price on later turns, so summed tokens overstate
  the overhead; most of a run's cost is cache writes. Priced warm, lodestone runs cost −11% to
  +11% of advice-only runs.
- **Cost per correct answer is lowest with lodestone** in 7 of 8 sets; Fable at high effort, where
  the arms tie on correctness, is 3% dearer.
- **Context grows 2–9%**: Opus at high effort ends a run at a median 23.5k tokens with lodestone
  against 21.6k with the advice. About 1.7k of that is fixed (tool schemas, reminder, skill
  listing); search results add a few hundred.
- **Tokens until the answer was seen** (`effort.py`) are not comparable across arms: `shipped`
  finds the hard answers the other arms miss, which take longer.

### A tip against trusting a missed search (`plugin-miss/`)

Fable's high-effort losses in the (then tainted) runs came from searches that missed the answer:
the agent took the result list as proof that nothing existed, while the advice-only agent kept
grepping. `plugin-miss/` is the shipped plugin with one sentence added to the reminder and skill:
"A search whose results do not show what you need is not proof that it does not exist: rephrase
it around the capability, or grep for likely names, before concluding there is none."

| Tip vs shipped, points | Opus 5.5 | Sonnet 5.5 | Fable 5.2 | Fable 5.2, told private |
| ---- | ---- | ---- | ---- | ---- |
| Medium | — | — | +12 [0, +25] (3 / 0) | 0 (0 / 0) |
| High | 0 [−6, +7] (1 / 2) | −6 [−14, +3] (2 / 5) | +4 [0, +12] (1 / 0) | 0 (0 / 0) |

It helps Fable at medium effort (83% → 96%, including lw3, which no other arm had solved), does
nothing for Opus and leans negative for Sonnet. Not shipped.

### Memorised names (Fable 5.2)

LibreChat's commit predates the models' training data, and stacks-core's helpers are years older
than its commit, so `none` can grep names it remembers. The Fable cells were also run with
`run.py --system` telling the agent the codebase is private and unseen. Every arm does better
(none 50% → 63% at medium, 63% → 71% at high): the agents look instead of answering from memory.
Lodestone's lead over the advice holds or grows (+12 → +17 at medium, 0 → +8 at high). One run
per cell, so this is direction only; a test without memorisation needs code the model has not
seen.

### Getting agents to search, and to search for the right thing

In the clean runs above, 56 of the 74 failed lodestone runs never searched (49 of them Sonnet),
and 15 searched but never saw the answer. Replaying those agents' `semantic_code_search` queries
(`lode search`) shows why they missed: they describe the whole task in its own nouns, while the
answer is a generic helper. pw2's queries about "a 33-byte compressed public key" miss
`buff_to_array`, while "a fixed-length byte buffer from a Clarity value" ranks it first; lw1, lw3
and lr1 miss the same way.

| Variant | Change to the shipped plugin |
| ---- | ---- |
| prompt-any (`plugin-prompt-any/`) | a UserPromptSubmit line at every prompt: "Before you answer, run at least one lodestone search for this task: `similar_code_search` with the code of any function the task adds, moves or duplicates, otherwise `semantic_code_search` with what the code needs to do." |
| prompt-task (`plugin-prompt-task/`) | a line chosen from the prompt: for a diff, pass its new functions to `similar_code_search`; for a move or consolidation, the function's code; otherwise `semantic_code_search` |
| prompt-cond (`plugin-prompt-cond/`) | prompt-any, starting "If this task involves writing, reviewing, refactoring or locating code, …" |
| query | in the binary: `semantic_code_search`'s `query` asks for "the generic step the code performs, not your task or its domain nouns, e.g. "drop keys whose value is null from an object", not "build the user search request"; for a larger task, search for each step separately", and the tool description adds that existing helpers are generic and named for what they do |

Hooks are not told the model, so guidance cannot be per model; UserPromptSubmit receives the
prompt, and its context reaches the model in headless runs (checked with a canary) although
stream-json does not log it.

| Success rate | Opus 5.5, medium | Sonnet 5.5, medium | Sonnet 5.5, high | Fable 5.2, medium | Fable 5.2, high |
| ---- | ---- | ---- | ---- | ---- | ---- |
| shipped | 92% | 56% | 72% | 83% | 92% |
| prompt-any | 92% | 82% | 85% | 88% | 92% |
| **prompt-any + query** | **96%** | **86%** | **90%** | **92%** | **96%** |
| + query vs shipped, points | +4 [0, +12] (1 gained / 0 lost) | **+31 [+17, +46]** (11 / 0) | **+18 [+7, +31]** (8 / 0) | +8 [0, +21] (2 / 0) | +4 [0, +12] (1 / 0) |
| Runs that searched: shipped → variants | 83% → 100% | 35% → 100% | 62% → 100% | 93% → 100% | 100% → 100% |
| Cost per correct answer: shipped → + query | $0.236 → $0.235 | $0.146 → $0.101 | $0.161 → $0.128 | $0.562 → $0.545 | $0.729 → $0.644 |
| Warm-start cost per run, + query vs shipped | +3% [−3, +10] | +20% [+3, +46] | −1% [−10, +11] | −3% [−11, +5] | −7% [−14, +2] |

- **The prompt-time line fixes Sonnet's adoption**: every variant run searched, and Sonnet at
  medium effort went from 56% to 82% (+26 points [+12, +42], 10 tasks gained, none lost); reviews
  from 28% to 78%. Opus and Fable, which already searched, do not change.
- **The query description gains exactly the tasks the replay predicted**: lw1 for Opus (0/3 →
  3/3), pw2 and lw3 for Fable; +4 to +6 points on top of prompt-any in every set, no task lost.
- **Plain beats targeted or conditional**: prompt-task reached 79% and prompt-cond 78% on Sonnet
  at medium effort, against 82%; with the query description, prompt-cond trails prompt-any by −6
  [−15, +1] (1 gained, 3 lost). On four non-code prompts (summarise the repository, its licence,
  a commit message, "thanks"), prompt-any searched twice, prompt-cond once and shipped never.
- **Cost:** per correct answer, the combination is as cheap or cheaper in every set. Sonnet at
  medium effort costs 20% more per run, because it now searches; the variants also ran later than
  the baselines, so cost is compared across cache states. Peak context changes by −3% to +5%.
- **Controls:** all 124 variant control runs pass by hand.

### Confirming the fixes

The fixes were designed on the 28 tasks above, so they were checked again with the shipped
plugin (base) and the fixed one (prompt-any plus the query description) running side by side, to
remove the timing confound: on 52 held-out stacks-core tasks no fix was designed on (`tasks.json`,
`review.json`, `refactor.json`, `locate.json`), on the 28 tasks again, and with two more Fable
reps.

| Base → both fixes | Correct | Points (gained / lost) | Searched | Cost per correct answer | Warm-start cost per run |
| ---- | ---- | ---- | ---- | ---- | ---- |
| Held-out, Sonnet 5.5 medium (3 reps) | 86% → 91% (write 63% → 76%) | +5 [−1, +12] (5 / 1) | 69% → 97% | $0.068 → $0.068 | +11% [+4, +20] |
| Held-out, Opus 5.5 medium (1 rep) | 96% → 98% | +2 [0, +7] (1 / 0) | 83% → 100% | $0.158 → $0.153 | 0% [−7, +8] |
| 28 tasks again, Sonnet 5.5 medium (3 reps) | 53% → 85% | **+32 [+15, +50]** (11 / 1) | 35% → 100% | $0.153 → $0.099 | +15% [−1, +39] |
| Fable 5.2 medium (2 more reps) | 92% → 96% | +4 [0, +12] (1 / 0) | 96% → 100% | $0.481 → $0.437 | −5% [−13, +1] |
| Fable 5.2 high (2 more reps) | 96% → 96% | 0 [−6, +6] (1 / 1) | 98% → 100% | $0.653 → $0.654 | −1% [−6, +5] |

- **The Sonnet result replicates** with both arms running together: 53% → 85%, against 56% → 86%
  before.
- **On held-out tasks the gain is smaller**: their reviews, refactors and locates are at 100% in
  both arms, and the write tasks gain 13 points (63% → 76%). Opus and Fable are near the ceiling
  everywhere.
- **Controls:** 56 free-form controls pass by hand. One held-out control run (rv12) named
  `stacks-profiler`'s `format_counter_value` as reuse for the diff's thousands grouping. That is
  true (it groups digits the same way, privately); the control's note missed it.
- **Grading:** a stricter grader, which counts a review or refactor answer only when the name
  appears in a sentence that says it does the same job, keeps the gains (Sonnet review and
  refactor: +11 points at medium effort, +10 at high).
