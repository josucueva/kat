# KAT v0.6 Implementation Plan

## Status
Planned. Theme: **consistency, speed, and weight** — no new user features. Source: the read-only code-quality audit of 2026-12-01 (CLI, change engine, query/validation, storage/remote, tests/build). v0.5's open items (SYS-02 publication after reconciliation, SYS-04..05, deployment proof) stay tracked in the [v0.5 plan](../v0.5/implementation-plan.md) and are not part of v0.6.

Working rules are unchanged (`rules.md`): one step at a time, full gate before each commit (`cargo build`, `cargo test`, `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`), plan update and progress-log row per step, push only after approval. Each step is a pure refactor unless marked **behaviour**; refactor steps must not change CLI output, JSON, exit codes, or canonical bytes.

## Progress Log
| Phase | Commit | Notes |
|---|---|---|
| Phase 0.1 | `0006c7f` | unlink of a missing relationship reports RelationshipNotFound; invalid locators report new InvalidLocator (MissingMaterialization removed, was only used for locators); one validate_locator. Test: author::tests::unlink_missing_relationship_and_bad_locator_report_precise_errors. |
| Phase 0.2 | `09ac200` | commit rejected by validate_repository_state returns new ChangeError::Validation(violations), Display lists each violation (CLI prints it via err.to_string()); EmptyDraftCommit now only for truly empty drafts. Test: tests/change.rs commit_rejected_by_validation_reports_violations_not_empty_draft. |
| Phase 0.3 | `71f4e13` | run_check propagates accountability errors (no .ok()); accountability and candidate accountability error with ElementNotFound on a missing endpoint instead of zero-id/'unknown' fallbacks (draft-new relationship with no history keeps an explicit baseline = current target); get_*_version_info return Result (new QueryError::Encoding); show_element propagates decode/store errors. Test: graph_quality::tests::run_check_fails_when_accountability_cannot_read_history. |
| Phase 0.4 | `cd23dfc` | D3 exact type ids: validate_repository_state matches relationship types and allowed source/target types exactly, reports new ValidationViolationKind::UnknownElementType via ontology::validate_element_type, semantic hooks are consts (kat.core/restricts|validates|validation|constraint); graph_quality and query.rs (impact/origin direction tables, accountability, impact artifacts) drop bare-name and derived_from/depends_on aliases. Fixture changed: tests/resolve_cmd.rs mock ontology now defines kat.core/requirement (it was empty yet used that type). Test: validation::repository::tests::type_matching_is_exact_not_short_name. |
| Phase 0.5 | `fe5cb0b` | D4: session::read_open_draft (NotFound/stale -> None, unreadable -> Err) used by run_check, workspace_status, accountability (was if-let-Ok swallow) and kat context (was .ok()); kat status --json no longer swallows draft errors; new QueryError::DraftSession replaces the ObjectStoreError::Io wrapping (also in inspect_draft_session). Help text for status/list/show/validate says accepted state, check says it checks the open draft; assets regenerated. Test: v04_porcelain::unreadable_draft_fails_check_and_commit_and_is_reported_by_status. |
| Phase 1.1 | `24fafa7` | dev profile debug = "line-tables-only" (deps debug = false). Measured (cargo test --no-run, this machine): target 5.0G→1.7G; cold build 3m07→2m27; incremental after touching change.rs 45s→15s. Panic backtraces still show file:line (checked with a throwaway failing test). |
| Phase 1.2 | `aad37f7` | deleted test_git2_compile.rs (orphan), tests/test_git2.rs (removed test: 714→713), scratch/ (empty, gone), fake.rs next_id, both decode_hex copies (they were used by in-file tests, so call sites now use hex::decode). No other allow(dead_code) in src/. |
| Phase 1.3 | `5c757fc` | fake.rs gated by cfg(any(test, feature = "test-support")); [features] test-support + self dev-dependency kat = { path = ".", features = ["test-support"] } (no required-features needed). Verified: release libkat.rlib and bin have 0 FakeWorkspace symbols; 713 tests still pass. |
| Phase 1.4 | `f65b47d` | assets feature (optional clap_complete/clap_mangen; generate_assets required-features = ["assets"]); only generate_assets used them, so fully optional. Self dev-dep also enables assets so tests/cli.rs docs_man_pages test (CARGO_BIN_EXE_generate_assets) still runs: cargo test keeps compiling them, plain/release builds do not. Command is now cargo run --features assets --bin generate_assets (install.sh/ps1, README, install.md, release.yml); release.yml gained git diff --exit-code generated/; rules.md gate lists it. Ran once: assets fresh. |
| Phase 1.5 | `c9153dc` | stripped plan-step/phase labels from src doc comments and removed the stale workspace/git.rs TODO: 65 matches of step/phase labels (66 incl. TODO) → 0. Test names, spec/docs and constants untouched. Comments only; 713 tests pass. |

