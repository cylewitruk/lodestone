# Changelog

User-facing changes per release. Measurements and design decisions are in
[docs/decision-log.md](docs/decision-log.md).

## [Unreleased]
## [0.1.6](https://github.com/cylewitruk/lodestone/compare/v0.1.5...v0.1.6) - 2026-12-10

### ✨ Added

- *(mcp)* add --dir to name the session's directory when the client sends no roots ([#69](https://github.com/cylewitruk/lodestone/pull/69))
- *(agents)* follow CLAUDE_CONFIG_DIR and CODEX_HOME at user scope ([#68](https://github.com/cylewitruk/lodestone/pull/68))

### 🐛 Fixed

- *(mcp)* keep a call's locality across the roots round trip ([#73](https://github.com/cylewitruk/lodestone/pull/73))
- *(mcp)* fall back to --dir when no client root is a registered worktree ([#72](https://github.com/cylewitruk/lodestone/pull/72))
## [0.1.5](https://github.com/cylewitruk/lodestone/compare/v0.1.4...v0.1.5) - 2026-12-09

### ✨ Added

- *(cli)* add lode disable and lode enable to keep the daemon stopped ([#64](https://github.com/cylewitruk/lodestone/pull/64))
- *(daemon)* limit concurrent full indexing passes with max_concurrent_indexing ([#63](https://github.com/cylewitruk/lodestone/pull/63))
- *(index)* index long and file-level docs as passages grouped with their owner ([#60](https://github.com/cylewitruk/lodestone/pull/60))
- *(cli)* add lode doctor ([#58](https://github.com/cylewitruk/lodestone/pull/58))
- *(graph)* add JS, Go, Python, Maven, Gradle and .NET build graph providers ([#57](https://github.com/cylewitruk/lodestone/pull/57))
- *(transcripts)* read Antigravity transcripts in lode transcript-stats ([#54](https://github.com/cylewitruk/lodestone/pull/54))

### 🐛 Fixed

- *(agents)* remove the grep nudge hook ([#67](https://github.com/cylewitruk/lodestone/pull/67))
- *(client)* wait on the daemon's lock on every platform and bound the shutdown request ([#65](https://github.com/cylewitruk/lodestone/pull/65))
- *(index)* insert vectors serially and rebuild once at the end of full re-chunks ([#62](https://github.com/cylewitruk/lodestone/pull/62))
- *(index)* rebuild vector indexes after heavy in-place churn ([#59](https://github.com/cylewitruk/lodestone/pull/59))

### ⚡ Performance

- *(index)* insert vectors in parallel, bounded by the index's thread slots ([#61](https://github.com/cylewitruk/lodestone/pull/61))
## [0.1.4](https://github.com/cylewitruk/lodestone/compare/v0.1.3...v0.1.4) - 2026-11-26

### ✨ Added

- add lode upgrade and a new-version notice ([#52](https://github.com/cylewitruk/lodestone/pull/52))
## [0.1.3](https://github.com/cylewitruk/lodestone/compare/v0.1.2...v0.1.3) - 2026-11-25

### ✨ Added

- *(agents)* install into Google Antigravity ([#49](https://github.com/cylewitruk/lodestone/pull/49))
- add lode unregister (rm) command ([#48](https://github.com/cylewitruk/lodestone/pull/48))
## [0.1.2](https://github.com/cylewitruk/lodestone/compare/v0.1.1...v0.1.2) - 2026-11-22

### 🐛 Fixed

- address v0.1.1 review findings across install, relay, index and watcher ([#47](https://github.com/cylewitruk/lodestone/pull/47))

### ♻️ Changed

- count grep nudges and the searches that follow them ([#44](https://github.com/cylewitruk/lodestone/pull/44))

## [0.1.1](https://github.com/cylewitruk/lodestone/compare/v0.1.0...v0.1.1) - 2026-11-20

### Changed

- nudge at a guessed-name grep; stats follow shell commands ([#41](https://github.com/cylewitruk/lodestone/pull/41))
- apply global git excludes relative to the indexed checkout ([#40](https://github.com/cylewitruk/lodestone/pull/40))

## [0.1.0] - 2026-11-16

First release.

### Added

- `lode`: one daemon per machine that indexes any number of repositories and worktrees, keeps
  them fresh from file events, and serves search over MCP (`lode mcp`) and HTTP.
- Definition-level indexing with tree-sitter for Rust, Python, TypeScript/JavaScript, Svelte,
  Go, Java, C, C++, C#, Ruby, PHP, Lua, Elixir, Swift, Clarity and Markdown, plus any grammar
  configured for tree-sitter.
- Local embeddings with jina-embeddings-v2-base-code: candle on Metal (macOS) or the CPU;
  fastembed (`--features fastembed`) and OpenAI-compatible remote endpoints as alternatives.
- MCP tools `semantic_code_search`, `similar_code_search` and `status`.
- `lode install` for Claude Code and Codex: skill, MCP server and session reminder hooks.
- `lode transcript-stats`: how agents use lodestone, from their transcripts.

