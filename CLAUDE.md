# CLAUDE.md

Behavioral guidelines to reduce common LLM coding mistakes. Merge with project-specific instructions as needed.

**Tradeoff:** These guidelines bias toward caution over speed. For trivial tasks, use judgment.

## 1. Think Before Coding

**Don't assume. Don't hide confusion. Surface tradeoffs.**

Before implementing:
- State your assumptions explicitly. If uncertain, ask.
- If multiple interpretations exist, present them - don't pick silently.
- If a simpler approach exists, say so. Push back when warranted.
- If something is unclear, stop. Name what's confusing. Ask.

## 2. Simplicity First

**Minimum code that solves the problem. Nothing speculative.**

- No features beyond what was asked.
- No abstractions for single-use code.
- No "flexibility" or "configurability" that wasn't requested.
- No error handling for impossible scenarios.
- If you write 200 lines and it could be 50, rewrite it.

Ask yourself: "Would a senior engineer say this is overcomplicated?" If yes, simplify.

## 3. Surgical Changes

**Touch only what you must. Clean up only your own mess.**

When editing existing code:
- Don't "improve" adjacent code, comments, or formatting.
- Don't refactor things that aren't broken.
- Match existing style, even if you'd do it differently.
- If you notice unrelated dead code, mention it - don't delete it.

When your changes create orphans:
- Remove imports/variables/functions that YOUR changes made unused.
- Don't remove pre-existing dead code unless asked.

The test: Every changed line should trace directly to the user's request.

## 4. Goal-Driven Execution

**Define success criteria. Loop until verified.**

Transform tasks into verifiable goals:
- "Add validation" → "Write tests for invalid inputs, then make them pass"
- "Fix the bug" → "Write a test that reproduces it, then make it pass"
- "Refactor X" → "Ensure tests pass before and after"

For multi-step tasks, state a brief plan:
```
1. [Step] → verify: [check]
2. [Step] → verify: [check]
3. [Step] → verify: [check]
```

Strong success criteria let you loop independently. Weak criteria ("make it work") require constant clarification.

---

**These guidelines are working if:** fewer unnecessary changes in diffs, fewer rewrites due to overcomplication, and clarifying questions come before implementation rather than after mistakes.

## Project docs

Per-feature technical docs live in `docs/features/`; index in `docs/README.md`. Read the relevant file before changing a feature.

## Engine & Dialect Rules

- Read [docs/features/drivers.md](docs/features/drivers.md) and [.agents/rules/engines.md](.agents/rules/engines.md) before adding a database engine or modifying engine-specific behavior.
- Never add ad-hoc `if engine == EngineKind::...`, `matches!(engine, EngineKind::...)`, or `_ =>` wildcards in domain or UI code — read `engine.spec()` (`EngineSpec`) or query the domain `DialectSupport<T>` resolver.
- Never conflate `DialectSupport::NotApplicable` with `DialectSupport::Todo`. Newly added engines must declare `ReleaseStatus::ReleaseComplete` (zero `Todo` entries across `explain_dialect`, `dashboard_dialect`, `backup_dialect`, `interactive_cli_dialect`, `ddl_dialect`, and `type_mapper`) and pass `cargo test -p manta-app --test engine_registry_contract`.
- Review `crates/manta-core/src/classifier/mod.rs` (`dialect_for_kind` / `function_effect`) and `SqlSyntaxSpec::extra_dangerous_functions` whenever introducing a new `SqlParserDialectKind` or engine-specific functions.