## Pending decisions
Steps marked with a decision ID wait for the user's choice.

| ID | Question | Options |
|---|---|---|
| D1 | Where does full repository-integrity checking happen? Today `open_repository` decodes every element and relationship version on every command. | (a) keep on every open; (b) cheap open (accepted ref, state, ontology, change) and full sweep in `kat validate` / an explicit check |
| D2 | Drop the v0.4 `AuthorClaimLegacy` JSON claim form? | (a) drop (JSON break for old claim files); (b) keep |
| D3 | Type matching in `validate_repository_state` uses short names (`requirement` matches `foo/requirement`). | (a) exact `kat.core/...` everywhere (repos with bare names fail validation); (b) keep short-name matching but use it everywhere |
| D4 | Which state do read commands (`validate`, `status`, `show`, `list`) use when a draft is open? | (a) accepted state, with an explicit `--draft`; (b) draft by default, like `check` |
| D5 | Object store durability: one fsync and one read-back per object. | (a) keep; (b) batch fsync per change and skip read-back when our own rename succeeded |
| D6 | Drop draft-session schema v1 support? | (a) drop; (b) keep |

Decided 2026-12-01: **D1 (b)** cheap open, full sweep in `kat validate`; **D2 (a)** drop the legacy claim form; **D3 (a)** exact type names everywhere; **D4 (a)** read commands use the accepted state, `kat check` keeps checking the draft, `--draft` where useful; **D5 (b)** batch fsync per change, no read-back of our own writes; **D6 (b)** keep draft schema v1.

## Phase 0: Correctness fixes found by the audit
- [x] Step 0.1 **behaviour**: `unlink_element` on a missing relationship reports `RelationshipNotFound` (was `RelationshipAlreadyExists`, `author.rs:386`); invalid locators get `InvalidLocator` (was `MissingMaterialization`).
- [x] Step 0.2 **behaviour**: a commit rejected by `validate_repository_state` reports the violations (new `ChangeError::Validation`) instead of `EmptyDraftCommit` (`change.rs:3205`).
- [x] Step 0.3 **behaviour**: fail closed in `kat check` and accountability — no `.ok()` on `analyze_artifact_accountability` (`graph_quality.rs:260`), no zero-ID or invented "unknown" element fallbacks (`query.rs:1543, 2587, 2594`), no `Err(_) => continue` on decode errors in `show_element`.
- [x] Step 0.4 **behaviour** (D3): one type-matching rule shared by the writer and the validator; `validate_repository_state` reuses `ontology::validate_*`.
- [x] Step 0.5 **behaviour** (D4): one `read_open_draft` helper and one documented rule for which state each command reads; unreadable drafts handled the same everywhere.

## Phase 1: Build weight and dead code
- [x] Step 1.1: add `[profile.dev] debug = "line-tables-only"` and `[profile.dev.package."*"] debug = false`; measure `target/` size and cold/incremental test build time before and after.
- [x] Step 1.2: delete `src/repository/workspace/test_git2_compile.rs`, `tests/test_git2.rs`, `scratch/test_git2.rs`, the unused `fake.rs` `next_id`, and both `decode_hex` copies (use `hex::decode`).
- [x] Step 1.3: gate `workspace/fake.rs` behind `cfg(any(test, feature = "test-support"))`.
- [x] Step 1.4: make `clap_complete`/`clap_mangen` optional behind an `assets` feature (`required-features` on `generate_assets`); a `release.yml` step regenerates assets and fails on `git diff --exit-code generated/`.
- [x] Step 1.5: strip plan-step labels ("step 2.2", "Phase 3") and stale TODOs from doc comments.

