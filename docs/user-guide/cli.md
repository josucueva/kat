# CLI Reference

## Purpose

The CLI defines how users invoke KAT behavior.

It is an invocation contract only:
* [`docs/specification/operations.md`](../specification/operations.md) defines semantic operations and read queries.
* `cli.md` defines how users invoke that behavior.
* `cli.md` must not redefine an operation's semantics.

CLI syntax does not contaminate the operation model: `operations.md` remains free of command-line syntax, and CLI ergonomics may evolve without changing underlying semantic behavior.

---

## Command Classes

CLI commands fall into two classes, matching the classification in `operations.md`.

### Semantic Commands

Commands that invoke semantic operations or read queries defined by `operations.md`.

**Mutation Commands**:
* `kat create`
* `kat update`
* `kat deprecate`
* `kat supersede`
* `kat link`
* `kat unlink`
* `kat account`

**Query Operations**:
* `kat list`
* `kat show`
* `kat status`
* `kat trace`
* `kat impact`
* `kat history`
* `kat artifacts`

**Validation Operations**:
* `kat validate`

### Repository / Tooling Commands

Commands that manage repository initialization, migration, or transaction
session state.

* `kat init`
* `kat migrate`
* `kat ontology upgrade`
* `kat commit`
* `kat record [PATH ...]`
* `kat clone <REMOTE> <REFERENCE> <DESTINATION>`
* `kat change begin`
* `kat change status`
* `kat change commit`
* `kat change abort`

---

## Authority

All mutation commands must route through the Change Engine. The CLI must not bypass ontology validation, invariant validation, or atomic publication, and it must not directly modify accepted semantic state.

`kat init` creates the semantic root, captures the current non-ignored project
files as its initial physical snapshot, and sets the workspace base to the
resulting root `RepositoryRevision`. If initialization or migration adopts a
project with an existing `.git` directory, KAT preserves it under
`.kat/adoption-backup/original-git` and uses its managed physical backend.
`kat migrate` explicitly upgrades a v0.4 format-1 repository; ordinary
repository commands fail with a migration-required error until that operation
completes.

