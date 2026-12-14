---
trigger: always_on
description: Enforce EngineSpec, DialectSupport, security classifier, and release-completeness rules when adding or modifying database engines.
---

# Engine & Dialect Rules

1. **No ad-hoc engine branching**: Never add `if engine == EngineKind::...`, `matches!(engine, EngineKind::...)`, or `_ =>` wildcards in domain or UI code. Read `engine.spec()` (`EngineSpec` / `SqlSyntaxSpec` / `EngineFeatures`) or query the domain `DialectSupport<T>` resolver.
2. **Preserve `DialectSupport<T>` semantics**: Never conflate `DialectSupport::NotApplicable` (conceptually impossible for the engine's data model or architecture) with `DialectSupport::Todo` (unimplemented gap).
3. **100% release-completeness bar**: Every newly added engine must declare `ReleaseStatus::ReleaseComplete` in `crates/manta-core/src/engine_spec.rs` (zero `DialectSupport::Todo` entries across all 6 domain resolvers: `explain_dialect`, `dashboard_dialect`, `backup_dialect`, `interactive_cli_dialect`, `ddl_dialect`, `type_mapper`) and pass `cargo test -p manta-app --test engine_registry_contract`.
4. **Security classifier review**: Never skip security review when adding a new `SqlParserDialectKind` variant in `crates/manta-core/src/classifier/mod.rs` (`dialect_for_kind` and `function_effect`) or adding engine-specific dangerous functions to `SqlSyntaxSpec::extra_dangerous_functions`.
5. **Read docs first**: Read `docs/features/drivers.md` before adding a new engine or modifying engine-specific behavior.