## Phase 2: Load once, decode once (performance)
- [ ] Step 2.1: one `load_typed` (delete the copies in `open.rs`, `change.rs`, `validation/repository.rs`) and `KnowledgeElementVersion::title()` / property accessors replacing ~7 inline copies.
- [ ] Step 2.2: `LoadedState` (state, element map, relationship index by source/target, staged overlay keyed by `ObjectId`) built once per command.
- [ ] Step 2.3: `validate_repository_state`, graph quality, and `kat check` share one `LoadedState` (check decodes each object once).
- [ ] Step 2.4: `repository_status` uses `LoadedState` instead of `show_element` per element; no second `open_repository`, one history walk.
- [ ] Step 2.5: one artifact-accountability implementation over `(LoadedState, ops)` (merge `query.rs:1362` and `:2503`); relationships indexed by source; baseline history resolved in one walk.
- [ ] Step 2.6: draft staging borrows state and caches the decoded ontology per session; `binary_search` on the sorted state instead of linear scans.
- [ ] Step 2.7 (D1): cheap `open_repository`; full integrity sweep moves to the explicit check.
- [ ] Step 2.8: workspace snapshot hashes the tree once per command; accountability reuses it.
- [ ] Step 2.9 (D5): object-store write policy.
- Evidence for the phase: a benchmark repository (N elements, R relationships, H revisions) with timed `status`, `check`, `list`, `commit` before and after.

## Phase 3: Change engine simplification
- [ ] Step 3.1: delete the per-kind `prepare_*_change_revision` / `persist_prepared_*` / `publish_persisted_*` chains and their ~21 types (no CLI callers); port tests to `publish_single_operation`; remove the `dummy_creation` in `commit_session_direct`.
- [ ] Step 3.2: replace the `Validated*` wrappers with direct checks; one tail in `stage_operation_in_memory`.
- [ ] Step 3.3: shared `require_active_element` / `replace_element_version` helpers for the `apply_*` functions; shared invariant helper for "base plus exactly one change" in `validation/invariant.rs`.
- [ ] Step 3.4: `thiserror` for `ChangeError` / `PreconditionError`; `ChangeError::Session` and `::Resolve` instead of stringified `RefStoreError::Parse`; `QueryError::DraftSession`.
- [ ] Step 3.5: `author.rs` — `validate_locator`, one error-mapping helper, one function per claim kind; (D2) legacy claim form; generic prefix resolution in `resolve.rs`.
- [x] Step 3.6 (D6): draft-session schema v1 — decided to keep; no change.

## Phase 4: Storage and remote helpers
- [ ] Step 4.1: one `write_atomic` / `write_new_synced` helper (≈13 open-coded sites) and one lock guard for ref-store locks.
- [ ] Step 4.2: shared rate limiter and authorization-error status mapping for the Hub and Git HTTP servers; `io_other` / `From<git2::Error>` helpers in the Git backend.
- [ ] Step 4.3: isolate v0.4 legacy metadata reading in `migration.rs`; split `reconcile_physical`, `create_snapshot`, `remote::fetch` into phases.

## Phase 5: Thin, consistent CLI
- [ ] Step 5.1: `open_or_fail` and one `emit_error` (merging `collaboration_error`, `remote::failure`, `fail_mutation`); one error code per class (`NotInRepository` vs `OpenFailed`); named exit codes (usage = 2).
- [ ] Step 5.2: move draft/element-version lookups and workspace/backend assembly out of `main.rs` into the repository layer.
- [ ] Step 5.3: split `main.rs` into `src/cli/commands/*` and presenters; `[[bin]] test = false`.
- [ ] Step 5.4 **behaviour**: `--json` for `create`, `update`, `deprecate`, `supersede`, `link`, `unlink`, `account`, `init`, `migrate`.

## Phase 6: Test suite
- [ ] Step 6.1: `tests/common/mod.rs` (run kat, success/failure, JSON, init, mock revisions, ID builders) replacing per-file copies.
- [ ] Step 6.2: consolidate integration tests into one `tests/it/` binary; measure build time and disk.
- [ ] Step 6.3: remove overlap — `v04_porcelain.rs` vs `collaboration_json`/`record_cli`/`cli.rs`, `tests/change.rs` vs in-module tests; rename version-era tests.
- [ ] Step 6.4: new CLI assertions use `--json` or stable error codes; human output covered by focused presentation tests.

## Acceptance
- All Phase 0 behaviour fixes covered by tests that failed before the fix.
- Refactor steps: identical CLI/JSON output and canonical vectors; test count may drop only where Phase 6 removes duplicates, with the removal listed.
- Benchmark repository shows `status` and `check` scaling linearly in N + R.
- Release as `0.6.0` (Cargo version bump) after all phases.