`kat ontology upgrade` moves an existing repository to the core ontology
version defined by the running binary. It stores that ontology (keeping the
repository's ontology identity) and publishes a single `AdoptOntologyVersion`
Change, then lists the relationship and element types it added or changed.
It refuses while a draft change transaction is open, refuses when an existing
element or relationship does not conform to the new version (naming the first
offender), and prints `ontology already current` with exit status 0 when no
upgrade is needed. Run `kat record` afterwards to include the Change in a
repository revision. `kat ontology` without a subcommand inspects the ontology
and `kat ontology show <type>` inspects one type; both accept `--json`, as does
`upgrade`.

`kat commit` accepts a semantic Change and moves the accepted semantic head.
It does not capture physical edits or move the workspace base. `kat record`
creates a complete `RepositoryRevision` from the accepted semantic state and
tracked physical files, then advances only the workspace base. Previously
tracked paths are captured automatically; missing tracked paths are deletions.
New files must be named explicitly. Explicit paths must be relative existing
regular files or symlinks; directories, ignored paths, and `.kat`/`.git`
metadata paths are rejected. Parent directories must be real workspace
directories; a symlinked parent is rejected. Recording never moves a named
reference.

Run `kat clone` from a KAT repository that already has the remote configured.
It fetches and verifies the remote revision closure, initializes the new
workspace with the same repository and software identities, materializes the
selected revision, and saves the credential-free remote binding. The
destination must not exist or overlap the source repository. Supply the runtime
token with `KAT_REMOTE_TOKEN`; it is not copied to the clone.

---

## Command Syntax (v0.2)

```text
kat init
kat migrate
kat ontology [upgrade | show <type>] [--json]
kat commit
kat record [PATH ...]
kat status [--compact]
kat list [<type>] [--type <type>] [--lifecycle <active|deprecated|superseded>]
kat create <type> --title "..." [--description "..."]
kat update <element-id-or-prefix> [--title "..."] [--description "..."]
kat deprecate <element-id-or-prefix>
kat supersede <existing-id-or-prefix> <replacement-type> --title "..." [--description "..."]
kat link <relationship-type> <source-id-or-prefix> <target-id-or-prefix> [--description "..."]
kat unlink <relationship-id-or-prefix> [--description "..."]
kat account <artifact-id-or-prefix> [--description "..."]
kat show <element-id-or-prefix> [--compact]
kat history [--oneline] [--compact] [--limit N] [--element <element-id-or-prefix>]
kat trace <element-id-or-prefix> [--compact]
kat impact <element-id-or-prefix> [--compact]
kat validate [--compact]
kat artifacts [--compact]

kat change begin [--description "..."]
kat change status [--compact]
kat change commit
kat change abort
```

---

## Multi-Operation Change Transactions

KAT supports multi-operation change transactions:

* `kat change begin [--description "..."]`: Opens a local transaction draft session initialized at the currently accepted repository state $S_n$.
* When a draft session is open, mutation commands (`create`, `update`, `deprecate`, `supersede`, `link`, `unlink`, `account`) automatically stage operations onto the working candidate state $S_{\text{working}}$.
* `kat change status`: Displays open draft details, staged operations, and candidate consistency preview.
* `kat change commit`: Validates candidate state $S_{\text{working}}$ and atomically accepts the staged Change as one `ChangeRevision`.
* `kat change abort`: Discards the local draft session. Standard read and validation commands (`status`, `list`, `show`, `history`, `trace`, `impact`, `validate`, `artifacts`) inspect accepted state $S_n$ only unless explicitly inspecting draft session state via `kat change status`.

See [`multi-op-change-design.md`](../implementation/v0.2/multi-op-change-design.md) for complete transactional semantics.

---

## Unique-Prefix ID Resolution

All identity-taking CLI commands (`show`, `update`, `deprecate`, `supersede`, `link`, `unlink`, `account`, `trace`, `impact`, `history --element`) accept either a full 36-character hyphenated UUID or a unique prefix of at least **8 hexadecimal digits**.

* **Resolution Scope**:
  * **Query, read, and validation commands**: Resolve prefixes strictly against current accepted state entries ($S_n$).
  * **Mutation commands during an open draft**: Resolve prefixes against the working candidate state ($S_{\text{working}}$) so that newly staged elements can be consumed by subsequent staged operations.
* **Type-Scoped Resolution**:
  * Element commands resolve `ElementId` prefixes against elements.
  * `link` accepts two element ID arguments (`source-id-or-prefix` and `target-id-or-prefix`) and resolves both against elements.
  * `unlink` resolves `RelationshipId` prefixes against relationships in state.
  * `account` resolves `artifact-id-or-prefix` against element IDs (and semantically requires the resolved element to be of type `kat.core/artifact`).
* **Historical Traversal Boundary**: For `kat history --element <id-or-prefix>`, prefix resolution occurs against the current accepted `SemanticState` ($S_n$). Once resolved to an `ElementId`, history filtering traverses the complete historical change revision graph.
* **Ambiguity Rejection**: If a prefix matches multiple candidates in the target resolution scope, execution is rejected with an explicit error listing matching candidates.

## Remote Collaboration (v0.5)

Configure one named Hub and workspace endpoint with the repository's fixed
workspace backend identity:

```text
kat remote add origin \
  --hub-url https://hub.example.test \
  --git-url https://git.example.test/v1/repositories/REPOSITORY_ID/git \
  --workspace-backend-id WORKSPACE_BACKEND_ID
kat remote list
```

Replace `REPOSITORY_ID` and `WORKSPACE_BACKEND_ID` with the identities
provisioned for this Hub repository. Each named remote and its workspace
binding are immutable after creation.

Remote configuration stores endpoint URLs and repository/backend identities.
It does not store credentials. Set `KAT_REMOTE_TOKEN` in the command's runtime
environment for `fetch`, `push`, or `sync`. Set `KAT_REMOTE_CA_FILE` when the
Hub and Git endpoints use a trusted private CA; the PEM file is used by both
transports and is not copied into the repository.

```text
kat fetch origin
kat push origin main
kat sync origin
```

`fetch` verifies and transfers complete content, then updates remote-tracking
references only. A partial tracking update returns an error and lists each
reference that updated, stayed unchanged, was removed, or failed. `push`
publishes the current workspace base revision when its semantic state matches
the accepted state and the working tree is clean. When the named remote
reference exists, its current target must be an ancestor of the local revision;
an ordinary push cannot replace a newer or divergent target. The observed
target is also the expected value for named-reference CAS, which catches a
concurrent update after ancestry validation. `sync` fetches observations and
reports `Same`, `LocalAhead`, `OtherAhead`, `Diverged`, `AmbiguousMergeBase`, or
`Unrelated` relative to the workspace base; it does not reconcile or move
workspace authority. Each command accepts `--json` for the versioned machine
result envelope.
