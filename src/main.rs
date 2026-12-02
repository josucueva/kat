//! KAT - semantic software repository.
//!
//! Thin command-line binary over the `kat` library crate. This implements the
//! invocation contract in `docs/cli.md`; the CLI layer only parses and
//! dispatches, it never owns repository semantics.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::str::FromStr;

use kat::domain::element::Lifecycle;
use kat::domain::identity::{ElementId, ObjectId, RelationshipId};
use kat::domain::ontology::OntologyVersion;
use kat::domain::operation::Operation;
use kat::domain::property::PropertyValue;
use kat::encoding::decode_canonical;
use kat::encoding::object::CanonicalPayload;
use kat::repository::change::{
    AccountArtifactInput, ChangeError, CreateElementInput, DeprecateElementInput, LinkElementInput,
    OntologyUpgrade, PublishedChange, StagedOperationInput, SupersedeElementInput,
    UnlinkElementInput, UpdateElementInput, commit_draft_session, prepare_change,
    publish_single_operation, stage_operation_into_session, upgrade_core_ontology,
};
use kat::repository::migration::{MigrationOutcome, initialize_v05_repository, migrate_repository};
use kat::repository::object_store::ObjectStore;
use kat::repository::open::{Repository, open_repository};
use kat::repository::query::{
    ArtifactAccountabilityReport, ArtifactFilter, ElementView, HistoryEntry, ImpactResult,
    ListFilter, QueryError, RepositoryStatus, TraceResult, TraceTreeNode, TraversalDirection,
    analyze_artifact_accountability_filtered, analyze_impact, history,
    history_entry_touches_element, inspect_draft_session, list_elements, repository_status,
    show_element, trace_origin,
};
use kat::repository::resolve::{
    ResolveError, resolve_element_id, resolve_element_in_state, resolve_relationship_id,
    resolve_relationship_in_state,
};
use kat::repository::validation::repository::{ValidationReport, validate_repository};

use kat::repository::session::{
    abort_draft_session, begin_draft_session, has_draft_session, read_draft_session,
};

use clap::Parser;
use kat::cli::machine_presenter::MachinePresenter;
use kat::cli::remote::{run_clone, run_fetch, run_push, run_remote_add, run_remote_list, run_sync};
use kat::cli::{Cli, Command, OntologyCommands, RemoteCommands};

use kat::repository::query::{
    OntologySummary, OntologyTypeView, inspect_ontology, show_ontology_type,
};

fn main() -> ExitCode {
    // `kat show ... | head` closes stdout early; exit like a SIGPIPE'd tool instead of panicking.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = info
            .payload()
            .downcast_ref::<String>()
            .map(String::as_str)
            .unwrap_or_default();
        if message.starts_with("failed printing to std") && message.contains("Broken pipe") {
            std::process::exit(141);
        }
        default_hook(info);
    }));

    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            if matches!(
                error.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) {
                let _ = error.print();
                return ExitCode::SUCCESS;
            }
            if std::env::args_os().any(|arg| arg == "--json") {
                MachinePresenter::present_error(None, "INVALID_ARGUMENTS", &error.to_string());
                return ExitCode::from(2);
            }
            let _ = error.print();
            return ExitCode::from(2);
        }
    };
    match cli.command {
        Command::Init => cmd_init(),
        Command::Migrate => cmd_migrate(),
        Command::Status { compact, json } => run_status(compact, json),
        Command::Fetch { remote, json } => run_fetch(remote, json),
        Command::Clone {
            remote,
            reference,
            destination,
            json,
        } => run_clone(remote, reference, destination, json),
        Command::Push {
            remote,
            reference,
            json,
        } => run_push(remote, reference, json),
        Command::Sync { remote, json } => run_sync(remote, json),
        Command::Remote { command } => match command {
            RemoteCommands::Add {
                name,
                hub_url,
                git_url,
                workspace_backend_id,
                json,
            } => run_remote_add(name, hub_url, git_url, workspace_backend_id, json),
            RemoteCommands::List { json } => run_remote_list(json),
        },
        Command::Reconcile { target, json } => run_reconcile(target, json),
        Command::Conflicts { json } => run_conflicts(json),
        Command::Materialize { json } => run_materialize(json),
        Command::Resolve { domain, json } => run_resolve(domain, json),
        Command::Finalize { json } => run_finalize(json),
        Command::Advance { target, json } => run_advance(target, json),
        Command::Switch { target, json } => run_switch(target, json),
        Command::Context {
            roots,
            direction,
            depth,
            categorize,
            compact,
            json,
        } => run_context(roots, direction, depth, categorize, compact, json),
        Command::Author {
            claims_file,
            example,
            json,
        } => run_author(claims_file, example, json),
        Command::Check { compact, json } => run_check(compact, json),
        Command::Commit { record, json } => {
            let code = run_commit(json);
            if record && code == ExitCode::SUCCESS {
                run_record(Vec::new(), json)
            } else {
                code
            }
        }
        Command::Record { paths, json } => run_record(paths, json),
        Command::Abort { json } => run_abort(json),
        Command::List {
            element_type,
            type_flag,
            lifecycle,
            json,
        } => run_list(element_type, type_flag, lifecycle, json),
        Command::Create {
            element_type,
            title,
            description,
            locator,
        } => run_create(element_type, title, description, locator),
        Command::Update {
            element_id,
            title,
            description,
            locator,
            clear_locator,
        } => run_update(element_id, title, description, locator, clear_locator),
        Command::Deprecate { element_id } => run_deprecate(element_id),
        Command::Supersede {
            existing_element_id,
            replacement_type,
            title,
            description,
        } => run_supersede(existing_element_id, replacement_type, title, description),
        Command::Link {
            relationship_type,
            source_element_id,
            target_element_id,
            description,
        } => run_link(
            relationship_type,
            source_element_id,
            target_element_id,
            description,
        ),
        Command::Unlink {
            relationship_id,
            description,
        } => run_unlink(relationship_id, description),
        Command::Account {
            artifact_id,
            description,
        } => run_account(artifact_id, description),
        Command::Show {
            element_id,
            compact,
            json,
        } => run_show(element_id, compact, json),
        Command::History {
            oneline,
            limit,
            element,
            compact,
            json,
        } => cmd_history(oneline, limit, element, compact, json),
        Command::Trace {
            element_id,
            paths,
            max_depth,
            compact,
            json,
        } => run_trace(element_id, paths, max_depth, compact, json),
        Command::Impact {
            element_id,
            max_depth,
            compact,
            json,
        } => run_impact(element_id, max_depth, compact, json),
        Command::Validate {
            coverage,
            compact,
            json,
        } => cmd_validate(coverage, compact, json),
        Command::Artifacts {
            stale,
            artifact_id,
            compact,
            json,
        } => cmd_artifacts(stale, artifact_id, compact, json),
        Command::Change { command } => cmd_change(command),
        Command::Ontology {
            compact,
            json,
            command,
        } => cmd_ontology(compact, json, command),
    }
}

/// `kat init` — initialize a KAT repository in the current directory.
fn cmd_init() -> ExitCode {
    match initialize_v05_repository(Path::new(".")) {
        Ok((result, revision)) => {
            println!("initialized KAT repository");
            println!("  repository_id: {}", result.repository_id);
            println!("  software_id:   {}", result.software_id);
            println!("  ontology (O1): {}", result.ontology);
            println!("  state (S0):    {}", result.state);
            println!("  root revision: {revision}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("kat init: {error}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_migrate() -> ExitCode {
    match migrate_repository(Path::new(".")) {
        Ok(MigrationOutcome::Migrated(revision)) => {
            println!("migrated KAT repository to v0.5");
            println!("  root revision: {revision}");
            ExitCode::SUCCESS
        }
        Ok(MigrationOutcome::AlreadyMigrated(revision)) => {
            println!("KAT repository is already migrated");
            println!("  workspace base: {revision}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("kat migrate: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run_status(compact: bool, json: bool) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repository) => repository,
        Err(error) => {
            if json {
                MachinePresenter::present_error(None, "NotInRepository", &error.to_string());
            } else {
                eprintln!("kat status: {error}");
            }
            return ExitCode::FAILURE;
        }
    };

    match repository_status(&repository) {
        Ok(status) => {
            if json {
                MachinePresenter::present_success(&repository, &status);
            } else if compact {
                print_repository_status_compact(&status);
            } else {
                print_repository_status(&status);
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            if json {
                MachinePresenter::present_error(
                    Some(&repository),
                    "StatusError",
                    &error.to_string(),
                );
            } else {
                eprintln!("kat status: {error}");
            }
            ExitCode::FAILURE
        }
    }
}

fn try_open_workspace(
    repo_root: &std::path::Path,
) -> Result<kat::domain::workspace::Workspace, kat::repository::workspace::WorkspaceError> {
    let backend = kat::repository::workspace::git::GitWorkspaceBackend::open(repo_root)
        .map_err(kat::repository::workspace::WorkspaceError::Backend)?;
    kat::repository::workspace::open_workspace(repo_root, &backend)
}

fn collaboration_error(
    repository: Option<&Repository>,
    json: bool,
    command: &str,
    code: &str,
    message: impl std::fmt::Display,
) -> ExitCode {
    let message = message.to_string();
    if json {
        MachinePresenter::present_error(repository, code, &message);
    } else {
        eprintln!("kat {command}: {message}");
    }
    ExitCode::FAILURE
}

fn run_reconcile(target: String, json: bool) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repo) => repo,
        Err(error) => {
            return collaboration_error(None, json, "reconcile", "NotInRepository", error);
        }
    };

    let ws = match try_open_workspace(repository.root_dir()) {
        Ok(ws) => ws,
        Err(e) => {
            return collaboration_error(
                Some(&repository),
                json,
                "reconcile",
                "WorkspaceNotFound",
                format!("Workspace not found: {e}"),
            );
        }
    };

    let target_rev = match std::str::FromStr::from_str(&target) {
        Ok(id) => id,
        Err(_) => {
            return collaboration_error(
                Some(&repository),
                json,
                "reconcile",
                "InvalidTarget",
                format!("Invalid target revision ID format (expected 64-char hex): {target}"),
            );
        }
    };

    let outcome = match kat::repository::reconcile::reconcile_workspace(
        repository.root_dir(),
        &ws.id,
        target_rev,
    ) {
        Ok(outcome) => outcome,
        Err(e) => {
            return collaboration_error(Some(&repository), json, "reconcile", "ReconcileFailed", e);
        }
    };

    match outcome {
        kat::repository::reconcile::ReconcileWorkspaceOutcome::Same => {
            if json {
                MachinePresenter::present_success(
                    &repository,
                    &serde_json::json!({
                        "status": "same", "workspace_id": ws.id,
                        "base_revision": ws.base_revision, "target_revision": target_rev
                    }),
                );
            } else {
                println!("workspace already at target");
            }
            ExitCode::SUCCESS
        }
        kat::repository::reconcile::ReconcileWorkspaceOutcome::LocalAhead => {
            if json {
                MachinePresenter::present_success(
                    &repository,
                    &serde_json::json!({
                        "status": "local_ahead", "workspace_id": ws.id,
                        "base_revision": ws.base_revision, "target_revision": target_rev
                    }),
                );
            } else {
                println!("workspace already contains target history");
            }
            ExitCode::SUCCESS
        }
        kat::repository::reconcile::ReconcileWorkspaceOutcome::OtherAhead => {
            if json {
                MachinePresenter::present_error_with_details(
                    Some(&repository),
                    "OtherAhead",
                    "target is ahead; use kat advance",
                    serde_json::json!({ "target_revision": target_rev }),
                );
            } else {
                println!("target is ahead; use kat advance {}", target);
            }
            ExitCode::FAILURE
        }
        kat::repository::reconcile::ReconcileWorkspaceOutcome::Prepared { session } => {
            match session.state {
                kat::repository::reconcile::ReconciliationSessionState::PreparedClean { revision } => {
                    if json {
                        MachinePresenter::present_success(
                            &repository,
                            &serde_json::json!({
                                "status": "prepared_clean", "workspace_id": session.workspace_id,
                                "base_revision": session.base_revision,
                                "target_revision": session.target_revision,
                                "prepared_revision": revision
                            }),
                        );
                    } else {
                        println!("Reconciliation prepared.");
                        println!("Base:     {}", session.base_revision);
                        println!("Target:   {}", session.target_revision);
                        println!("Result:   {}", revision);
                        println!("Status:   prepared");
                    }
                }
                kat::repository::reconcile::ReconciliationSessionState::ConflictedMaterialized { candidate }
                | kat::repository::reconcile::ReconciliationSessionState::Conflicted { candidate } => {
                    if json {
                        MachinePresenter::present_success(
                            &repository,
                            &serde_json::json!({
                                "status": "conflicted", "workspace_id": session.workspace_id,
                                "base_revision": session.base_revision,
                                "target_revision": session.target_revision,
                                "semantic_conflicts": candidate.semantic_conflicts.len(),
                                "physical_conflicts": candidate.materialization_conflicts.len(),
                                "validation_findings": candidate.validation_findings.len()
                            }),
                        );
                    } else {
                        println!("Reconciliation requires resolution.");
                        println!("Base:                  {}", session.base_revision);
                        println!("Target:                {}", session.target_revision);
                        println!("Semantic conflicts:    {}", candidate.semantic_conflicts.len());
                        println!("Physical conflicts:    {}", candidate.materialization_conflicts.len());
                        println!("Validation findings:   {}", candidate.validation_findings.len());
                        println!("\nRun `kat conflicts` to inspect them.");
                    }
                }
            }
            ExitCode::SUCCESS
        }
    }
}

fn run_conflicts(json: bool) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repo) => repo,
        Err(error) => {
            return collaboration_error(None, json, "conflicts", "NotInRepository", error);
        }
    };

    let ws = match try_open_workspace(repository.root_dir()) {
        Ok(ws) => ws,
        Err(e) => {
            return collaboration_error(
                Some(&repository),
                json,
                "conflicts",
                "WorkspaceNotFound",
                format!("Workspace not found: {e}"),
            );
        }
    };

    let conflicts =
        match kat::repository::conflicts::project_conflicts(repository.root_dir(), &ws.id) {
            Ok(summary) => summary,
            Err(kat::repository::query::QueryError::NoActiveReconciliation) => {
                return collaboration_error(
                    Some(&repository),
                    json,
                    "conflicts",
                    "NoActiveReconciliation",
                    "No active reconciliation session.",
                );
            }
            Err(e) => {
                return collaboration_error(
                    Some(&repository),
                    json,
                    "conflicts",
                    "ConflictProjectionFailed",
                    format!("Failed to project conflicts: {e}"),
                );
            }
        };

    if json {
        MachinePresenter::present_success(
            &repository,
            &serde_json::json!({
                "workspace_id": ws.id,
                "base_revision": conflicts.base_revision,
                "target_revision": conflicts.target_revision,
                "semantic_conflicts": conflicts.semantic,
                "physical_conflicts": conflicts.physical,
                "validation_findings": conflicts.validation_findings
            }),
        );
        return ExitCode::SUCCESS;
    }

    println!("Base: {}", conflicts.base_revision);
    println!("Target: {}", conflicts.target_revision);

    if conflicts.semantic.is_empty()
        && conflicts.physical.is_empty()
        && conflicts.validation_findings.is_empty()
    {
        println!("Status: prepared (clean)");
        return ExitCode::SUCCESS;
    }

    if !conflicts.semantic.is_empty() {
        println!("\nSemantic Conflicts ({}):", conflicts.semantic.len());
        for conflict in &conflicts.semantic {
            println!("  - id: {}", conflict.conflict_id);
            println!("    kind: {:?}", conflict.kind);
            println!("    elements: {:?}", conflict.affected_elements);
            println!("    relationships: {:?}", conflict.affected_relationships);
        }
    } else {
        println!("\nSemantic Conflicts: None");
    }

    if !conflicts.physical.is_empty() {
        println!("\nPhysical Conflicts ({}):", conflicts.physical.len());
        for conflict in &conflicts.physical {
            println!("  - id: {}", conflict.conflict_id);
            println!("    kind: {:?}", conflict.kind);
            println!("    paths: {:?}", conflict.paths);
        }
    } else {
        println!("\nPhysical Conflicts: None");
    }

    if !conflicts.validation_findings.is_empty() {
        println!(
            "\nValidation Findings ({}):",
            conflicts.validation_findings.len()
        );
        for finding in &conflicts.validation_findings {
            println!("  - {}", finding.diagnostic);
        }
    }

    ExitCode::SUCCESS
}

fn run_materialize(json: bool) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repo) => repo,
        Err(error) => {
            return collaboration_error(None, json, "materialize", "NotInRepository", error);
        }
    };
    let repo_root = repository.root_dir();

    let backend = match kat::repository::workspace::git::GitWorkspaceBackend::open(repo_root) {
        Ok(b) => b,
        Err(e) => {
            return collaboration_error(
                Some(&repository),
                json,
                "materialize",
                "WorkspaceError",
                format!("Failed to open backend: {e}"),
            );
        }
    };

    let (status, session) =
        match kat::repository::materialize::materialize_conflicts(repo_root, &backend) {
            Ok(session) => ("materialized", Some(session)),
            Err(kat::repository::materialize::MaterializeError::NoSession) => {
                return collaboration_error(
                    Some(&repository),
                    json,
                    "materialize",
                    "NoActiveReconciliation",
                    "No active reconciliation session.",
                );
            }
            Err(kat::repository::materialize::MaterializeError::PreparedClean) => {
                ("prepared_clean", None)
            }
            Err(kat::repository::materialize::MaterializeError::AlreadyMaterialized) => {
                ("already_materialized", None)
            }
            Err(e) => {
                return collaboration_error(
                    Some(&repository),
                    json,
                    "materialize",
                    "MaterializeFailed",
                    e,
                );
            }
        };

    if json {
        let ws = match try_open_workspace(repo_root) {
            Ok(ws) => ws,
            Err(e) => {
                return collaboration_error(
                    Some(&repository),
                    true,
                    "materialize",
                    "WorkspaceNotFound",
                    e,
                );
            }
        };
        let session = match session {
            Some(session) => session,
            None => match kat::repository::reconcile::load_reconciliation_session(
                repo_root,
                &ws.id,
                ws.base_revision,
            ) {
                Ok(Some(session)) => session,
                Ok(None) => {
                    return collaboration_error(
                        Some(&repository),
                        true,
                        "materialize",
                        "NoActiveReconciliation",
                        "No active reconciliation session.",
                    );
                }
                Err(e) => {
                    return collaboration_error(
                        Some(&repository),
                        true,
                        "materialize",
                        "SessionLoadFailed",
                        e,
                    );
                }
            },
        };
        MachinePresenter::present_success(
            &repository,
            &serde_json::json!({
                "status": status, "workspace_id": ws.id,
                "base_revision": session.base_revision,
                "target_revision": session.target_revision
            }),
        );
    } else {
        match status {
            "materialized" => println!("Successfully materialized physical conflicts."),
            "prepared_clean" => {
                println!("kat materialize: Session is already clean, no conflicts to materialize.")
            }
            _ => println!("kat materialize: Conflicts are already materialized."),
        }
    }
    ExitCode::SUCCESS
}

fn resolution_success(
    repository: &Repository,
    json: bool,
    domain: &str,
    conflict_id: &str,
    accepted: &str,
    session: kat::repository::reconcile::ReconciliationSession,
) -> ExitCode {
    if json {
        let (status, prepared_revision) = match session.state {
            kat::repository::reconcile::ReconciliationSessionState::PreparedClean { revision } => {
                ("prepared_clean", Some(revision))
            }
            _ => ("conflicted", None),
        };
        MachinePresenter::present_success(
            repository,
            &serde_json::json!({
                "workspace_id": session.workspace_id,
                "domain": domain,
                "conflict_id": conflict_id,
                "accepted": accepted,
                "status": status,
                "prepared_revision": prepared_revision
            }),
        );
    } else {
        println!("Successfully resolved {domain} conflict {conflict_id}.");
    }
    ExitCode::SUCCESS
}

fn run_resolve(domain: kat::cli::ResolveDomain, json: bool) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repo) => repo,
        Err(error) => {
            return collaboration_error(None, json, "resolve", "NotInRepository", error);
        }
    };
    let repo_root = repository.root_dir();
    let backend = match kat::repository::workspace::git::GitWorkspaceBackend::open(repo_root) {
        Ok(b) => b,
        Err(e) => {
            return collaboration_error(
                Some(&repository),
                json,
                "resolve",
                "WorkspaceError",
                format!("Failed to open backend: {e}"),
            );
        }
    };

    match domain {
        kat::cli::ResolveDomain::Semantic {
            conflict_id,
            accept,
        } => {
            let accept_side = match std::str::FromStr::from_str(&accept) {
                Ok(s) => s,
                Err(e) => {
                    return collaboration_error(
                        Some(&repository),
                        json,
                        "resolve",
                        "InvalidAcceptSide",
                        e,
                    );
                }
            };
            match kat::repository::resolve_conflicts::resolve_semantic_conflict(
                repo_root,
                &conflict_id,
                accept_side,
                &backend,
            ) {
                Ok(session) => resolution_success(
                    &repository,
                    json,
                    "semantic",
                    &conflict_id,
                    &accept.to_lowercase(),
                    session,
                ),
                Err(e) => {
                    collaboration_error(Some(&repository), json, "resolve", "ResolveFailed", e)
                }
            }
        }
        kat::cli::ResolveDomain::Physical {
            conflict_id,
            accept,
        } => {
            let accept_side = match std::str::FromStr::from_str(&accept) {
                Ok(s) => s,
                Err(e) => {
                    return collaboration_error(
                        Some(&repository),
                        json,
                        "resolve",
                        "InvalidAcceptSide",
                        e,
                    );
                }
            };
            match kat::repository::resolve_conflicts::resolve_physical_conflict(
                repo_root,
                &conflict_id,
                accept_side,
                &backend,
            ) {
                Ok(session) => resolution_success(
                    &repository,
                    json,
                    "physical",
                    &conflict_id,
                    &accept.to_lowercase(),
                    session,
                ),
                Err(e) => {
                    collaboration_error(Some(&repository), json, "resolve", "ResolveFailed", e)
                }
            }
        }
    }
}

fn print_repository_status_compact(status: &RepositoryStatus) {
    let stale = status.accountability.semantic_stale;
    let stale_suffix = if stale == 1 { "artifact" } else { "artifacts" };
    println!(
        "{} elements · {} relationships · {} violations · {} stale {}",
        status.knowledge.active_elements,
        status.knowledge.total_relationships,
        status.consistency.violations,
        stale,
        stale_suffix
    );
}

fn run_list(
    element_type_pos: Option<String>,
    type_flag: Option<String>,
    lifecycle_flag: Option<String>,
    json: bool,
) -> ExitCode {
    let type_arg = match (element_type_pos, type_flag) {
        (Some(pos), Some(flag)) => {
            if pos != flag {
                let msg =
                    format!("conflicting type arguments: positional '{pos}' and --type '{flag}'");
                if json {
                    MachinePresenter::present_error(None, "INVALID_ARGUMENTS", &msg);
                } else {
                    eprintln!("kat list: {msg}");
                }
                return ExitCode::FAILURE;
            }
            Some(pos)
        }
        (Some(pos), None) => Some(pos),
        (None, Some(flag)) => Some(flag),
        (None, None) => None,
    };

    let repository = match open_repository(Path::new(".")) {
        Ok(repository) => repository,
        Err(error) => {
            if json {
                MachinePresenter::present_error(None, "NotInRepository", &error.to_string());
            } else {
                eprintln!("kat list: {error}");
            }
            return ExitCode::FAILURE;
        }
    };

    let type_id = if let Some(ref arg) = type_arg {
        let context = match prepare_change(&repository) {
            Ok(context) => context,
            Err(error) => {
                if json {
                    MachinePresenter::present_error(
                        Some(&repository),
                        "QueryError",
                        &error.to_string(),
                    );
                } else {
                    eprintln!("kat list: {error}");
                }
                return ExitCode::FAILURE;
            }
        };
        match resolve_element_type(&context.ontology, arg) {
            Ok(resolved) => Some(resolved),
            Err(message) => {
                if json {
                    MachinePresenter::present_error(Some(&repository), "ResolveError", &message);
                } else {
                    eprintln!("kat list: {message}");
                }
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };

    let lifecycle = if let Some(ref flag) = lifecycle_flag {
        match flag.to_lowercase().as_str() {
            "active" => Some(Lifecycle::Active),
            "deprecated" => Some(Lifecycle::Deprecated),
            "superseded" => Some(Lifecycle::Superseded),
            _ => {
                let msg = format!(
                    "invalid lifecycle state '{flag}' (expected: active, deprecated, superseded)"
                );
                if json {
                    MachinePresenter::present_error(Some(&repository), "INVALID_ARGUMENTS", &msg);
                } else {
                    eprintln!("kat list: {msg}");
                }
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };

    let filter = ListFilter { type_id, lifecycle };

    match list_elements(&repository, filter) {
        Ok(elements) => {
            if json {
                MachinePresenter::present_success(&repository, &elements);
            } else {
                print_element_list(&elements);
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            if json {
                MachinePresenter::present_error(
                    Some(&repository),
                    "QueryError",
                    &error.to_string(),
                );
            } else {
                eprintln!("kat list: {error}");
            }
            ExitCode::FAILURE
        }
    }
}

fn print_element_list(elements: &[ElementView]) {
    if elements.is_empty() {
        println!("none");
        return;
    }

    println!("{:<10} {:<16} {:<11} TITLE", "ID", "TYPE", "STATE");
    for view in elements {
        let short_id = &view.element_id.to_string()[..8];
        let short_type = view
            .element
            .type_id
            .rsplit('/')
            .next()
            .unwrap_or(&view.element.type_id);
        let state = format_lifecycle(view.element.lifecycle);
        let title = view
            .element
            .properties
            .iter()
            .find(|(k, _)| k == "title")
            .and_then(|(_, v)| match v {
                PropertyValue::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .unwrap_or("none");

        println!("{short_id:<10} {short_type:<16} {state:<11} {title}");
    }
}

fn is_mutation_cmd(cmd: &str) -> bool {
    matches!(
        cmd,
        "update" | "deprecate" | "supersede" | "link" | "unlink" | "account"
    )
}

fn resolve_cli_element_id(
    repository: &Repository,
    input: &str,
    cmd: &str,
) -> Result<ElementId, ExitCode> {
    let res = if is_mutation_cmd(cmd) && has_draft_session(repository.root_dir()) {
        if let Ok(session) = read_draft_session(repository.root_dir()) {
            resolve_element_in_state(&session.working_state, input)
        } else {
            resolve_element_id(repository, input)
        }
    } else {
        resolve_element_id(repository, input)
    };

    match res {
        Ok(id) => Ok(id),
        Err(ResolveError::Ambiguous {
            input, candidates, ..
        }) => {
            eprintln!("kat {cmd}: error: element ID prefix '{input}' is ambiguous");
            eprintln!();
            eprintln!("matches:");
            for cand_id_str in &candidates {
                let show_info = ElementId::from_str(cand_id_str)
                    .ok()
                    .and_then(|id| show_element(repository, id).ok());
                if let Some(view) = show_info {
                    let short_type = view
                        .element
                        .type_id
                        .rsplit('/')
                        .next()
                        .unwrap_or(&view.element.type_id);
                    let title = view
                        .element
                        .properties
                        .iter()
                        .find(|(k, _)| k == "title")
                        .and_then(|(_, v)| match v {
                            PropertyValue::Text(t) => Some(t.as_str()),
                            _ => None,
                        })
                        .unwrap_or("none");
                    eprintln!("  {cand_id_str}  {short_type:<16}  {title}");
                } else {
                    eprintln!("  {cand_id_str}");
                }
            }
            Err(ExitCode::FAILURE)
        }
        Err(ResolveError::NotFound { input }) => {
            eprintln!("kat {cmd}: element {input} not found in the accepted state");
            Err(ExitCode::FAILURE)
        }
        Err(ResolveError::PrefixTooShort { input }) => {
            eprintln!(
                "kat {cmd}: identifier prefix '{input}' is too short (minimum 8 hex digits required)"
            );
            Err(ExitCode::FAILURE)
        }
        Err(ResolveError::InvalidIdentifier { input }) => {
            eprintln!("kat {cmd}: invalid element ID: {input}");
            Err(ExitCode::FAILURE)
        }
        Err(error) => {
            eprintln!("kat {cmd}: {error}");
            Err(ExitCode::FAILURE)
        }
    }
}

fn resolve_cli_relationship_id(
    repository: &Repository,
    input: &str,
    cmd: &str,
) -> Result<RelationshipId, ExitCode> {
    let res = if is_mutation_cmd(cmd) && has_draft_session(repository.root_dir()) {
        if let Ok(session) = read_draft_session(repository.root_dir()) {
            resolve_relationship_in_state(&session.working_state, input)
        } else {
            resolve_relationship_id(repository, input)
        }
    } else {
        resolve_relationship_id(repository, input)
    };

    match res {
        Ok(id) => Ok(id),
        Err(ResolveError::Ambiguous {
            input, candidates, ..
        }) => {
            eprintln!("kat {cmd}: error: relationship ID prefix '{input}' is ambiguous");
            eprintln!();
            eprintln!("matches:");
            for cand_id_str in candidates {
                eprintln!("  {cand_id_str}");
            }
            Err(ExitCode::FAILURE)
        }
        Err(ResolveError::NotFound { input }) => {
            eprintln!("kat {cmd}: relationship {input} not found in the accepted state");
            Err(ExitCode::FAILURE)
        }
        Err(ResolveError::PrefixTooShort { input }) => {
            eprintln!(
                "kat {cmd}: identifier prefix '{input}' is too short (minimum 8 hex digits required)"
            );
            Err(ExitCode::FAILURE)
        }
        Err(ResolveError::InvalidIdentifier { input }) => {
            eprintln!("kat {cmd}: invalid relationship ID: {input}");
            Err(ExitCode::FAILURE)
        }
        Err(error) => {
            eprintln!("kat {cmd}: {error}");
            Err(ExitCode::FAILURE)
        }
    }
}

// ---------------------------------------------------------------------------
// Centralized CLI Presentation Formatting Helpers
// (Ref: docs/cli-presentation.md)
// ---------------------------------------------------------------------------

/// Abbreviates a content-addressed `ObjectId` hex digest to 12 characters for display.
fn short_object_id(id: &ObjectId) -> String {
    let s = id.to_string();
    if s.len() >= 12 {
        s[..12].to_string()
    } else {
        s
    }
}

/// Formats an operation as a human-readable space-separated string.
fn format_operation_name(operation: &Operation) -> &'static str {
    match operation {
        Operation::CreateElement { .. } => "create element",
        Operation::UpdateElement { .. } => "update element",
        Operation::DeprecateElement { .. } => "deprecate element",
        Operation::Supersede { .. } => "supersede element",
        Operation::Link { .. } => "link",
        Operation::Unlink { .. } => "unlink",
        Operation::AccountArtifact { .. } => "account artifact",
        Operation::AdoptOntologyVersion { .. } => "adopt ontology version",
    }
}

/// Formats element lifecycle in lowercase.
fn format_lifecycle(lifecycle: Lifecycle) -> &'static str {
    match lifecycle {
        Lifecycle::Active => "active",
        Lifecycle::Deprecated => "deprecated",
        Lifecycle::Superseded => "superseded",
    }
}

/// Formats artifact semantic accountability status in lowercase.
fn format_semantic_accountability(
    status: kat::repository::query::SemanticAccountability,
) -> &'static str {
    match status {
        kat::repository::query::SemanticAccountability::Current => "current",
        kat::repository::query::SemanticAccountability::Stale => "stale",
        kat::repository::query::SemanticAccountability::Unaccounted => "unaccounted",
    }
}

/// Formats artifact physical accountability status in lowercase.
fn format_physical_accountability(
    status: Option<kat::repository::query::PhysicalAccountability>,
) -> &'static str {
    match status {
        Some(kat::repository::query::PhysicalAccountability::Current) => "current",
        Some(kat::repository::query::PhysicalAccountability::Modified) => "modified",
        Some(kat::repository::query::PhysicalAccountability::Missing) => "missing",
        Some(kat::repository::query::PhysicalAccountability::Unresolved) => "unresolved",
        None => "not-physical",
    }
}

fn print_repository_status(status: &RepositoryStatus) {
    println!("KAT repository");
    println!();
    println!("Repository");
    println!("  repository:  {}", status.repository_id);
    println!("  software:    {}", status.software_id);
    println!("  state:       {}", short_object_id(&status.state_id));

    if let Some(change_id) = status.change_id {
        println!("  change:      {}", short_object_id(&change_id));
    } else {
        println!("  change:      none");
    }
    println!("  ontology:    {}", short_object_id(&status.ontology_id));

    if let Some(ref latest) = status.latest_change {
        println!();
        println!("Latest change");
        println!("  revision:    {}", short_object_id(&latest.revision_id));
        println!("  operation:   {}", latest.operation_kind);
        println!(
            "  description: {}",
            latest.description.as_deref().unwrap_or("none")
        );
    }

    println!();
    println!("Knowledge");
    println!("  elements:       {}", status.knowledge.total_elements);
    println!("    active:        {}", status.knowledge.active_elements);
    println!(
        "    deprecated:    {}",
        status.knowledge.deprecated_elements
    );
    println!(
        "    superseded:    {}",
        status.knowledge.superseded_elements
    );
    println!("  relationships:  {}", status.knowledge.total_relationships);

    println!();
    println!("Consistency");
    println!(
        "  violations:             {}",
        status.consistency.violations
    );
    println!(
        "  unverified constraints: {}",
        status.consistency.unverified_constraints
    );

    println!();
    println!("Accountability");
    println!(
        "  semantic current:      {}",
        status.accountability.semantic_current
    );
    println!(
        "  semantic stale:        {}",
        status.accountability.semantic_stale
    );
    println!(
        "  semantic unaccounted:  {}",
        status.accountability.semantic_unaccounted
    );

    if let Some(ws) = &status.workspace {
        println!();
        println!("Workspace");
        println!("  id:          {}", ws.id.0);
        println!(
            "  base:        {}",
            short_object_id(&ws.base_revision.as_object_id())
        );
        println!(
            "  accepted semantic revision: {}",
            if ws.accepted_semantic_state_recorded {
                "recorded"
            } else {
                "unrecorded"
            }
        );

        let sem_str = match &ws.status.semantic {
            kat::domain::workspace::SemanticWorkspaceState::Clean => "clean".to_string(),
            kat::domain::workspace::SemanticWorkspaceState::Modified => "modified".to_string(),
            kat::domain::workspace::SemanticWorkspaceState::BaseMismatch(msg) => {
                format!("base mismatch ({})", msg)
            }
        };
        println!("  semantic:    {}", sem_str);

        let phys_str = match ws.status.physical {
            kat::domain::workspace::PhysicalWorkspaceState::Clean => "clean",
            kat::domain::workspace::PhysicalWorkspaceState::Modified => "modified",
        };
        println!("  physical:    {}", phys_str);

        let backend_str = match &ws.status.backend_consistency {
            kat::domain::workspace::BackendConsistency::Consistent => "consistent".to_string(),
            kat::domain::workspace::BackendConsistency::Mismatch(msg) => {
                format!("mismatch ({})", msg)
            }
        };
        println!("  backend:     {}", backend_str);

        match &ws.status.reconciliation {
            kat::domain::workspace::ReconciliationStatus::None => {
                println!("  reconciliation: none");
            }
            kat::domain::workspace::ReconciliationStatus::PreparedClean {
                target_revision, ..
            } => {
                println!("  reconciliation:");
                println!(
                    "    target:    {}",
                    short_object_id(&target_revision.as_object_id())
                );
                println!("    state:     prepared clean");
            }
            kat::domain::workspace::ReconciliationStatus::Conflicted {
                target_revision, ..
            } => {
                println!("  reconciliation:");
                println!(
                    "    target:    {}",
                    short_object_id(&target_revision.as_object_id())
                );
                println!("    state:     conflicted");
            }
        }
    }
}

/// Maps a CLI type argument to a canonical element type ID.
///
/// Fully-qualified IDs (containing `/`) pass through and are validated by the
/// engine against the repository ontology. Short names resolve to the unique
/// element type in the base ontology whose ID ends in `/short-name`
/// (e.g. `requirement` -> `kat.core/requirement`), so the authoritative base
/// ontology is the only source of type names — never a hardcoded CLI table.
fn resolve_element_type(ontology: &OntologyVersion, arg: &str) -> Result<String, String> {
    if arg.contains('/') {
        return Ok(arg.to_string());
    }
    let mut matches = ontology
        .element_types
        .iter()
        .filter(|definition| definition.type_id.rsplit('/').next() == Some(arg));
    match (matches.next(), matches.next()) {
        (Some(only), None) => Ok(only.type_id.clone()),
        (None, _) => Err(format!("unknown element type '{arg}'")),
        (Some(_), Some(_)) => Err(format!("ambiguous element type '{arg}'")),
    }
}

/// Resolves a CLI relationship-type argument: if it contains `/` it's returned
/// as-is (e.g. `kat.core/addresses`); otherwise it is looked up as a short name for a
/// relationship type in the base ontology whose ID ends in `/short-name`
/// (e.g. `addresses` -> `kat.core/addresses`), so the authoritative base
/// ontology is the only source of relationship type names — never a hardcoded CLI table.
fn resolve_relationship_type(ontology: &OntologyVersion, arg: &str) -> Result<String, String> {
    if arg.contains('/') {
        return Ok(arg.to_string());
    }
    let mut matches = ontology
        .relationship_types
        .iter()
        .filter(|definition| definition.type_id.rsplit('/').next() == Some(arg));
    match (matches.next(), matches.next()) {
        (Some(only), None) => Ok(only.type_id.clone()),
        (None, _) => Err(format!("unknown relationship type '{arg}'")),
        (Some(_), Some(_)) => Err(format!("ambiguous relationship type '{arg}'")),
    }
}

/// `kat create <type> --title "..." [--description "..."]` — run a
fn fail_mutation(cmd: &str, error: ChangeError) -> ExitCode {
    match error {
        ChangeError::Conflict => {
            let verb = match cmd {
                "create" => "creating",
                "update" => "updating",
                "deprecate" => "deprecating",
                "supersede" => "superseding",
                "link" => "linking",
                "unlink" => "unlinking",
                "account" => "accounting",
                _ => "modifying",
            };
            eprintln!(
                "kat {cmd}: the accepted repository state changed while {verb}; nothing was published. Re-run kat {cmd}."
            );
        }
        ChangeError::Precondition(
            kat::repository::change::PreconditionError::ElementNotActive(id),
        ) => {
            eprintln!("kat {cmd}: element {id} is not active in the base state");
        }
        ChangeError::Precondition(
            kat::repository::change::PreconditionError::RelationshipNotFound(id),
        ) if cmd == "unlink" => {
            eprintln!("kat unlink: relationship {id} not found in the accepted state");
        }
        other => eprintln!("kat {cmd}: {other}"),
    }
    ExitCode::FAILURE
}

fn execute_mutation(
    repository: &Repository,
    input: StagedOperationInput,
    description: Option<String>,
    cmd_name: &'static str,
    print_staged: impl FnOnce(&Operation, usize),
    print_published: impl FnOnce(&Operation, &PublishedChange),
) -> ExitCode {
    if has_draft_session(repository.root_dir()) {
        let mut session = match read_draft_session(repository.root_dir()) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("kat {cmd_name}: {err}");
                return ExitCode::FAILURE;
            }
        };
        let op = match stage_operation_into_session(repository, &mut session, input) {
            Ok(op) => op,
            Err(err) => return fail_mutation(cmd_name, err),
        };
        print_staged(&op, session.operations.len());
        ExitCode::SUCCESS
    } else {
        let (op, published) = match publish_single_operation(repository, input, description) {
            Ok(res) => res,
            Err(err) => return fail_mutation(cmd_name, err),
        };
        print_published(&op, &published);
        ExitCode::SUCCESS
    }
}

fn run_create(
    type_arg: String,
    title: String,
    description: Option<String>,
    locator: Option<String>,
) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repository) => repository,
        Err(error) => {
            eprintln!("kat create: {error}");
            return ExitCode::FAILURE;
        }
    };
    let context = match prepare_change(&repository) {
        Ok(context) => context,
        Err(error) => return fail_mutation("create", error),
    };
    let type_id = match resolve_element_type(&context.ontology, &type_arg) {
        Ok(type_id) => type_id,
        Err(message) => {
            eprintln!("kat create: {message}");
            return ExitCode::FAILURE;
        }
    };
    let element_id = ElementId::new();
    let mut properties = vec![("title".to_string(), PropertyValue::Text(title))];
    if let Some(desc) = description {
        properties.push(("description".to_string(), PropertyValue::Text(desc)));
    }
    if let Some(loc) = locator {
        let mat_id = match kat::repository::workspace::fs_resolve_working_materialization(
            repository.root_dir(),
            std::path::Path::new(&loc),
        ) {
            Ok(kat::domain::workspace::MaterializationResolution::File(id))
            | Ok(kat::domain::workspace::MaterializationResolution::Directory(id))
            | Ok(kat::domain::workspace::MaterializationResolution::Symlink(id)) => id,
            _ => {
                eprintln!("kat create: missing materialization for locator '{loc}'");
                return ExitCode::FAILURE;
            }
        };
        properties.push((
            kat::domain::property::PROPERTY_ARTIFACT_LOCATOR.to_string(),
            PropertyValue::Text(loc),
        ));
        properties.push((
            kat::domain::property::PROPERTY_ARTIFACT_MATERIALIZATION_ID.to_string(),
            PropertyValue::Bytes(mat_id.into_bytes().to_vec()),
        ));
    }
    let input = StagedOperationInput::CreateElement(CreateElementInput {
        element_id,
        type_id,
        properties,
    });
    execute_mutation(
        &repository,
        input,
        None,
        "create",
        |op, count| {
            println!("staged create element");
            println!("  element_id:        {element_id}");
            if let Operation::CreateElement { new_version } = op {
                println!("  version_id:        {new_version}");
            }
            println!("  change operations: {count}");
        },
        |op, published| {
            let prepared = &published.persisted.prepared;
            println!("element_id: {element_id}");
            if let Operation::CreateElement { new_version } = op {
                println!("version_id: {new_version}");
            }
            println!("state_id: {}", prepared.state_id);
            println!("change_id: {}", prepared.change.change_id);
            println!("change_revision_id: {}", prepared.change_revision_id);
        },
    )
}

fn run_update(
    element_id_str: String,
    title: Option<String>,
    description: Option<String>,
    locator: Option<String>,
    clear_locator: bool,
) -> ExitCode {
    if title.is_none() && description.is_none() && locator.is_none() && !clear_locator {
        eprintln!(
            "kat update: at least one property flag (--title, --description, --locator, --clear-locator) must be supplied"
        );
        return ExitCode::FAILURE;
    }
    let repository = match open_repository(Path::new(".")) {
        Ok(repository) => repository,
        Err(error) => {
            eprintln!("kat update: {error}");
            return ExitCode::FAILURE;
        }
    };
    let element_id = match resolve_cli_element_id(&repository, &element_id_str, "update") {
        Ok(id) => id,
        Err(code) => return code,
    };

    let previous_version_id = if has_draft_session(repository.root_dir()) {
        let session = match read_draft_session(repository.root_dir()) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("kat update: {err}");
                return ExitCode::FAILURE;
            }
        };
        match session
            .working_state
            .elements
            .iter()
            .find(|e| e.element_id == element_id)
        {
            Some(entry) => entry.version,
            None => {
                eprintln!("kat update: element {element_id} not found in base state");
                return ExitCode::FAILURE;
            }
        }
    } else {
        let context = match prepare_change(&repository) {
            Ok(c) => c,
            Err(err) => return fail_mutation("update", err),
        };
        match context
            .base_state
            .elements
            .iter()
            .find(|e| e.element_id == element_id)
        {
            Some(entry) => entry.version,
            None => {
                eprintln!("kat update: element {element_id} not found in the base state");
                return ExitCode::FAILURE;
            }
        }
    };

    let mut properties = Vec::new();
    if let Some(t) = title {
        properties.push(("title".to_string(), PropertyValue::Text(t)));
    }
    if let Some(d) = description {
        properties.push(("description".to_string(), PropertyValue::Text(d)));
    }
    if let Some(loc) = locator {
        let mat_id = match kat::repository::workspace::fs_resolve_working_materialization(
            repository.root_dir(),
            std::path::Path::new(&loc),
        ) {
            Ok(kat::domain::workspace::MaterializationResolution::File(id))
            | Ok(kat::domain::workspace::MaterializationResolution::Directory(id))
            | Ok(kat::domain::workspace::MaterializationResolution::Symlink(id)) => id,
            _ => {
                eprintln!("kat update: missing materialization for locator '{loc}'");
                return ExitCode::FAILURE;
            }
        };
        properties.push((
            kat::domain::property::PROPERTY_ARTIFACT_LOCATOR.to_string(),
            PropertyValue::Text(loc),
        ));
        properties.push((
            kat::domain::property::PROPERTY_ARTIFACT_MATERIALIZATION_ID.to_string(),
            PropertyValue::Bytes(mat_id.into_bytes().to_vec()),
        ));
    }
    if clear_locator {
        properties.push((
            kat::domain::property::PROPERTY_ARTIFACT_LOCATOR.to_string(),
            PropertyValue::Null,
        ));
        properties.push((
            kat::domain::property::PROPERTY_ARTIFACT_MATERIALIZATION_ID.to_string(),
            PropertyValue::Null,
        ));
    }

    let input = StagedOperationInput::UpdateElement(UpdateElementInput {
        element_id,
        expected_version: previous_version_id,
        properties,
    });

    execute_mutation(
        &repository,
        input,
        None,
        "update",
        |op, count| {
            println!("staged update element");
            println!("  element_id:        {element_id}");
            if let Operation::UpdateElement { new_version, .. } = op {
                println!("  version_id:        {new_version}");
            }
            println!("  change operations: {count}");
        },
        |op, published| {
            let prepared = &published.persisted.prepared;
            println!("element_id: {element_id}");
            println!("previous_version_id: {previous_version_id}");
            if let Operation::UpdateElement { new_version, .. } = op {
                println!("version_id: {new_version}");
            }
            println!("state_id: {}", prepared.state_id);
            println!("change_id: {}", prepared.change.change_id);
            println!("change_revision_id: {}", prepared.change_revision_id);
        },
    )
}

fn run_deprecate(element_id_str: String) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repository) => repository,
        Err(error) => {
            eprintln!("kat deprecate: {error}");
            return ExitCode::FAILURE;
        }
    };
    let element_id = match resolve_cli_element_id(&repository, &element_id_str, "deprecate") {
        Ok(id) => id,
        Err(code) => return code,
    };

    let expected_version = if has_draft_session(repository.root_dir()) {
        let session = match read_draft_session(repository.root_dir()) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("kat deprecate: {err}");
                return ExitCode::FAILURE;
            }
        };
        match session
            .working_state
            .elements
            .iter()
            .find(|e| e.element_id == element_id)
        {
            Some(entry) => entry.version,
            None => {
                eprintln!("kat deprecate: element {element_id} not found in base state");
                return ExitCode::FAILURE;
            }
        }
    } else {
        let context = match prepare_change(&repository) {
            Ok(c) => c,
            Err(err) => return fail_mutation("deprecate", err),
        };
        match context
            .base_state
            .elements
            .iter()
            .find(|e| e.element_id == element_id)
        {
            Some(entry) => entry.version,
            None => {
                eprintln!("kat deprecate: element {element_id} not found in the base state");
                return ExitCode::FAILURE;
            }
        }
    };

    let input = StagedOperationInput::DeprecateElement(DeprecateElementInput {
        element_id,
        expected_version,
    });

    execute_mutation(
        &repository,
        input,
        None,
        "deprecate",
        |op, count| {
            println!("staged deprecate element");
            println!("  element_id:        {element_id}");
            if let Operation::DeprecateElement { new_version, .. } = op {
                println!("  version_id:        {new_version}");
            }
            println!("  change operations: {count}");
        },
        |op, published| {
            let prepared = &published.persisted.prepared;
            println!("element_id: {element_id}");
            println!("previous_version_id: {expected_version}");
            if let Operation::DeprecateElement { new_version, .. } = op {
                println!("version_id: {new_version}");
            }
            println!("state_id: {}", prepared.state_id);
            println!("change_id: {}", prepared.change.change_id);
            println!("change_revision_id: {}", prepared.change_revision_id);
        },
    )
}

fn run_supersede(
    existing_id_str: String,
    replacement_type: String,
    title: String,
    description: Option<String>,
) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repository) => repository,
        Err(error) => {
            eprintln!("kat supersede: {error}");
            return ExitCode::FAILURE;
        }
    };
    let existing_element_id =
        match resolve_cli_element_id(&repository, &existing_id_str, "supersede") {
            Ok(id) => id,
            Err(code) => return code,
        };
    let context = match prepare_change(&repository) {
        Ok(context) => context,
        Err(error) => return fail_mutation("supersede", error),
    };
    let replacement_type_id = match resolve_element_type(&context.ontology, &replacement_type) {
        Ok(id) => id,
        Err(message) => {
            eprintln!("kat supersede: {message}");
            return ExitCode::FAILURE;
        }
    };

    let expected_existing_version = if has_draft_session(repository.root_dir()) {
        let session = match read_draft_session(repository.root_dir()) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("kat supersede: {err}");
                return ExitCode::FAILURE;
            }
        };
        match session
            .working_state
            .elements
            .iter()
            .find(|e| e.element_id == existing_element_id)
        {
            Some(entry) => entry.version,
            None => {
                eprintln!("kat supersede: element {existing_element_id} not found in base state");
                return ExitCode::FAILURE;
            }
        }
    } else {
        match context
            .base_state
            .elements
            .iter()
            .find(|e| e.element_id == existing_element_id)
        {
            Some(entry) => entry.version,
            None => {
                eprintln!(
                    "kat supersede: element {existing_element_id} not found in the base state"
                );
                return ExitCode::FAILURE;
            }
        }
    };

    let replacement_element_id = ElementId::new();
    let relationship_id = RelationshipId::new();
    let mut replacement_properties = vec![("title".to_string(), PropertyValue::Text(title))];
    if let Some(desc) = description {
        replacement_properties.push(("description".to_string(), PropertyValue::Text(desc)));
    }

    let input = StagedOperationInput::SupersedeElement(SupersedeElementInput {
        existing_element_id,
        expected_existing_version,
        replacement_element_id,
        replacement_type_id,
        replacement_properties,
        relationship_id,
    });

    execute_mutation(
        &repository,
        input,
        None,
        "supersede",
        |_op, count| {
            println!("staged supersede element");
            println!("  existing_element_id:    {existing_element_id}");
            println!("  replacement_element_id: {replacement_element_id}");
            println!("  change operations:      {count}");
        },
        |op, published| {
            let prepared = &published.persisted.prepared;
            if let Operation::Supersede {
                existing_element,
                expected_existing_version,
                replacement_element,
                replacement_version,
                superseding_relationship,
            } = op
            {
                let superseded_version = prepared
                    .creation
                    .candidate_state
                    .elements
                    .iter()
                    .find(|e| e.element_id == *existing_element)
                    .map(|e| e.version)
                    .unwrap_or(*expected_existing_version);
                println!("existing_element_id: {existing_element}");
                println!("previous_version_id: {expected_existing_version}");
                println!("superseded_version_id: {superseded_version}");
                println!();
                println!("replacement_element_id: {replacement_element}");
                println!("replacement_version_id: {replacement_version}");
                println!();
                println!("relationship_id: {relationship_id}");
                println!("relationship_version_id: {superseding_relationship}");
                println!();
            }
            println!("state_id: {}", prepared.state_id);
            println!("change_id: {}", prepared.change.change_id);
            println!("change_revision_id: {}", prepared.change_revision_id);
        },
    )
}

fn run_link(
    relationship_type_arg: String,
    source_element_id_str: String,
    target_element_id_str: String,
    description: Option<String>,
) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repository) => repository,
        Err(error) => {
            eprintln!("kat link: {error}");
            return ExitCode::FAILURE;
        }
    };
    let source_element_id =
        match resolve_cli_element_id(&repository, &source_element_id_str, "link") {
            Ok(id) => id,
            Err(code) => return code,
        };
    let target_element_id =
        match resolve_cli_element_id(&repository, &target_element_id_str, "link") {
            Ok(id) => id,
            Err(code) => return code,
        };
    let context = match prepare_change(&repository) {
        Ok(context) => context,
        Err(error) => return fail_mutation("link", error),
    };
    let relationship_type_id =
        match resolve_relationship_type(&context.ontology, &relationship_type_arg) {
            Ok(id) => id,
            Err(message) => {
                eprintln!("kat link: {message}");
                return ExitCode::FAILURE;
            }
        };

    let relationship_id = RelationshipId::new();
    let input = StagedOperationInput::LinkElement(LinkElementInput {
        relationship_id,
        relationship_type_id,
        source_element_id,
        target_element_id,
        properties: vec![],
    });

    execute_mutation(
        &repository,
        input,
        description,
        "link",
        |_op, count| {
            println!("staged link");
            println!("  relationship_id:   {relationship_id}");
            println!("  change operations: {count}");
        },
        |op, published| {
            let prepared = &published.persisted.prepared;
            println!("relationship_id: {relationship_id}");
            if let Operation::Link {
                new_relationship_version,
            } = op
            {
                println!("relationship_version_id: {new_relationship_version}");
            }
            println!("source_element_id: {source_element_id}");
            println!("target_element_id: {target_element_id}");
            println!("state_id: {}", prepared.state_id);
            println!("change_id: {}", prepared.change.change_id);
            println!("change_revision_id: {}", prepared.change_revision_id);
        },
    )
}

fn run_unlink(relationship_id_str: String, description: Option<String>) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repository) => repository,
        Err(error) => {
            eprintln!("kat unlink: {error}");
            return ExitCode::FAILURE;
        }
    };
    let relationship_id =
        match resolve_cli_relationship_id(&repository, &relationship_id_str, "unlink") {
            Ok(id) => id,
            Err(code) => return code,
        };

    let expected_version = if has_draft_session(repository.root_dir()) {
        let session = match read_draft_session(repository.root_dir()) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("kat unlink: {err}");
                return ExitCode::FAILURE;
            }
        };
        match session
            .working_state
            .relationships
            .iter()
            .find(|r| r.relationship_id == relationship_id)
        {
            Some(entry) => entry.version,
            None => {
                eprintln!("kat unlink: relationship {relationship_id} not found in base state");
                return ExitCode::FAILURE;
            }
        }
    } else {
        let context = match prepare_change(&repository) {
            Ok(context) => context,
            Err(error) => return fail_mutation("unlink", error),
        };
        match context
            .base_state
            .relationships
            .iter()
            .find(|r| r.relationship_id == relationship_id)
        {
            Some(entry) => entry.version,
            None => {
                eprintln!(
                    "kat unlink: relationship {relationship_id} not found in the accepted state"
                );
                return ExitCode::FAILURE;
            }
        }
    };

    let input = StagedOperationInput::UnlinkElement(UnlinkElementInput {
        relationship_id,
        expected_version,
    });

    execute_mutation(
        &repository,
        input,
        description,
        "unlink",
        |_op, count| {
            println!("staged unlink");
            println!("  relationship_id:   {relationship_id}");
            println!("  change operations: {count}");
        },
        |_op, published| {
            let prepared = &published.persisted.prepared;
            println!("relationship_id: {relationship_id}");
            println!("state_id: {}", prepared.state_id);
            println!("change_id: {}", prepared.change.change_id);
            println!("change_revision_id: {}", prepared.change_revision_id);
        },
    )
}

fn run_account(artifact_id_str: String, description: Option<String>) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repository) => repository,
        Err(error) => {
            eprintln!("kat account: {error}");
            return ExitCode::FAILURE;
        }
    };
    let artifact_id = match resolve_cli_element_id(&repository, &artifact_id_str, "account") {
        Ok(id) => id,
        Err(code) => return code,
    };
    let mut staged_inputs = Vec::new();
    let expected_version = if kat::repository::session::has_draft_session(repository.root_dir()) {
        let session = match kat::repository::session::read_draft_session(repository.root_dir()) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("kat account: {err}");
                return ExitCode::FAILURE;
            }
        };
        match session
            .working_state
            .elements
            .iter()
            .find(|e| e.element_id == artifact_id)
        {
            Some(e) => e.version,
            None => {
                eprintln!("kat account: element {artifact_id} not found in base state");
                return ExitCode::FAILURE;
            }
        }
    } else {
        let context = match prepare_change(&repository) {
            Ok(c) => c,
            Err(err) => return fail_mutation("account", err),
        };
        match context
            .base_state
            .elements
            .iter()
            .find(|e| e.element_id == artifact_id)
        {
            Some(e) => e.version,
            None => {
                eprintln!("kat account: element {artifact_id} not found in the base state");
                return ExitCode::FAILURE;
            }
        }
    };

    let (mut staged_properties, current_locator, current_properties) =
        if kat::repository::session::has_draft_session(repository.root_dir()) {
            let session =
                kat::repository::session::read_draft_session(repository.root_dir()).unwrap();
            let (props, _) = session
                .staged_element_versions
                .iter()
                .find(|ev| ev.element_id == artifact_id)
                .map(|ev| (ev.properties.clone(), true))
                .unwrap_or_else(|| {
                    let base_version_id = session
                        .working_state
                        .elements
                        .iter()
                        .find(|e| e.element_id == artifact_id)
                        .map(|e| e.version)
                        .unwrap();
                    let bytes = repository.object_store().get(base_version_id).unwrap();
                    let obj = kat::encoding::decode_canonical(&bytes).unwrap();
                    if let kat::encoding::object::CanonicalPayload::KnowledgeElementVersion(ev) =
                        obj.payload
                    {
                        (ev.properties, false)
                    } else {
                        (Vec::new(), false)
                    }
                });
            let loc = props
                .iter()
                .find(|(k, _)| k == kat::domain::property::PROPERTY_ARTIFACT_LOCATOR)
                .and_then(|(_, v)| {
                    if let PropertyValue::Text(s) = v {
                        Some(s.clone())
                    } else {
                        None
                    }
                });
            (props.clone(), loc, props)
        } else {
            let context = kat::repository::change::prepare_change(&repository).unwrap();
            let base_version_id = context
                .base_state
                .elements
                .iter()
                .find(|e| e.element_id == artifact_id)
                .map(|e| e.version)
                .unwrap();
            let bytes = repository.object_store().get(base_version_id).unwrap();
            let obj = kat::encoding::decode_canonical(&bytes).unwrap();
            if let kat::encoding::object::CanonicalPayload::KnowledgeElementVersion(ev) =
                obj.payload
            {
                let loc = ev
                    .properties
                    .iter()
                    .find(|(k, _)| k == kat::domain::property::PROPERTY_ARTIFACT_LOCATOR)
                    .and_then(|(_, v)| {
                        if let PropertyValue::Text(s) = v {
                            Some(s.clone())
                        } else {
                            None
                        }
                    });
                (ev.properties.clone(), loc, ev.properties)
            } else {
                (Vec::new(), None, Vec::new())
            }
        };

    if let Some(loc) = current_locator {
        let mat_id = match kat::repository::workspace::fs_resolve_working_materialization(
            repository.root_dir(),
            std::path::Path::new(&loc),
        ) {
            Ok(kat::domain::workspace::MaterializationResolution::File(id))
            | Ok(kat::domain::workspace::MaterializationResolution::Directory(id))
            | Ok(kat::domain::workspace::MaterializationResolution::Symlink(id)) => id,
            _ => {
                eprintln!("kat account: missing materialization for locator '{loc}'");
                return ExitCode::FAILURE;
            }
        };
        // Update the materialization-id
        let new_val = PropertyValue::Bytes(mat_id.into_bytes().to_vec());
        if let Some((_, v)) = staged_properties
            .iter_mut()
            .find(|(k, _)| k == kat::domain::property::PROPERTY_ARTIFACT_MATERIALIZATION_ID)
        {
            *v = new_val;
        } else {
            staged_properties.push((
                kat::domain::property::PROPERTY_ARTIFACT_MATERIALIZATION_ID.to_string(),
                new_val,
            ));
            staged_properties.sort_by(|a, b| a.0.len().cmp(&b.0.len()).then_with(|| a.0.cmp(&b.0)));
        }
        let mut properties_changed = staged_properties.len() != current_properties.len();
        if !properties_changed {
            for (k, v) in &staged_properties {
                if let Some((_, old_v)) = current_properties.iter().find(|(ok, _)| ok == k) {
                    if v != old_v {
                        properties_changed = true;
                        break;
                    }
                } else {
                    properties_changed = true;
                    break;
                }
            }
        }

        if properties_changed {
            staged_inputs.push(StagedOperationInput::UpdateElement(UpdateElementInput {
                element_id: artifact_id,
                expected_version,
                properties: staged_properties,
            }));
        }
    }

    staged_inputs.push(StagedOperationInput::AccountArtifact(
        AccountArtifactInput { artifact_id },
    ));

    // In a batch context, we have to stage these using the session manually since execute_mutation takes a single StagedOperationInput.
    // Let's implement batch execution for account.
    if kat::repository::session::has_draft_session(repository.root_dir()) {
        let mut session = match kat::repository::session::read_draft_session(repository.root_dir())
        {
            Ok(s) => s,
            Err(err) => {
                eprintln!("kat account: {err}");
                return ExitCode::FAILURE;
            }
        };
        let initial_len = session.operations.len();
        for input in staged_inputs {
            match kat::repository::change::stage_operation_into_session(
                &repository,
                &mut session,
                input,
            ) {
                Ok(_) => {}
                Err(kat::repository::change::ChangeError::Precondition(
                    kat::repository::change::PreconditionError::NoEffectiveChange,
                )) => {}
                Err(err) => return fail_mutation("account", err),
            }
        }
        if session.operations.len() == initial_len {
            println!(
                "artifact {} is already up to date (no effective change)",
                artifact_id
            );
        } else {
            println!("staged account artifact");
            println!("  artifact_id:       {artifact_id}");
            println!("  change operations: {}", session.operations.len());
        }
        ExitCode::SUCCESS
    } else {
        let _ = match kat::repository::session::begin_draft_session(&repository, None) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("kat account: {err}");
                return ExitCode::FAILURE;
            }
        };
        let mut session = match kat::repository::change::stage_batch_operations_into_session(
            &repository,
            staged_inputs,
        ) {
            Ok((_, updated_session)) => updated_session,
            Err(err) => {
                let _ = kat::repository::session::abort_draft_session(repository.root_dir());
                return fail_mutation("account", err);
            }
        };
        if session.operations.is_empty() {
            let _ = kat::repository::session::abort_draft_session(repository.root_dir());
            println!(
                "artifact {} is already up to date (no effective change)",
                artifact_id
            );
            return ExitCode::SUCCESS;
        }
        session.description = description;
        let published = match kat::repository::change::commit_session_direct(&repository, &session)
        {
            Ok(p) => p,
            Err(err) => return fail_mutation("account", err),
        };
        let prepared = &published.published_change.persisted.prepared;
        println!("artifact_id: {artifact_id}");
        println!("state_id: {}", prepared.state_id);
        println!("change_id: {}", prepared.change.change_id);
        println!("change_revision_id: {}", prepared.change_revision_id);
        let _ = kat::repository::session::abort_draft_session(repository.root_dir());
        ExitCode::SUCCESS
    }
}

fn run_show(element_id_str: String, compact: bool, json: bool) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repository) => repository,
        Err(error) => {
            if json {
                MachinePresenter::present_error(None, "NotInRepository", &error.to_string());
            } else {
                eprintln!("kat show: {error}");
            }
            return ExitCode::FAILURE;
        }
    };

    let element_id = match resolve_element_id(&repository, &element_id_str) {
        Ok(id) => id,
        Err(err) => {
            if json {
                MachinePresenter::present_error_with_details(
                    Some(&repository),
                    "ResolveError",
                    &err.to_string(),
                    serde_json::json!({ "input": element_id_str }),
                );
            } else {
                let _ = resolve_cli_element_id(&repository, &element_id_str, "show");
            }
            return ExitCode::FAILURE;
        }
    };

    match show_element(&repository, element_id) {
        Ok(view) => {
            if json {
                MachinePresenter::present_success(&repository, &view);
            } else if compact {
                print_show_element_view_compact(&view);
            } else {
                print_show_element_view(&view);
            }
            ExitCode::SUCCESS
        }
        Err(QueryError::ElementNotFound(id)) => {
            if json {
                MachinePresenter::present_error_with_details(
                    Some(&repository),
                    "ResolveError",
                    &format!("element {id} not found in the accepted state"),
                    serde_json::json!({ "element_id": id }),
                );
            } else {
                eprintln!("kat show: element {id} not found in the accepted state");
            }
            ExitCode::FAILURE
        }
        Err(error) => {
            if json {
                MachinePresenter::present_error(
                    Some(&repository),
                    "QueryError",
                    &error.to_string(),
                );
            } else {
                eprintln!("kat show: {error}");
            }
            ExitCode::FAILURE
        }
    }
}

fn print_show_element_view_compact(view: &kat::repository::query::ElementView) {
    let id_short = &view.element_id.to_string()[..8];
    let type_short = view
        .element
        .type_id
        .rsplit('/')
        .next()
        .unwrap_or(&view.element.type_id);
    let state_short = format_lifecycle(view.element.lifecycle);
    let title = view
        .element
        .properties
        .iter()
        .find(|(k, _)| k == "title")
        .and_then(|(_, v)| match v {
            PropertyValue::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .unwrap_or("none");
    println!("{id_short}  {type_short:<16}  {state_short:<10}  {title}");
}

fn print_show_element_view(view: &kat::repository::query::ElementView) {
    println!("Element {}", view.element_id);
    println!();
    println!("Identity");
    println!("  version:     {}", short_object_id(&view.version_id));
    println!("  type:        {}", short_type(&view.element.type_id));
    println!(
        "  lifecycle:   {}",
        format_lifecycle(view.element.lifecycle)
    );

    println!();
    println!("Details");
    let title = view
        .element
        .properties
        .iter()
        .find(|(k, _)| k == "title")
        .and_then(|(_, v)| match v {
            PropertyValue::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .unwrap_or("none");
    println!("  title:       {title}");

    let description = view
        .element
        .properties
        .iter()
        .find(|(k, _)| k == "description")
        .and_then(|(_, v)| match v {
            PropertyValue::Text(d) => Some(d.as_str()),
            _ => None,
        })
        .unwrap_or("none");
    println!("  description: {description}");

    println!();
    println!("Properties");
    let other_props: Vec<_> = view
        .element
        .properties
        .iter()
        .filter(|(k, _)| k != "title" && k != "description")
        .collect();
    if other_props.is_empty() {
        println!("  none");
    } else {
        for (k, v) in other_props {
            println!("  {k}: {v}");
        }
    }

    println!();
    println!("Relationships");
    let has_incoming = !view.relationships.incoming.is_empty();
    let has_outgoing = !view.relationships.outgoing.is_empty();

    if !has_incoming && !has_outgoing {
        println!("  none");
    } else {
        println!("  DIR  REL ID    TYPE             ELEMENT   TITLE");
        for rel in &view.relationships.incoming {
            let rel_short_id = &rel.relationship_id.to_string()[..8];
            let short_type = rel
                .relationship_type_id
                .rsplit('/')
                .next()
                .unwrap_or(&rel.relationship_type_id);
            let elem_short_id = &rel.other_element_id.to_string()[..8];
            let title = rel.other_title.as_deref().unwrap_or("none");
            println!("  in   {rel_short_id:<9} {short_type:<16} {elem_short_id:<9} {title}");
        }
        for rel in &view.relationships.outgoing {
            let rel_short_id = &rel.relationship_id.to_string()[..8];
            let short_type = rel
                .relationship_type_id
                .rsplit('/')
                .next()
                .unwrap_or(&rel.relationship_type_id);
            let elem_short_id = &rel.other_element_id.to_string()[..8];
            let title = rel.other_title.as_deref().unwrap_or("none");
            println!("  out  {rel_short_id:<9} {short_type:<16} {elem_short_id:<9} {title}");
        }
    }
}

fn cmd_history(
    oneline: bool,
    limit: Option<usize>,
    element_str: Option<String>,
    compact: bool,
    json: bool,
) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repository) => repository,
        Err(error) => {
            if json {
                MachinePresenter::present_error(None, "NotInRepository", &error.to_string());
            } else {
                eprintln!("kat history: {error}");
            }
            return ExitCode::FAILURE;
        }
    };

    let target_element_id = if let Some(ref el) = element_str {
        match resolve_element_id(&repository, el) {
            Ok(id) => Some(id),
            Err(err) => {
                if json {
                    MachinePresenter::present_error_with_details(
                        Some(&repository),
                        "ResolveError",
                        &err.to_string(),
                        serde_json::json!({ "input": el }),
                    );
                } else {
                    let _ = resolve_cli_element_id(&repository, el, "history");
                }
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };

    if limit == Some(0) {
        if json {
            MachinePresenter::present_error(
                Some(&repository),
                "INVALID_ARGUMENTS",
                "kat history: --limit must be at least 1",
            );
        } else {
            eprintln!("kat history: --limit must be at least 1");
        }
        return ExitCode::FAILURE;
    }

    match history(&repository) {
        Ok(mut entries) => {
            if let Some(target_id) = target_element_id {
                entries.retain(|e| {
                    history_entry_touches_element(&repository, e, target_id).unwrap_or(false)
                });
            }

            if let Some(l) = limit {
                entries.truncate(l);
            }

            if json {
                MachinePresenter::present_success(&repository, &entries);
            } else {
                let is_compact = oneline || compact;
                if !is_compact {
                    let count = entries.len();
                    let noun = if count == 1 { "revision" } else { "revisions" };
                    println!("Accepted change history ({count} {noun})");
                    println!();
                }
                for (i, entry) in entries.iter().enumerate() {
                    if is_compact {
                        print_history_entry_oneline(&repository, entry);
                    } else {
                        if i > 0 {
                            println!();
                        }
                        print_history_entry(entry);
                    }
                }
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            if json {
                MachinePresenter::present_error(
                    Some(&repository),
                    "QueryError",
                    &error.to_string(),
                );
            } else {
                eprintln!("kat history: {error}");
            }
            ExitCode::FAILURE
        }
    }
}

fn print_history_entry_oneline(repository: &Repository, entry: &HistoryEntry) {
    let rev_short = short_object_id(&entry.revision_id);
    let op_summary = if entry.change.operations.len() == 1 {
        format_operation_name(&entry.change.operations[0])
    } else {
        &format!("{} operations", entry.change.operations.len())
    };

    let detail = if let Some(desc) = &entry.change.description {
        desc.clone()
    } else if entry.change.operations.len() == 1 {
        get_operation_title(repository.object_store(), &entry.change.operations[0])
            .unwrap_or_else(|| "none".into())
    } else {
        "none".into()
    };

    println!("{rev_short}  {op_summary:<18}  {detail}");
}

fn get_operation_title(store: &ObjectStore, op: &Operation) -> Option<String> {
    match op {
        Operation::CreateElement { new_version } | Operation::UpdateElement { new_version, .. } => {
            if let Some(CanonicalPayload::KnowledgeElementVersion(ev)) = store
                .get(*new_version)
                .ok()
                .and_then(|b| decode_canonical(&b).ok())
                .map(|o| o.payload)
            {
                return ev.properties.iter().find(|(k, _)| k == "title").and_then(
                    |(_, v)| match v {
                        PropertyValue::Text(t) => Some(t.clone()),
                        _ => None,
                    },
                );
            }
        }
        Operation::Supersede {
            replacement_version,
            ..
        } => {
            if let Some(CanonicalPayload::KnowledgeElementVersion(ev)) = store
                .get(*replacement_version)
                .ok()
                .and_then(|b| decode_canonical(&b).ok())
                .map(|o| o.payload)
            {
                return ev.properties.iter().find(|(k, _)| k == "title").and_then(
                    |(_, v)| match v {
                        PropertyValue::Text(t) => Some(t.clone()),
                        _ => None,
                    },
                );
            }
        }
        _ => {}
    }
    None
}

fn run_trace(
    element_id_str: String,
    paths: bool,
    max_depth: Option<usize>,
    compact: bool,
    json: bool,
) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repository) => repository,
        Err(error) => {
            if json {
                MachinePresenter::present_error(None, "NotInRepository", &error.to_string());
            } else {
                eprintln!("kat trace: {error}");
            }
            return ExitCode::FAILURE;
        }
    };

    let element_id = match resolve_element_id(&repository, &element_id_str) {
        Ok(id) => id,
        Err(err) => {
            if json {
                MachinePresenter::present_error_with_details(
                    Some(&repository),
                    "ResolveError",
                    &err.to_string(),
                    serde_json::json!({ "input": element_id_str }),
                );
            } else {
                let _ = resolve_cli_element_id(&repository, &element_id_str, "trace");
            }
            return ExitCode::FAILURE;
        }
    };

    match trace_origin(&repository, element_id, max_depth) {
        Ok(result) => {
            if json {
                MachinePresenter::present_success(&repository, &result);
            } else if compact {
                print_trace_result_compact(&repository, &result);
            } else if paths {
                print_trace_result_paths(&repository, &result);
            } else {
                print_trace_result_tree(&repository, &result);
            }
            ExitCode::SUCCESS
        }
        Err(QueryError::ElementNotFound(id)) => {
            if json {
                MachinePresenter::present_error_with_details(
                    Some(&repository),
                    "ResolveError",
                    &format!("element {id} not found in the accepted state"),
                    serde_json::json!({ "element_id": id }),
                );
            } else {
                eprintln!("kat trace: element {id} not found in the accepted state");
            }
            ExitCode::FAILURE
        }
        Err(QueryError::InvalidMaxDepth(depth)) => {
            if json {
                MachinePresenter::present_error(
                    Some(&repository),
                    "INVALID_ARGUMENTS",
                    &format!("max depth must be greater than 0, got {depth}"),
                );
            } else {
                eprintln!("kat trace: max depth must be greater than 0, got {depth}");
            }
            ExitCode::FAILURE
        }
        Err(error) => {
            if json {
                MachinePresenter::present_error(
                    Some(&repository),
                    "QueryError",
                    &error.to_string(),
                );
            } else {
                eprintln!("kat trace: {error}");
            }
            ExitCode::FAILURE
        }
    }
}

fn run_impact(
    element_id_str: String,
    max_depth: Option<usize>,
    compact: bool,
    json: bool,
) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repository) => repository,
        Err(error) => {
            if json {
                MachinePresenter::present_error(None, "NotInRepository", &error.to_string());
            } else {
                eprintln!("kat impact: {error}");
            }
            return ExitCode::FAILURE;
        }
    };

    let element_id = match resolve_element_id(&repository, &element_id_str) {
        Ok(id) => id,
        Err(err) => {
            if json {
                MachinePresenter::present_error_with_details(
                    Some(&repository),
                    "ResolveError",
                    &err.to_string(),
                    serde_json::json!({ "input": element_id_str }),
                );
            } else {
                let _ = resolve_cli_element_id(&repository, &element_id_str, "impact");
            }
            return ExitCode::FAILURE;
        }
    };

    match analyze_impact(&repository, element_id, max_depth) {
        Ok(result) => {
            if json {
                MachinePresenter::present_success(&repository, &result);
            } else if compact {
                print_impact_result_compact(&repository, &result);
            } else {
                print_impact_result(&repository, &result);
            }
            ExitCode::SUCCESS
        }
        Err(QueryError::ElementNotFound(id)) => {
            if json {
                MachinePresenter::present_error_with_details(
                    Some(&repository),
                    "ResolveError",
                    &format!("element {id} not found in the accepted state"),
                    serde_json::json!({ "element_id": id }),
                );
            } else {
                eprintln!("kat impact: element {id} not found in the accepted state");
            }
            ExitCode::FAILURE
        }
        Err(QueryError::InvalidMaxDepth(depth)) => {
            if json {
                MachinePresenter::present_error(
                    Some(&repository),
                    "INVALID_ARGUMENTS",
                    &format!("max depth must be greater than 0, got {depth}"),
                );
            } else {
                eprintln!("kat impact: max depth must be greater than 0, got {depth}");
            }
            ExitCode::FAILURE
        }
        Err(error) => {
            if json {
                MachinePresenter::present_error(
                    Some(&repository),
                    "QueryError",
                    &error.to_string(),
                );
            } else {
                eprintln!("kat impact: {error}");
            }
            ExitCode::FAILURE
        }
    }
}

fn print_trace_result_compact(repository: &Repository, result: &TraceResult) {
    if result.paths.is_empty() {
        println!("none");
        return;
    }
    for (path_idx, path) in result.paths.iter().enumerate() {
        let mut steps_str = Vec::new();
        for step in &path.steps {
            let title = if let Ok(target_view) = show_element(repository, step.from_element_id) {
                target_view
                    .element
                    .properties
                    .iter()
                    .find(|(k, _)| k == "title")
                    .and_then(|(_, v)| match v {
                        PropertyValue::Text(t) => Some(t.clone()),
                        _ => None,
                    })
                    .unwrap_or_else(|| step.from_element_id.to_string()[..8].to_string())
            } else {
                step.from_element_id.to_string()[..8].to_string()
            };
            steps_str.push(title);
        }
        if let Some(last_step) = path.steps.last() {
            let title = if let Ok(target_view) = show_element(repository, last_step.to_element_id) {
                target_view
                    .element
                    .properties
                    .iter()
                    .find(|(k, _)| k == "title")
                    .and_then(|(_, v)| match v {
                        PropertyValue::Text(t) => Some(t.clone()),
                        _ => None,
                    })
                    .unwrap_or_else(|| last_step.to_element_id.to_string()[..8].to_string())
            } else {
                last_step.to_element_id.to_string()[..8].to_string()
            };
            steps_str.push(title);
        }
        let chain = steps_str.join(" -> ");
        if result.paths.len() > 1 {
            println!("{}. {chain}", path_idx + 1);
        } else {
            println!("{chain}");
        }
    }
}

fn print_trace_result_tree(repository: &Repository, result: &TraceResult) {
    println!("Trace origin for element {}", result.root_element_id);
    if let Ok(view) = show_element(repository, result.root_element_id) {
        println!("  type:        {}", short_type(&view.element.type_id));
        println!(
            "  lifecycle:   {}",
            format_lifecycle(view.element.lifecycle)
        );
        if let Some((_, PropertyValue::Text(title))) =
            view.element.properties.iter().find(|(k, _)| k == "title")
        {
            println!("  title:       \"{title}\"");
        }
    }

    println!();
    if result.paths.is_empty() {
        println!("Origin paths");
        println!("  none");
        return;
    }

    let tree = result.to_tree();
    println!("Origin tree");
    print_tree_node(repository, &tree, "", true, true);
}

fn print_tree_node(
    repository: &Repository,
    node: &TraceTreeNode,
    prefix: &str,
    _is_last: bool,
    is_root: bool,
) {
    if is_root {
        println!("  {}", format_node_label(repository, node.element_id));
    }

    for (idx, child) in node.children.iter().enumerate() {
        let child_is_last = idx + 1 == node.children.len();
        let dir_str = match child.direction {
            TraversalDirection::Forward => "forward ->",
            TraversalDirection::Backward => "backward <-",
        };
        let branch = if child_is_last {
            "└── "
        } else {
            "├── "
        };
        let next_prefix = if child_is_last {
            format!("{prefix}    ")
        } else {
            format!("{prefix}│   ")
        };

        println!(
            "  {prefix}{branch}via {} ({dir_str})",
            short_type(&child.relationship_type_id)
        );
        let node_label = format_node_label(repository, child.target.element_id);
        println!("  {next_prefix}└── {node_label}");

        print_tree_node(
            repository,
            &child.target,
            &next_prefix,
            child_is_last,
            false,
        );
    }
}

fn format_node_label(repository: &Repository, element_id: ElementId) -> String {
    if let Ok(view) = show_element(repository, element_id) {
        let title_suffix = view
            .element
            .properties
            .iter()
            .find(|(k, _)| k == "title")
            .and_then(|(_, v)| match v {
                PropertyValue::Text(t) => Some(format!(" \"{t}\"")),
                _ => None,
            })
            .unwrap_or_default();
        format!(
            "{} [{}]{title_suffix}",
            element_id,
            short_type(&view.element.type_id)
        )
    } else {
        format!("{element_id}")
    }
}

fn print_trace_result_paths(repository: &Repository, result: &TraceResult) {
    println!("Trace origin for element {}", result.root_element_id);
    if let Ok(view) = show_element(repository, result.root_element_id) {
        println!("  type:        {}", short_type(&view.element.type_id));
        println!(
            "  lifecycle:   {}",
            format_lifecycle(view.element.lifecycle)
        );
        if let Some((_, PropertyValue::Text(title))) =
            view.element.properties.iter().find(|(k, _)| k == "title")
        {
            println!("  title:       \"{title}\"");
        }
    }

    println!();
    if result.paths.is_empty() {
        println!("Origin paths");
        println!("  none");
        return;
    }

    for (path_idx, path) in result.paths.iter().enumerate() {
        if path_idx > 0 {
            println!();
        }
        println!("Path {}", path_idx + 1);
        for (step_idx, step) in path.steps.iter().enumerate() {
            let dir_label = match step.direction {
                TraversalDirection::Forward => "forward ->",
                TraversalDirection::Backward => "backward <-",
            };
            println!("  Step {}", step_idx + 1);
            println!("    from:          {}", step.from_element_id);
            println!("    relationship:  {}", step.relationship_id);
            println!(
                "    type:          {}",
                short_type(&step.relationship_type_id)
            );
            println!("    direction:     {dir_label}");
            print!("    to:            {}", step.to_element_id);
            if let Ok(target_view) = show_element(repository, step.to_element_id) {
                print!(" [{}]", short_type(&target_view.element.type_id));
                if let Some((_, PropertyValue::Text(title))) = target_view
                    .element
                    .properties
                    .iter()
                    .find(|(k, _)| k == "title")
                {
                    print!(" \"{title}\"");
                }
            }
            println!();
        }
    }
}

fn print_impact_result_compact(repository: &Repository, result: &ImpactResult) {
    println!("CATEGORY  TYPE             ID        TITLE");
    for id in &result.directly_changed {
        let (type_name, title) = if let Ok(view) = show_element(repository, *id) {
            let t = view
                .element
                .properties
                .iter()
                .find(|(k, _)| k == "title")
                .and_then(|(_, v)| match v {
                    PropertyValue::Text(t) => Some(t.to_string()),
                    _ => None,
                })
                .unwrap_or_else(|| "none".into());
            let short_t = view
                .element
                .type_id
                .rsplit('/')
                .next()
                .unwrap_or(&view.element.type_id)
                .to_string();
            (short_t, t)
        } else {
            ("unknown".into(), "none".into())
        };
        let short_id = &id.to_string()[..8];
        println!("direct    {type_name:<16} {short_id:<9} {title}");
    }
    for item in &result.semantically_affected {
        let title = if let Ok(view) = show_element(repository, item.element_id) {
            view.element
                .properties
                .iter()
                .find(|(k, _)| k == "title")
                .and_then(|(_, v)| match v {
                    PropertyValue::Text(t) => Some(t.to_string()),
                    _ => None,
                })
                .unwrap_or_else(|| "none".into())
        } else {
            "none".into()
        };
        let type_name = item.type_id.rsplit('/').next().unwrap_or(&item.type_id);
        let short_id = &item.element_id.to_string()[..8];
        println!("semantic  {type_name:<16} {short_id:<9} {title}");
    }
    for item in &result.affected_artifacts {
        let title = if let Ok(view) = show_element(repository, item.element_id) {
            view.element
                .properties
                .iter()
                .find(|(k, _)| k == "title")
                .and_then(|(_, v)| match v {
                    PropertyValue::Text(t) => Some(t.to_string()),
                    _ => None,
                })
                .unwrap_or_else(|| "none".into())
        } else {
            "none".into()
        };
        let type_name = item.type_id.rsplit('/').next().unwrap_or(&item.type_id);
        let short_id = &item.element_id.to_string()[..8];
        println!("artifact  {type_name:<16} {short_id:<9} {title}");
    }
}

/// directly_changed:
///   <root_id> [<type>] "<title>"
///
/// semantically_affected:
///   <target_id> [<type>] "<title>"
///     via kat.core/addresses (backward) -> <from_id>
///
/// affected_artifacts:
///   <artifact_id> [<type>] "<title>"
///     via kat.core/represents (backward) -> <impl_id>
/// ```
fn print_impact_result(repository: &Repository, result: &ImpactResult) {
    if let Some(root_id) = result.directly_changed.first() {
        println!("Impact analysis for element {root_id}");
    } else {
        println!("Impact analysis");
    }

    println!();
    println!("Directly changed");
    if result.directly_changed.is_empty() {
        println!("  none");
    } else {
        for id in &result.directly_changed {
            print!("  Element {id}");
            if let Ok(view) = show_element(repository, *id) {
                print!(" [{}]", short_type(&view.element.type_id));
                print_title_property(&view.element.properties);
            }
            println!();
        }
    }

    println!();
    let sem_count = result.semantically_affected.len();
    println!("Semantically affected elements ({sem_count})");
    if result.semantically_affected.is_empty() {
        println!("  none");
    } else {
        for elem in &result.semantically_affected {
            print!("  Element {}", elem.element_id);
            print!(" [{}]", short_type(&elem.type_id));
            if let Ok(view) = show_element(repository, elem.element_id) {
                print_title_property(&view.element.properties);
            }
            println!();
            for (path_idx, path) in elem.paths.iter().enumerate() {
                for (step_idx, step) in path.steps.iter().enumerate() {
                    let dir_label = match step.direction {
                        TraversalDirection::Forward => "forward ->",
                        TraversalDirection::Backward => "backward <-",
                    };
                    println!(
                        "    path {}, step {}: via {} ({dir_label}) from {}",
                        path_idx + 1,
                        step_idx + 1,
                        short_type(&step.relationship_type_id),
                        step.from_element_id
                    );
                }
            }
        }
    }

    println!();
    let art_count = result.affected_artifacts.len();
    println!("Affected artifacts ({art_count})");
    if result.affected_artifacts.is_empty() {
        println!("  none");
    } else {
        for elem in &result.affected_artifacts {
            print!("  Artifact {}", elem.element_id);
            print!(" [{}]", short_type(&elem.type_id));
            if let Ok(view) = show_element(repository, elem.element_id) {
                print_title_property(&view.element.properties);
            }
            println!();
            for (path_idx, path) in elem.paths.iter().enumerate() {
                for (step_idx, step) in path.steps.iter().enumerate() {
                    let dir_label = match step.direction {
                        TraversalDirection::Forward => "forward ->",
                        TraversalDirection::Backward => "backward <-",
                    };
                    println!(
                        "    path {}, step {}: via {} ({dir_label}) from {}",
                        path_idx + 1,
                        step_idx + 1,
                        short_type(&step.relationship_type_id),
                        step.from_element_id
                    );
                }
            }
        }
    }

    println!();
    println!("Summary");
    println!(
        "  total impacted: {}",
        result.semantically_affected.len() + result.affected_artifacts.len()
    );
}

fn print_title_property(properties: &[(String, PropertyValue)]) {
    if let Some((_, PropertyValue::Text(title))) = properties.iter().find(|(k, _)| k == "title") {
        print!(" \"{title}\"");
    }
}

fn print_history_entry(entry: &HistoryEntry) {
    println!("Revision {}", short_object_id(&entry.revision_id));
    println!("  change:        {}", entry.change.change_id);
    println!(
        "  result_state:  {}",
        short_object_id(&entry.change.result_state)
    );
    println!("  base_states:");
    print_short_ids_or_none(&entry.change.base_states);
    println!("  dependencies:");
    print_short_ids_or_none(&entry.change.dependencies);
    println!(
        "  description:   {}",
        entry.change.description.as_deref().unwrap_or("none")
    );
    println!("  operations:");
    for operation in &entry.change.operations {
        println!("    {}", format_operation_name(operation));
        print_operation_details(operation);
    }
}

fn print_short_ids_or_none(ids: &[ObjectId]) {
    if ids.is_empty() {
        println!("    none");
    } else {
        for id in ids {
            println!("    {}", short_object_id(id));
        }
    }
}

fn print_operation_details(operation: &Operation) {
    match operation {
        Operation::CreateElement { new_version } => {
            println!("      version:     {}", short_object_id(new_version));
        }
        Operation::UpdateElement {
            element_id,
            expected_version,
            new_version,
        } => {
            println!("      element:     {element_id}");
            println!("      expected:    {}", short_object_id(expected_version));
            println!("      new_version: {}", short_object_id(new_version));
        }
        Operation::DeprecateElement {
            element_id,
            expected_version,
            new_version,
        } => {
            println!("      element:     {element_id}");
            println!("      expected:    {}", short_object_id(expected_version));
            println!("      new_version: {}", short_object_id(new_version));
        }
        Operation::Link {
            new_relationship_version,
        } => {
            println!(
                "      version:     {}",
                short_object_id(new_relationship_version)
            );
        }
        Operation::Unlink {
            relationship_id,
            expected_version,
        } => {
            println!("      relationship: {relationship_id}");
            println!("      expected:     {}", short_object_id(expected_version));
        }
        Operation::Supersede {
            existing_element,
            expected_existing_version,
            replacement_element,
            replacement_version,
            superseding_relationship,
        } => {
            println!("      existing:     {existing_element}");
            println!(
                "      expected:     {}",
                short_object_id(expected_existing_version)
            );
            println!("      replacement:  {replacement_element}");
            println!(
                "      rep_version:  {}",
                short_object_id(replacement_version)
            );
            println!(
                "      relationship: {}",
                short_object_id(superseding_relationship)
            );
        }
        Operation::AccountArtifact {
            artifact_id,
            reconciliations,
        } => {
            println!("      artifact:        {artifact_id}");
            println!("      reconciliations: {}", reconciliations.len());
        }
        Operation::AdoptOntologyVersion {
            expected_ontology_version,
            new_ontology_version,
        } => {
            println!(
                "      expected:    {}",
                short_object_id(expected_ontology_version)
            );
            println!(
                "      new_version: {}",
                short_object_id(new_ontology_version)
            );
        }
    }
}

fn cmd_validate(coverage: bool, compact: bool, json: bool) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repository) => repository,
        Err(error) => {
            if json {
                MachinePresenter::present_error(None, "NotInRepository", &error.to_string());
            } else {
                eprintln!("kat validate: {error}");
            }
            return ExitCode::FAILURE;
        }
    };

    match validate_repository(&repository) {
        Ok(report) => {
            if json {
                MachinePresenter::present_success(&repository, &report);
            } else if coverage {
                if compact {
                    print_coverage_report_compact(&report);
                } else {
                    print_coverage_report(&report);
                }
            } else if compact {
                print_validation_report_compact(&report);
            } else {
                print_validation_report(&report);
            }
            if report.violations.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(error) => {
            if json {
                MachinePresenter::present_error(
                    Some(&repository),
                    "QueryError",
                    &error.to_string(),
                );
            } else {
                eprintln!("kat validate: {error}");
            }
            ExitCode::FAILURE
        }
    }
}

fn print_validation_report_compact(report: &ValidationReport) {
    let total_constraints = report.constraint_details.len();
    let evidence_backed_constraints = report
        .constraint_details
        .iter()
        .filter(|c| !c.validation_evidence.is_empty())
        .count();
    let coverage_pct = if total_constraints > 0 {
        (evidence_backed_constraints as f64 / total_constraints as f64) * 100.0
    } else {
        100.0
    };
    println!(
        "{} violations, {} unverified constraints, constraint_coverage: {}/{} ({:.1}%)",
        report.violations.len(),
        total_constraints,
        evidence_backed_constraints,
        total_constraints,
        coverage_pct
    );
}

fn print_coverage_report_compact(report: &ValidationReport) {
    let cat_parts: Vec<String> = report
        .category_summaries
        .iter()
        .map(|cat| {
            let pct = if cat.total_count > 0 {
                (cat.evidence_backed_count as f64 / cat.total_count as f64) * 100.0
            } else {
                100.0
            };
            format!(
                "{}: {}/{} ({:.1}%)",
                cat.category_type, cat.evidence_backed_count, cat.total_count, pct
            )
        })
        .collect();
    println!(
        "category_coverage: {}; uncovered: {} elements",
        cat_parts.join(", "),
        report.uncovered_elements.len()
    );
}

fn print_validation_report(report: &ValidationReport) {
    let total_constraints = report.constraint_details.len();
    let evidence_backed_constraints = report
        .constraint_details
        .iter()
        .filter(|c| !c.validation_evidence.is_empty())
        .count();
    let coverage_pct = if total_constraints > 0 {
        (evidence_backed_constraints as f64 / total_constraints as f64) * 100.0
    } else {
        100.0
    };

    println!("VALIDATION SUMMARY");
    println!();
    println!(
        "Mechanical Violations:                 {}",
        report.violations.len()
    );
    println!(
        "Mechanically Unverified Constraints:   {}",
        total_constraints
    );
    println!(
        "Validation Evidence Coverage:          {} / {} constraints evidence-backed ({:.1}%)",
        evidence_backed_constraints, total_constraints, coverage_pct
    );
    println!();

    println!("MECHANICAL VIOLATIONS ({})", report.violations.len());
    println!();
    if report.violations.is_empty() {
        println!("None.");
    } else {
        for v in &report.violations {
            print!("- [{:?}] {}", v.kind, v.message);
            if let Some(rel_id) = v.relationship_id {
                print!(" (relationship: {rel_id})");
            }
            println!();
        }
    }
    println!();

    println!(
        "MECHANICALLY UNVERIFIED CONSTRAINTS ({})",
        total_constraints
    );
    println!();
    if report.constraint_details.is_empty() {
        println!("None.");
    } else {
        for c in &report.constraint_details {
            print!("{}", c.constraint_id);
            if let Some(ref title) = c.title {
                print!(" \"{title}\"");
            }
            println!(" [reason: no executable validation rule]");
            if c.validation_evidence.is_empty() {
                println!("  Validation Evidence: 0 validations (Uncovered)");
            } else {
                print!(
                    "  Validation Evidence: {} validation(s): ",
                    c.validation_evidence.len()
                );
                let evidence_strs: Vec<String> = c
                    .validation_evidence
                    .iter()
                    .map(|e| {
                        if let Some(ref t) = e.title {
                            format!("{} (\"{}\")", e.validation_element_id, t)
                        } else {
                            e.validation_element_id.to_string()
                        }
                    })
                    .collect();
                println!("{}", evidence_strs.join(", "));
            }
            if c.constrained_element_ids.is_empty() {
                println!("    constrained_elements: none");
            } else {
                let targets: Vec<String> = c
                    .constrained_element_ids
                    .iter()
                    .map(|id| id.to_string())
                    .collect();
                println!("    constrained_elements: {}", targets.join(", "));
            }
        }
        println!();
        println!(
            "> Note: Evidence-backed constraints remain mechanically unverified by KAT (no executable rule engine)."
        );
    }
}

fn print_coverage_report(report: &ValidationReport) {
    println!("EVIDENCE COVERAGE BREAKDOWN");
    println!();
    if report.category_summaries.is_empty() {
        println!("No active knowledge elements found.");
    } else {
        println!(
            "{:<24} {:<8} {:<18} {:<12} {:<10}",
            "CATEGORY", "TOTAL", "EVIDENCE-BACKED", "UNCOVERED", "COVERAGE"
        );
        for cat in &report.category_summaries {
            let pct = if cat.total_count > 0 {
                (cat.evidence_backed_count as f64 / cat.total_count as f64) * 100.0
            } else {
                100.0
            };
            println!(
                "{:<24} {:<8} {:<18} {:<12} {:.1}%",
                cat.category_type,
                cat.total_count,
                cat.evidence_backed_count,
                cat.uncovered_count,
                pct
            );
        }
    }

    println!();
    println!(
        "UNCOVERED KNOWLEDGE ELEMENTS ({})",
        report.uncovered_elements.len()
    );
    println!();
    if report.uncovered_elements.is_empty() {
        println!("All active knowledge elements are backed by validation evidence.");
    } else {
        println!("{:<24} {:<38} {:<30}", "TYPE", "ELEMENT ID", "TITLE");
        for elem in &report.uncovered_elements {
            let title_str = elem.title.as_deref().unwrap_or("-");
            println!(
                "{:<24} {:<38} {:<30}",
                short_type(&elem.type_id),
                elem.element_id,
                title_str
            );
        }
    }
}

fn cmd_artifacts(stale: bool, artifact_id: Option<String>, compact: bool, json: bool) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repository) => repository,
        Err(error) => {
            if json {
                MachinePresenter::present_error(None, "NotInRepository", &error.to_string());
            } else {
                eprintln!("kat artifacts: {error}");
            }
            return ExitCode::FAILURE;
        }
    };

    let target_id = if let Some(ref q) = artifact_id {
        match resolve_element_id(&repository, q) {
            Ok(id) => Some(id),
            Err(err) => {
                if json {
                    MachinePresenter::present_error_with_details(
                        Some(&repository),
                        "ResolveError",
                        &err.to_string(),
                        serde_json::json!({ "input": q }),
                    );
                } else {
                    eprintln!("kat artifacts: {err}");
                }
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };

    let filter = ArtifactFilter {
        stale_only: stale,
        target_artifact_id: target_id,
    };

    use kat::repository::query::AccountabilityContext;
    use kat::repository::workspace::git::GitWorkspaceBackend;
    let _backend = GitWorkspaceBackend::open(
        &std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
    )
    .ok();
    let root = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let ws = try_open_workspace(&root).ok();
    let context_opt = if let Some(w) = &ws {
        Some(AccountabilityContext::Workspace(w))
    } else if let Ok(accepted) = repository.ref_store().read_accepted() {
        Some(AccountabilityContext::WorkingTree {
            base_state: kat::domain::identity::SemanticStateId::from_object_id(accepted.state),
        })
    } else {
        None
    };

    match analyze_artifact_accountability_filtered(&repository, context_opt, filter) {
        Ok(report) => {
            if json {
                MachinePresenter::present_success(&repository, &report);
            } else if compact {
                print_artifact_accountability_report_compact(&report);
            } else if target_id.is_some() {
                print_artifact_accountability_detail(&report, artifact_id.as_deref().unwrap_or(""));
            } else {
                print_artifact_accountability_report(&report, stale);
            }
            let has_stale_or_unaccounted = report.artifacts.iter().any(|a| {
                use kat::repository::query::{PhysicalAccountability, SemanticAccountability};
                a.semantic == SemanticAccountability::Stale
                    || a.semantic == SemanticAccountability::Unaccounted
                    || a.physical == Some(PhysicalAccountability::Modified)
                    || a.physical == Some(PhysicalAccountability::Missing)
            });
            if has_stale_or_unaccounted {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(error) => {
            if json {
                MachinePresenter::present_error(
                    Some(&repository),
                    "QueryError",
                    &error.to_string(),
                );
            } else {
                eprintln!("kat artifacts: {error}");
            }
            ExitCode::FAILURE
        }
    }
}

fn print_artifact_accountability_report_compact(report: &ArtifactAccountabilityReport) {
    println!("{:<25} ARTIFACT", "STATUS (SEM / PHYS)");
    for item in &report.artifacts {
        let sem = format_semantic_accountability(item.semantic);
        let phys = format_physical_accountability(item.physical);
        let status_str = format!("{}/{}", sem, phys);
        let title = item.title.as_deref().unwrap_or("none");
        println!("{status_str:<25} {title}");
    }
}

fn print_artifact_accountability_detail(report: &ArtifactAccountabilityReport, query: &str) {
    if report.artifacts.is_empty() {
        println!("Artifact accountability detail for query '{query}'");
        println!("  no active artifact element matching query found or no accountability records.");
        return;
    }

    for a in &report.artifacts {
        println!("ARTIFACT ACCOUNTABILITY DETAIL");
        println!("  artifact_id: {}", a.artifact_element_id);
        println!("  type_id:     {}", short_type(&a.artifact_type_id));
        if let Some(ref title) = a.title {
            println!("  title:       \"{title}\"");
        }
        println!(
            "  semantic:    {}",
            format_semantic_accountability(a.semantic)
        );
        println!(
            "  physical:    {}",
            format_physical_accountability(a.physical)
        );
        println!();
        println!("ACCOUNTABILITY BASELINES ({})", a.baselines.len());
        if a.baselines.is_empty() {
            println!("  (no represents or derived-from relationships found)");
        } else {
            for b in &a.baselines {
                let stale_indicator = if b.is_stale { " [STALE]" } else { " [CURRENT]" };
                println!("  Relationship: {}", short_type(&b.relationship_type));
                println!(
                    "    Upstream Target: {} ({})",
                    b.upstream_element_id, b.upstream_type_id
                );
                println!(
                    "    Recorded Baseline Version: {}{}",
                    short_object_id(&b.baseline_version),
                    stale_indicator
                );
                println!(
                    "    Current State Version:     {}",
                    short_object_id(&b.current_version)
                );
            }
        }
        println!();
        println!(
            "Note: physical status compares the file with the content hash recorded by `kat account`; \"unresolved\" means no hash has been recorded yet (run `kat account <ARTIFACT_ID>`) or the file could not be read."
        );
    }
}

fn print_artifact_accountability_report(report: &ArtifactAccountabilityReport, stale_only: bool) {
    if stale_only {
        println!("STALE ARTIFACTS ({})", report.artifacts.len());
    } else {
        println!("Artifact accountability");
    }
    println!();

    if report.artifacts.is_empty() {
        if stale_only {
            println!("Artifacts (0)");
            println!("  no stale artifacts found");
        } else {
            println!("Artifacts (0)");
            println!("  no active artifacts found");
        }
        println!();
        println!("Repository summary");
        println!(
            "  total:                 {}",
            report.repository_summary.total
        );
        println!(
            "  semantic current:      {}",
            report.repository_summary.semantic_current
        );
        println!(
            "  semantic stale:        {}",
            report.repository_summary.semantic_stale
        );
        println!(
            "  semantic unaccounted:  {}",
            report.repository_summary.semantic_unaccounted
        );
        println!(
            "  physical current:      {}",
            report.repository_summary.physical_current
        );
        println!(
            "  physical modified:     {}",
            report.repository_summary.physical_modified
        );
        println!(
            "  physical missing:      {}",
            report.repository_summary.physical_missing
        );
        println!(
            "  physical unresolved:   {}",
            report.repository_summary.physical_unresolved
        );
        println!(
            "  physical not-physical: {}",
            report.repository_summary.physical_not_physical
        );
        println!();
        println!(
            "Note: physical status compares the file with the content hash recorded by `kat account`; \"unresolved\" means no hash has been recorded yet (run `kat account <ARTIFACT_ID>`) or the file could not be read."
        );
        return;
    }

    println!("Artifacts ({})", report.artifacts.len());
    for a in &report.artifacts {
        println!();
        print!("  Artifact {}", a.artifact_element_id);
        if let Some(ref title) = a.title {
            print!(" \"{title}\"");
        }
        println!();

        println!(
            "    semantic:    {}",
            format_semantic_accountability(a.semantic)
        );
        println!(
            "    physical:    {}",
            format_physical_accountability(a.physical)
        );

        if a.baselines.is_empty() {
            println!("    baselines:   none");
        } else {
            println!("    baselines:");
            for b in &a.baselines {
                println!(
                    "      {} {} {} (version {})",
                    b.relationship_type,
                    b.upstream_type_id,
                    b.upstream_element_id,
                    short_object_id(&b.current_version)
                );
            }
        }
    }

    println!();
    println!("Repository summary");
    println!("  total:        {}", report.repository_summary.total);
    println!(
        "  semantic current:      {}",
        report.repository_summary.semantic_current
    );
    println!(
        "  semantic stale:        {}",
        report.repository_summary.semantic_stale
    );
    println!(
        "  semantic unaccounted:  {}",
        report.repository_summary.semantic_unaccounted
    );
    println!();
    println!(
        "Note: physical status compares the file with the content hash recorded by `kat account`; \"unresolved\" means no hash has been recorded yet (run `kat account <ARTIFACT_ID>`) or the file could not be read."
    );
}

fn cmd_change(command: kat::cli::ChangeCommands) -> ExitCode {
    match command {
        kat::cli::ChangeCommands::Begin { description, json } => {
            cmd_change_begin(description, json)
        }
        kat::cli::ChangeCommands::Status { compact, json } => {
            cmd_change_status_porcelain(compact, json)
        }
        kat::cli::ChangeCommands::Commit { json } => run_commit(json),
        kat::cli::ChangeCommands::Abort { json } => run_abort(json),
    }
}

fn cmd_change_status_porcelain(compact: bool, json: bool) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repo) => repo,
        Err(err) => {
            if json {
                MachinePresenter::present_error(None, "NotInRepository", &err.to_string());
            } else {
                eprintln!("kat change status: {err}");
            }
            return ExitCode::FAILURE;
        }
    };

    if json {
        match inspect_draft_session(&repository) {
            Ok(view) => {
                MachinePresenter::present_success(&repository, &view);
                ExitCode::SUCCESS
            }
            Err(err) => {
                MachinePresenter::present_error(
                    Some(&repository),
                    "DraftSessionError",
                    &err.to_string(),
                );
                ExitCode::FAILURE
            }
        }
    } else {
        cmd_change_status(compact)
    }
}

fn run_context(
    roots: Vec<String>,
    direction: String,
    depth: Option<usize>,
    categorize: bool,
    compact: bool,
    json: bool,
) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repo) => repo,
        Err(err) => {
            if json {
                MachinePresenter::present_error(None, "NotInRepository", &err.to_string());
            } else {
                eprintln!("kat context: {err}");
            }
            return ExitCode::FAILURE;
        }
    };

    let session = match kat::repository::session::read_open_draft(repository.root_dir()) {
        Ok(session) => session,
        Err(err) => {
            if json {
                MachinePresenter::present_error(
                    Some(&repository),
                    "DraftSessionError",
                    &err.to_string(),
                );
            } else {
                eprintln!("kat context: {err}");
            }
            return ExitCode::FAILURE;
        }
    };

    let mut resolved_roots = Vec::new();
    for root_str in &roots {
        let resolved = if let Some(ref sess) = session {
            kat::repository::resolve::resolve_element_in_draft_session(sess, root_str)
        } else {
            kat::repository::resolve::resolve_element_id(&repository, root_str)
        };

        match resolved {
            Ok(id) => resolved_roots.push(id),
            Err(err) => {
                if json {
                    MachinePresenter::present_error(
                        Some(&repository),
                        "ResolveError",
                        &format!("failed to resolve root '{root_str}': {err}"),
                    );
                } else {
                    eprintln!("kat context: failed to resolve root '{root_str}': {err}");
                }
                return ExitCode::FAILURE;
            }
        }
    }

    let dir_enum = match direction.to_lowercase().as_str() {
        "downstream" => kat::repository::query::ContextDirection::Downstream,
        "both" => kat::repository::query::ContextDirection::Both,
        _ => kat::repository::query::ContextDirection::Upstream,
    };

    match kat::repository::query::retrieve_context(
        &repository,
        &resolved_roots,
        dir_enum,
        depth,
        categorize,
    ) {
        Ok(res) => {
            if json {
                MachinePresenter::present_success(&repository, &res);
            } else {
                kat::cli::context_presenter::present_human_context(&res, compact, depth);
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            if json {
                MachinePresenter::present_error(Some(&repository), "QueryError", &err.to_string());
            } else {
                eprintln!("kat context: {err}");
            }
            ExitCode::FAILURE
        }
    }
}

fn run_author(claims_file: Option<String>, example: bool, json: bool) -> ExitCode {
    if example {
        if claims_file.is_some() {
            if json {
                MachinePresenter::present_error(
                    None,
                    "INVALID_ARGUMENTS",
                    "kat author: --example cannot be combined with CLAIMS_FILE",
                );
            } else {
                eprintln!("kat author: --example cannot be combined with CLAIMS_FILE");
            }
            return ExitCode::from(2);
        }
        if json {
            eprintln!("kat author: --example cannot be combined with --json");
            return ExitCode::from(2);
        }
        let template = serde_json::json!([
            {
                "kind": "create_element",
                "type_id": "kat.core/requirement",
                "title": "Auth Requirement",
                "description": "System shall support JWT auth",
                "handle": "@req-auth"
            },
            {
                "kind": "create_element",
                "type_id": "kat.core/implementation",
                "title": "Auth Module",
                "handle": "@imp-auth"
            },
            {
                "kind": "create_element",
                "type_id": "kat.core/artifact",
                "title": "Auth module source",
                "handle": "@art-auth",
                "locator": "src/auth.rs"
            },
            {
                "kind": "link_element",
                "relationship_type_id": "kat.core/realizes",
                "source_ref": "@imp-auth",
                "target_ref": "@req-auth"
            },
            {
                "kind": "link_element",
                "relationship_type_id": "kat.core/represents",
                "source_ref": "@art-auth",
                "target_ref": "@imp-auth"
            }
        ]);
        println!("{}", serde_json::to_string_pretty(&template).unwrap());
        return ExitCode::SUCCESS;
    }

    let repository = match open_repository(Path::new(".")) {
        Ok(repo) => repo,
        Err(err) => {
            if json {
                MachinePresenter::present_error(None, "NOT_IN_REPOSITORY", &err.to_string());
            } else {
                eprintln!("kat author: {err}");
            }
            return ExitCode::FAILURE;
        }
    };

    let text = match &claims_file {
        Some(path) if path != "-" => match std::fs::read_to_string(path) {
            Ok(content) => content,
            Err(err) => {
                if json {
                    MachinePresenter::present_error(
                        Some(&repository),
                        "FILE_IO_ERROR",
                        &format!("failed to read claims file '{path}': {err}"),
                    );
                } else {
                    eprintln!("kat author: failed to read claims file '{path}': {err}");
                }
                return ExitCode::FAILURE;
            }
        },
        _ => {
            use std::io::Read;
            let mut stdin_buf = String::new();
            if let Err(err) = std::io::stdin().read_to_string(&mut stdin_buf) {
                if json {
                    MachinePresenter::present_error(
                        Some(&repository),
                        "FILE_IO_ERROR",
                        &format!("failed to read claims from stdin: {err}"),
                    );
                } else {
                    eprintln!("kat author: failed to read stdin: {err}");
                }
                return ExitCode::FAILURE;
            }
            stdin_buf
        }
    };

    let trimmed = text.trim();
    if trimmed.is_empty() {
        let res = kat::repository::author::AuthorBatchResult {
            claims_processed: 0,
            operations_staged: 0,
            workflow_references: std::collections::HashMap::new(),
        };
        if json {
            MachinePresenter::present_success(&repository, &res);
        } else {
            println!("Porcelain Authoring Compiler");
            println!("  claims_processed:  0");
            println!("  operations_staged: 0");
        }
        return ExitCode::SUCCESS;
    }

    let claims: Vec<kat::repository::author::AuthorClaim> =
        match kat::repository::author::parse_author_claims_json(trimmed) {
            Ok(json_claims) => json_claims,
            Err(err) => {
                if json {
                    MachinePresenter::present_error_with_details(
                        Some(&repository),
                        "AUTHOR_PARSE_ERROR",
                        &format!("failed to parse JSON authoring claims: {err}"),
                        serde_json::json!({
                            "line": err.line(),
                            "column": err.column(),
                            "reason": err.to_string()
                        }),
                    );
                } else {
                    eprintln!(
                        "kat author: JSON parse error at line {}, column {}: {}",
                        err.line(),
                        err.column(),
                        err
                    );
                }
                return ExitCode::FAILURE;
            }
        };

    match kat::repository::author::compile_and_stage_claims(&repository, &claims) {
        Ok(res) => {
            if json {
                MachinePresenter::present_success(&repository, &res);
            } else {
                println!("Porcelain Authoring Compiler");
                println!("  claims_processed:  {}", res.claims_processed);
                println!("  operations_staged: {}", res.operations_staged);
                if !res.workflow_references.is_empty() {
                    println!("  workflow_handles:  {}", res.workflow_references.len());
                    for (h, id) in &res.workflow_references {
                        println!("    {h:<16} -> {id}");
                    }
                }
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            if json {
                MachinePresenter::present_error(
                    Some(&repository),
                    "AUTHOR_COMPILATION_FAILED",
                    &err.to_string(),
                );
            } else {
                eprintln!("kat author: {err}");
            }
            ExitCode::FAILURE
        }
    }
}

fn run_check(compact: bool, json: bool) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repo) => repo,
        Err(err) => {
            if json {
                MachinePresenter::present_error(None, "NotInRepository", &err.to_string());
            } else {
                eprintln!("kat check: {err}");
            }
            return ExitCode::FAILURE;
        }
    };

    let workspace_res = try_open_workspace(repository.root_dir());
    let context = if let Ok(ref ws) = workspace_res {
        Some(kat::repository::query::AccountabilityContext::Workspace(ws))
    } else if let Ok(accepted) = repository.ref_store().read_accepted() {
        Some(kat::repository::query::AccountabilityContext::WorkingTree {
            base_state: kat::domain::identity::SemanticStateId::from_object_id(accepted.state),
        })
    } else {
        None
    };

    match kat::repository::validation::graph_quality::run_check(&repository, context) {
        Ok(report) => {
            if json {
                MachinePresenter::present_success(&repository, &report);
            } else if compact {
                print_compact_check_report(&report);
            } else {
                print_human_check_report(&report);
            }

            if report.repository_clean {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(err) => {
            if json {
                MachinePresenter::present_error(Some(&repository), "CheckError", &err.to_string());
            } else {
                eprintln!("kat check: {err}");
            }
            ExitCode::FAILURE
        }
    }
}

fn print_human_check_report(report: &kat::repository::validation::graph_quality::CheckReport) {
    let clean_str = if report.repository_clean {
        "true"
    } else {
        "false"
    };

    println!("KAT Repository Check");
    println!("  clean: {clean_str}");
    match report.draft_staged_operations {
        Some(count) => println!("  scope: open draft ({count} staged operations)"),
        None => println!("  scope: accepted state"),
    }
    println!();

    // 1. MECHANICAL CONSISTENCY
    let v_count = report.mechanical_validation.violations.len();
    let mech_status = if v_count == 0 { "clean" } else { "invalid" };
    println!("MECHANICAL CONSISTENCY");
    println!("  violations: {v_count}");
    println!("  status:     {mech_status}");
    if !report.mechanical_validation.violations.is_empty() {
        println!();
        for v in &report.mechanical_validation.violations {
            println!("  - {}", v.message);
        }
    }
    println!();

    // 2. EVIDENCE COVERAGE
    let constraint_details = &report.mechanical_validation.constraint_details;
    let total_constraints = constraint_details.len();
    let backed_constraints = constraint_details
        .iter()
        .filter(|c| !c.validation_evidence.is_empty())
        .count();
    let pct = if total_constraints > 0 {
        (backed_constraints as f64 * 100.0) / total_constraints as f64
    } else {
        100.0
    };

    println!("EVIDENCE COVERAGE");
    println!(
        "  constraints: {backed_constraints} / {total_constraints} evidence-backed ({pct:.1}%)"
    );

    let uncovered_constraints: Vec<_> = constraint_details
        .iter()
        .filter(|c| c.validation_evidence.is_empty())
        .collect();

    if !uncovered_constraints.is_empty() {
        println!();
        println!("  Uncovered:");
        for c in uncovered_constraints {
            let sid: String = c.constraint_id.to_string().chars().take(8).collect();
            let title = c.title.as_deref().unwrap_or("<untitled>");
            println!("    {sid}  {title}");
        }
    }
    println!();

    // 3. ARTIFACT ACCOUNTABILITY
    println!("ARTIFACT ACCOUNTABILITY");
    if let Some(ref account) = report.artifact_accountability {
        let cur = account.repository_summary.semantic_current;
        let stale = account.repository_summary.semantic_stale;
        let unacc = account.repository_summary.semantic_unaccounted;

        println!("  current:      {cur}");
        println!("  stale:         {stale}");
        println!("  unaccounted:   {unacc}");

        let stale_artifacts: Vec<_> = account
            .artifacts
            .iter()
            .filter(|a| a.semantic == kat::repository::query::SemanticAccountability::Stale)
            .collect();
        if !stale_artifacts.is_empty() {
            println!();
            println!("  Stale:");
            for a in stale_artifacts {
                let sid: String = a.artifact_element_id.to_string().chars().take(8).collect();
                let title = a.title.as_deref().unwrap_or("<untitled>");
                println!("    {sid}  {title}");
            }
        }

        let unacc_artifacts: Vec<_> = account
            .artifacts
            .iter()
            .filter(|a| a.semantic == kat::repository::query::SemanticAccountability::Unaccounted)
            .collect();
        if !unacc_artifacts.is_empty() {
            println!();
            println!("  Unaccounted:");
            for a in unacc_artifacts {
                let sid: String = a.artifact_element_id.to_string().chars().take(8).collect();
                let title = a.title.as_deref().unwrap_or("<untitled>");
                println!("    {sid}  {title}");
            }
        }
    } else {
        println!("  current:      0");
        println!("  stale:         0");
        println!("  unaccounted:   0");
    }
    println!();

    // 4. GRAPH QUALITY
    let gq_count = report.graph_quality.total_findings;
    println!("GRAPH QUALITY");
    println!("  advisory findings: {gq_count}");

    if !report.graph_quality.findings.is_empty() {
        println!();
        for f in &report.graph_quality.findings {
            if let Some(target_id) = f.target_element_id {
                let sid: String = target_id.to_string().chars().take(8).collect();
                let title = f.target_title.as_deref().unwrap_or("<untitled>");
                println!("  [{}] {sid}  {title}", f.rule_id);
                println!("    {}", f.message);
            } else {
                println!("  [{}] {}", f.rule_id, f.message);
            }
        }
    }
}

fn print_compact_check_report(report: &kat::repository::validation::graph_quality::CheckReport) {
    let status = if report.repository_clean {
        "CLEAN"
    } else {
        "INVALID"
    };
    let mech_violations = report.mechanical_validation.violations.len();

    let constraint_details = &report.mechanical_validation.constraint_details;
    let total_constraints = constraint_details.len();
    let backed_constraints = constraint_details
        .iter()
        .filter(|c| !c.validation_evidence.is_empty())
        .count();

    let (art_cur, art_stale, art_unacc) = if let Some(ref account) = report.artifact_accountability
    {
        (
            account.repository_summary.semantic_current,
            account.repository_summary.semantic_stale,
            account.repository_summary.semantic_unaccounted,
        )
    } else {
        (0, 0, 0)
    };

    let gq_count = report.graph_quality.total_findings;

    println!(
        "{status} | mechanical {mech_violations} | evidence {backed_constraints}/{total_constraints} | artifacts {art_cur} current, {art_stale} stale, {art_unacc} unaccounted | GQ {gq_count}"
    );
}

fn run_commit(json: bool) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repo) => repo,
        Err(err) => {
            if json {
                MachinePresenter::present_error(None, "NotInRepository", &err.to_string());
            } else {
                eprintln!("kat commit: {err}");
            }
            return ExitCode::FAILURE;
        }
    };

    match commit_draft_session(&repository) {
        Ok(outcome) => {
            let prepared = &outcome.published_change.persisted.prepared;
            if json {
                let commit_dto = serde_json::json!({
                    "change_id": prepared.change.change_id,
                    "change_revision_id": prepared.change_revision_id,
                    "state_id": prepared.state_id,
                    "operations_count": prepared.change.operations.len(),
                    "workflow_reference_resolutions": outcome.workflow_reference_resolutions,
                });
                MachinePresenter::present_success(&repository, &commit_dto);
            } else {
                println!("committed change transaction");
                println!("  change_id:          {}", prepared.change.change_id);
                println!("  change_revision_id: {}", prepared.change_revision_id);
                println!("  state_id:           {}", prepared.state_id);
                println!("  operations:         {}", prepared.change.operations.len());
                if !outcome.workflow_reference_resolutions.is_empty() {
                    println!();
                    println!("Workflow references resolved:");
                    for res in &outcome.workflow_reference_resolutions {
                        println!("  {:<16} -> {}", res.handle, res.reference);
                    }
                }
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            if json {
                let code = match err {
                    ChangeError::Conflict => "CasConflict",
                    _ => "CommitFailed",
                };
                MachinePresenter::present_error(Some(&repository), code, &err.to_string());
            } else {
                eprintln!("kat commit: {err}");
            }
            if matches!(err, ChangeError::Conflict) {
                ExitCode::from(2)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}

fn run_record(paths: Vec<PathBuf>, json: bool) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repository) => repository,
        Err(error) => {
            if json {
                MachinePresenter::present_error(None, "NotInRepository", &error.to_string());
            } else {
                eprintln!("kat record: {error}");
            }
            return ExitCode::FAILURE;
        }
    };

    match kat::repository::record::record_revision(repository.root_dir(), &paths) {
        Ok(outcome) => {
            if json {
                MachinePresenter::present_success(&repository, &outcome);
            } else {
                println!("recorded repository revision");
                println!("  revision_id:         {}", outcome.revision_id);
                println!("  parent_revision_id:  {}", outcome.parent_revision_id);
                println!(
                    "  semantic_state_id:   {}",
                    outcome.semantic_state_id.as_object_id()
                );
                println!("  workspace_snapshot:  {}", outcome.workspace_snapshot_id);
                println!(
                    "  semantic_change:     {}",
                    outcome
                        .semantic_change
                        .map(|change| change.to_string())
                        .unwrap_or_else(|| "none".into())
                );
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            if json {
                let code = match error {
                    kat::repository::record::RecordError::InvalidPath { .. } => {
                        "RECORD_INVALID_PATH"
                    }
                    kat::repository::record::RecordError::NoChanges => "RECORD_NO_CHANGES",
                    kat::repository::record::RecordError::DraftOpen
                    | kat::repository::record::RecordError::ReconciliationActive
                    | kat::repository::record::RecordError::BackendMismatch => "RECORD_BLOCKED",
                    _ => "RECORD_FAILED",
                };
                MachinePresenter::present_error(Some(&repository), code, &error.to_string());
            } else {
                eprintln!("kat record: {error}");
            }
            ExitCode::FAILURE
        }
    }
}

fn run_abort(json: bool) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repo) => repo,
        Err(err) => {
            if json {
                MachinePresenter::present_error(None, "NotInRepository", &err.to_string());
            } else {
                eprintln!("kat abort: {err}");
            }
            return ExitCode::FAILURE;
        }
    };

    let backend_res =
        kat::repository::workspace::git::GitWorkspaceBackend::open(repository.root_dir());

    if let Ok(backend) = backend_res
        && repository
            .root_dir()
            .join(".kat/current-workspace")
            .exists()
    {
        match kat::repository::reconcile::abort_reconciliation_session(
            repository.root_dir(),
            &backend,
        ) {
            Ok(true) => {
                if json {
                    let ws = match try_open_workspace(repository.root_dir()) {
                        Ok(ws) => ws,
                        Err(e) => {
                            return collaboration_error(
                                Some(&repository),
                                true,
                                "abort",
                                "WorkspaceNotFound",
                                e,
                            );
                        }
                    };
                    let data = serde_json::json!({
                        "aborted": true, "type": "reconciliation",
                        "workspace_id": ws.id, "base_revision": ws.base_revision
                    });
                    MachinePresenter::present_success(&repository, &data);
                } else {
                    println!("aborted reconciliation session");
                }
                return ExitCode::SUCCESS;
            }
            Ok(false) => {} // No reconciliation session, proceed to draft session check
            Err(err) => {
                if json {
                    MachinePresenter::present_error(
                        Some(&repository),
                        "AbortFailed",
                        &err.to_string(),
                    );
                } else {
                    eprintln!("kat abort: {err}");
                }
                return ExitCode::FAILURE;
            }
        }
    }

    match abort_draft_session(repository.root_dir()) {
        Ok(()) => {
            if json {
                let data = serde_json::json!({ "aborted": true, "type": "draft" });
                MachinePresenter::present_success(&repository, &data);
            } else {
                println!("aborted draft change transaction");
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            if json {
                MachinePresenter::present_error(Some(&repository), "AbortFailed", &err.to_string());
            } else {
                eprintln!("kat abort: {err}");
            }
            ExitCode::FAILURE
        }
    }
}

fn cmd_change_begin(description: Option<String>, json: bool) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repo) => repo,
        Err(err) => {
            if json {
                MachinePresenter::present_error(None, "NotInRepository", &err.to_string());
            } else {
                eprintln!("kat change begin: {err}");
            }
            return ExitCode::FAILURE;
        }
    };

    match begin_draft_session(&repository, description) {
        Ok(session) => {
            if json {
                let session_dto = serde_json::json!({
                    "status": format!("{:?}", session.status),
                    "base_state_id": session.base_state_id,
                    "created_at": session.created_at,
                    "description": session.description,
                });
                MachinePresenter::present_success(&repository, &session_dto);
            } else {
                println!("opened draft change transaction");
                println!("  base_state: {}", short_object_id(&session.base_state_id));
                println!("  created_at: {}", session.created_at);
                if let Some(desc) = &session.description {
                    println!("  description: {}", desc);
                }
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            if json {
                MachinePresenter::present_error(Some(&repository), "BeginFailed", &err.to_string());
            } else {
                eprintln!("kat change begin: {err}");
            }
            ExitCode::FAILURE
        }
    }
}

fn cmd_change_status(compact: bool) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repo) => repo,
        Err(err) => {
            eprintln!("kat change status: {err}");
            return ExitCode::FAILURE;
        }
    };

    let view = match inspect_draft_session(&repository) {
        Ok(Some(v)) => v,
        Ok(None) => {
            if compact {
                println!("draft status: none");
            } else {
                println!("no open draft change transaction found at .kat/work/change/session.json");
            }
            return ExitCode::SUCCESS;
        }
        Err(err) => {
            eprintln!("kat change status: {err}");
            return ExitCode::FAILURE;
        }
    };

    if compact {
        println!(
            "draft status: {} / base_state: {} / operations: {}",
            view.status,
            short_object_id(&view.base_state_id),
            view.staged_operations.len()
        );
        return ExitCode::SUCCESS;
    }

    println!("Draft Change Transaction");
    println!("  status:       {}", view.status);
    println!("  base_state:   {}", short_object_id(&view.base_state_id));
    if let Some(ref c) = view.base_change_id {
        println!("  base_change:  {}", short_object_id(c));
    }
    println!("  created_at:   {}", view.created_at);
    if let Some(ref desc) = view.description {
        println!("  description:  {desc}");
    }
    println!("  operations:   {}", view.staged_operations.len());

    println!();
    println!("STAGED OPERATIONS ({})", view.staged_operations.len());
    if view.staged_operations.is_empty() {
        println!("  (none)");
    } else {
        for op in &view.staged_operations {
            println!("  {}. {:<24} {}", op.index, op.operation_kind, op.summary);
        }
    }

    println!();
    println!("CANDIDATE EFFECT");
    println!("  elements:      {}", view.candidate_effect.total_elements);
    println!(
        "                 (+{} created, {} updated, {} deprecated, {} superseded)",
        view.candidate_effect.elements_created,
        view.candidate_effect.elements_updated,
        view.candidate_effect.elements_deprecated,
        view.candidate_effect.elements_superseded
    );
    println!(
        "  relationships: {}",
        view.candidate_effect.total_relationships
    );
    println!(
        "                 (+{} created, {} unlinked)",
        view.candidate_effect.relationships_created, view.candidate_effect.relationships_unlinked
    );

    println!();
    println!("ARTIFACT ACCOUNTABILITY PREVIEW");
    println!("  total:      {}", view.accountability_total_artifacts);
    println!(
        "  stale:      {} (artifacts that would be classified STALE if current candidate state were accepted)",
        view.accountability_stale_artifacts
    );
    println!(
        "  reconciled: {} in draft",
        view.accountability_reconciled_in_draft
    );

    println!();
    println!("CANDIDATE VALIDATION");
    if view.candidate_validation.violations.is_empty() {
        println!(
            "  status: Valid (0 violations, {} unverified constraints)",
            view.candidate_validation.constraint_details.len()
        );
    } else {
        println!(
            "  status: Invalid ({} mechanical violations)",
            view.candidate_validation.violations.len()
        );
        for v in &view.candidate_validation.violations {
            println!("  - [{:?}] {}", v.kind, v.message);
        }
    }

    ExitCode::SUCCESS
}

fn cmd_ontology(compact: bool, json: bool, command: Option<OntologyCommands>) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repo) => repo,
        Err(err) => {
            if json {
                MachinePresenter::present_error(None, "NotInRepository", &err.to_string());
            } else {
                eprintln!("kat ontology: {err}");
            }
            return ExitCode::FAILURE;
        }
    };

    match command {
        None => match inspect_ontology(&repository) {
            Ok(summary) => {
                if json {
                    MachinePresenter::present_success(&repository, &summary);
                } else if compact {
                    print_ontology_summary_compact(&summary);
                } else {
                    print_ontology_summary(&summary);
                }
                ExitCode::SUCCESS
            }
            Err(err) => {
                if json {
                    MachinePresenter::present_error(
                        Some(&repository),
                        "QueryError",
                        &err.to_string(),
                    );
                } else {
                    eprintln!("kat ontology: {err}");
                }
                ExitCode::FAILURE
            }
        },
        Some(OntologyCommands::Upgrade) => cmd_ontology_upgrade(&repository, json),
        Some(OntologyCommands::Show { type_id }) => {
            match show_ontology_type(&repository, &type_id) {
                Ok(view) => {
                    if json {
                        MachinePresenter::present_success(&repository, &view);
                    } else if compact {
                        print_ontology_type_view_compact(&view);
                    } else {
                        print_ontology_type_view(&view);
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    if json {
                        MachinePresenter::present_error_with_details(
                            Some(&repository),
                            "ResolveError",
                            &err.to_string(),
                            serde_json::json!({ "type_id": type_id }),
                        );
                    } else {
                        eprintln!("kat ontology show: {err}");
                    }
                    ExitCode::FAILURE
                }
            }
        }
    }
}

fn cmd_ontology_upgrade(repository: &Repository, json: bool) -> ExitCode {
    let fail = |code: &str, message: String| {
        if json {
            MachinePresenter::present_error(Some(repository), code, &message);
        } else {
            eprintln!("kat ontology upgrade: {message}");
        }
        ExitCode::FAILURE
    };
    if has_draft_session(repository.root_dir()) {
        return fail(
            "DraftOpen",
            "a draft change transaction is open; commit or abort it first".to_string(),
        );
    }
    match upgrade_core_ontology(repository, Some("Adopt current core ontology".to_string())) {
        Ok(OntologyUpgrade::AlreadyCurrent { ontology_version }) => {
            if json {
                MachinePresenter::present_success(
                    repository,
                    &serde_json::json!({ "upgraded": false, "ontology_version": ontology_version }),
                );
            } else {
                println!(
                    "ontology already current ({})",
                    short_object_id(&ontology_version)
                );
            }
            ExitCode::SUCCESS
        }
        Ok(OntologyUpgrade::Upgraded {
            previous_version,
            new_version,
            diff,
            state_id,
            change_revision_id,
        }) => {
            if json {
                MachinePresenter::present_success(
                    repository,
                    &serde_json::json!({
                        "upgraded": true,
                        "previous_ontology_version": previous_version,
                        "ontology_version": new_version,
                        "state_id": state_id,
                        "change_revision_id": change_revision_id,
                        "diff": diff,
                    }),
                );
            } else {
                println!(
                    "upgraded ontology {} -> {}",
                    short_object_id(&previous_version),
                    short_object_id(&new_version)
                );
                for (label, items) in [
                    ("added element types", &diff.added_element_types),
                    ("changed element types", &diff.changed_element_types),
                    ("removed element types", &diff.removed_element_types),
                    ("added relationship types", &diff.added_relationship_types),
                    (
                        "changed relationship types",
                        &diff.changed_relationship_types,
                    ),
                    (
                        "removed relationship types",
                        &diff.removed_relationship_types,
                    ),
                ] {
                    if !items.is_empty() {
                        println!("  {label}:");
                        for item in items {
                            println!("    {item}");
                        }
                    }
                }
                println!("  change_revision_id: {change_revision_id}");
                println!("run kat record to publish this change");
            }
            ExitCode::SUCCESS
        }
        Err(err) => fail("OntologyUpgradeFailed", err.to_string()),
    }
}

fn print_ontology_summary(summary: &OntologySummary) {
    println!("ONTOLOGY");
    println!("  id:       {}", summary.ontology_id);
    println!("  version:  {}", summary.ontology_version_id);
    println!();

    println!("ELEMENT TYPES ({})", summary.element_types.len());
    let max_elem_type_len = summary
        .element_types
        .iter()
        .map(|e| e.type_id.len())
        .max()
        .unwrap_or(4)
        .max(4);
    println!("  {:width$}  NAME", "TYPE", width = max_elem_type_len);
    for elem in &summary.element_types {
        println!(
            "  {:width$}  {}",
            elem.type_id,
            elem.name,
            width = max_elem_type_len
        );
    }
    println!();

    println!("RELATIONSHIP TYPES ({})", summary.relationship_types.len());
    let max_rel_type_len = summary
        .relationship_types
        .iter()
        .map(|r| r.type_id.len())
        .max()
        .unwrap_or(4)
        .max(4);
    let max_rel_name_len = summary
        .relationship_types
        .iter()
        .map(|r| r.name.len())
        .max()
        .unwrap_or(4)
        .max(4);
    let max_sources_len = summary
        .relationship_types
        .iter()
        .map(|r| r.allowed_source_types.join(", ").len())
        .max()
        .unwrap_or(7)
        .max(7);

    println!(
        "  {:t_width$}  {:n_width$}  {:s_width$}  TARGETS",
        "TYPE",
        "NAME",
        "SOURCES",
        t_width = max_rel_type_len,
        n_width = max_rel_name_len,
        s_width = max_sources_len
    );
    for rel in &summary.relationship_types {
        let sources_str = rel.allowed_source_types.join(", ");
        let targets_str = rel.allowed_target_types.join(", ");
        println!(
            "  {:t_width$}  {:n_width$}  {:s_width$}  {}",
            rel.type_id,
            rel.name,
            sources_str,
            targets_str,
            t_width = max_rel_type_len,
            n_width = max_rel_name_len,
            s_width = max_sources_len
        );
    }
}

fn print_ontology_summary_compact(summary: &OntologySummary) {
    println!("ELEMENT TYPES");
    for elem in &summary.element_types {
        let short = elem.type_id.rsplit('/').next().unwrap_or(&elem.type_id);
        println!("  {short}");
    }
    println!();

    println!("RELATIONSHIP TYPES");
    let max_rel_short_len = summary
        .relationship_types
        .iter()
        .map(|r| r.type_id.rsplit('/').next().unwrap_or(&r.type_id).len())
        .max()
        .unwrap_or(4)
        .max(4);
    let max_sources_short_len = summary
        .relationship_types
        .iter()
        .map(|r| {
            r.allowed_source_types
                .iter()
                .map(|s| s.rsplit('/').next().unwrap_or(s))
                .collect::<Vec<_>>()
                .join(", ")
                .len()
        })
        .max()
        .unwrap_or(7)
        .max(7);

    println!(
        "  {:t_width$}  {:s_width$}  TARGETS",
        "TYPE",
        "SOURCES",
        t_width = max_rel_short_len,
        s_width = max_sources_short_len
    );
    for rel in &summary.relationship_types {
        let rel_short = rel.type_id.rsplit('/').next().unwrap_or(&rel.type_id);
        let sources_short = rel
            .allowed_source_types
            .iter()
            .map(|s| s.rsplit('/').next().unwrap_or(s))
            .collect::<Vec<_>>()
            .join(", ");
        let targets_short = rel
            .allowed_target_types
            .iter()
            .map(|t| t.rsplit('/').next().unwrap_or(t))
            .collect::<Vec<_>>()
            .join(", ");

        println!(
            "  {:t_width$}  {:s_width$}  {}",
            rel_short,
            sources_short,
            targets_short,
            t_width = max_rel_short_len,
            s_width = max_sources_short_len
        );
    }
}

fn print_ontology_type_view(view: &OntologyTypeView) {
    match view {
        OntologyTypeView::Element(elem) => {
            println!("{}", elem.type_id);
            println!();
            println!("Kind:");
            println!("  element");
            println!();
            println!("Name:");
            println!("  {}", elem.name);
            println!();
            println!("Outgoing relationships:");
            if elem.outgoing.is_empty() {
                println!("  none");
            } else {
                let max_rel_id_len = elem
                    .outgoing
                    .iter()
                    .map(|cap| cap.relationship_type_id.len())
                    .max()
                    .unwrap_or(0);
                for cap in &elem.outgoing {
                    println!(
                        "  {:width$}   -> {}",
                        cap.relationship_type_id,
                        cap.counterpart_type_id,
                        width = max_rel_id_len
                    );
                }
            }
            println!();
            println!("Incoming relationships:");
            if elem.incoming.is_empty() {
                println!("  none");
            } else {
                let max_rel_id_len = elem
                    .incoming
                    .iter()
                    .map(|cap| cap.relationship_type_id.len())
                    .max()
                    .unwrap_or(0);
                for cap in &elem.incoming {
                    println!(
                        "  {:width$}   <- {}",
                        cap.relationship_type_id,
                        cap.counterpart_type_id,
                        width = max_rel_id_len
                    );
                }
            }
        }
        OntologyTypeView::Relationship(rel) => {
            println!("{}", rel.type_id);
            println!();
            println!("Kind:");
            println!("  relationship");
            println!();
            println!("Name:");
            println!("  {}", rel.name);
            println!();
            println!("Sources:");
            for src in &rel.allowed_source_types {
                println!("  {src}");
            }
            println!();
            println!("Targets:");
            for tgt in &rel.allowed_target_types {
                println!("  {tgt}");
            }
        }
    }
}

fn print_ontology_type_view_compact(view: &OntologyTypeView) {
    fn short(s: &str) -> &str {
        s.rsplit('/').next().unwrap_or(s)
    }

    match view {
        OntologyTypeView::Element(elem) => {
            println!("{}", short(&elem.type_id));
            println!("kind: element");
            println!();
            println!("outgoing:");
            if elem.outgoing.is_empty() {
                println!("  none");
            } else {
                for cap in &elem.outgoing {
                    println!(
                        "  {} -> {}",
                        short(&cap.relationship_type_id),
                        short(&cap.counterpart_type_id)
                    );
                }
            }
            println!();
            println!("incoming:");
            if elem.incoming.is_empty() {
                println!("  none");
            } else {
                for cap in &elem.incoming {
                    println!(
                        "  {} <- {}",
                        short(&cap.relationship_type_id),
                        short(&cap.counterpart_type_id)
                    );
                }
            }
        }
        OntologyTypeView::Relationship(rel) => {
            println!("{}", short(&rel.type_id));
            println!("kind: relationship");
            println!();
            println!("sources:");
            for src in &rel.allowed_source_types {
                println!("  {}", short(src));
            }
            println!();
            println!("targets:");
            for tgt in &rel.allowed_target_types {
                println!("  {}", short(tgt));
            }
        }
    }
}

fn run_finalize(json: bool) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repo) => repo,
        Err(e) => return collaboration_error(None, json, "finalize", "NotInRepository", e),
    };
    let repo_root = repository.root_dir();
    let ws = match try_open_workspace(repo_root) {
        Ok(ws) => ws,
        Err(e) => {
            return collaboration_error(
                Some(&repository),
                json,
                "finalize",
                "WorkspaceNotFound",
                e,
            );
        }
    };

    let backend = match kat::repository::workspace::git::GitWorkspaceBackend::open(repo_root) {
        Ok(backend) => backend,
        Err(e) => {
            return collaboration_error(
                Some(&repository),
                json,
                "finalize",
                "WorkspaceError",
                format!("Failed to open workspace backend: {e}"),
            );
        }
    };

    match kat::repository::reconcile::finalize_reconciliation_session(repo_root, &backend) {
        Ok(_) => {
            if json {
                let new_ws = match try_open_workspace(repo_root) {
                    Ok(ws) => ws,
                    Err(e) => {
                        return collaboration_error(
                            Some(&repository),
                            true,
                            "finalize",
                            "WorkspaceNotFound",
                            e,
                        );
                    }
                };
                MachinePresenter::present_success(
                    &repository,
                    &serde_json::json!({
                        "workspace_id": ws.id,
                        "from_revision": ws.base_revision,
                        "to_revision": new_ws.base_revision
                    }),
                );
            } else {
                println!("Successfully finalized reconciliation session.");
            }
            ExitCode::SUCCESS
        }
        Err(e) => collaboration_error(Some(&repository), json, "finalize", "FinalizeFailed", e),
    }
}
fn run_advance(target: String, json: bool) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repo) => repo,
        Err(error) => {
            if json {
                MachinePresenter::present_error(None, "OpenFailed", &error.to_string());
            } else {
                eprintln!("kat advance: {error}");
            }
            return ExitCode::FAILURE;
        }
    };

    let ws = match try_open_workspace(repository.root_dir()) {
        Ok(ws) => ws,
        Err(e) => {
            if json {
                MachinePresenter::present_error(
                    Some(&repository),
                    "WorkspaceNotFound",
                    &e.to_string(),
                );
            } else {
                eprintln!("kat advance: Workspace not found: {}", e);
            }
            return ExitCode::FAILURE;
        }
    };

    let target_rev = match std::str::FromStr::from_str(&target) {
        Ok(id) => id,
        Err(_) => {
            if json {
                MachinePresenter::present_error(
                    Some(&repository),
                    "InvalidTarget",
                    "Invalid target revision ID",
                );
            } else {
                eprintln!(
                    "kat advance: Invalid target revision ID format (expected 64-char hex): {}",
                    target
                );
            }
            return ExitCode::FAILURE;
        }
    };

    let divergence = match kat::repository::topology::compare_ancestry(
        repository.object_store(),
        ws.base_revision,
        target_rev,
    ) {
        Ok(d) => d,
        Err(e) => {
            if json {
                MachinePresenter::present_error(Some(&repository), "AncestryError", &e.to_string());
            } else {
                eprintln!("kat advance: Failed to compare ancestry: {}", e);
            }
            return ExitCode::FAILURE;
        }
    };

    use kat::repository::topology::DivergenceState;
    match divergence {
        DivergenceState::Same => {
            if json {
                let data = serde_json::json!({
                    "advanced": false, "reason": "already at target",
                    "workspace_id": ws.id,
                    "from_revision": ws.base_revision,
                    "to_revision": ws.base_revision
                });
                MachinePresenter::present_success(&repository, &data);
            } else {
                println!("Already at target revision.");
            }
            return ExitCode::SUCCESS;
        }
        DivergenceState::OtherAhead => {
            // Proceed to transition
        }
        DivergenceState::LocalAhead => {
            if json {
                MachinePresenter::present_error(
                    Some(&repository),
                    "TopologyRejected",
                    "Target is behind the current workspace",
                );
            } else {
                eprintln!("kat advance: Target is behind the current workspace.");
            }
            return ExitCode::FAILURE;
        }
        DivergenceState::Diverged { .. } => {
            if json {
                MachinePresenter::present_error(
                    Some(&repository),
                    "TopologyRejected",
                    "Histories have diverged. Use kat reconcile.",
                );
            } else {
                eprintln!("kat advance: Histories have diverged. Use `kat reconcile`.");
            }
            return ExitCode::FAILURE;
        }
        DivergenceState::AmbiguousMergeBase { .. } | DivergenceState::Unrelated => {
            if json {
                MachinePresenter::present_error(
                    Some(&repository),
                    "TopologyRejected",
                    "Invalid or unrelated ancestry",
                );
            } else {
                eprintln!("kat advance: Invalid or unrelated ancestry.");
            }
            return ExitCode::FAILURE;
        }
    }

    let backend =
        match kat::repository::workspace::git::GitWorkspaceBackend::open(repository.root_dir()) {
            Ok(backend) => backend,
            Err(e) => {
                if json {
                    MachinePresenter::present_error(
                        Some(&repository),
                        "WorkspaceError",
                        &e.to_string(),
                    );
                } else {
                    eprintln!("kat advance: Physical workspace not found: {}", e);
                }
                return ExitCode::FAILURE;
            }
        };

    match kat::repository::transition::transition_workspace_to_revision(
        repository.root_dir(),
        &backend,
        target_rev,
    ) {
        Ok(_) => {
            if json {
                let data = serde_json::json!({
                    "advanced": true, "target": target_rev.to_string(),
                    "workspace_id": ws.id,
                    "from_revision": ws.base_revision,
                    "to_revision": target_rev
                });
                MachinePresenter::present_success(&repository, &data);
            } else {
                println!("Successfully advanced workspace to {}", target_rev);
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            if json {
                MachinePresenter::present_error(
                    Some(&repository),
                    "TransitionFailed",
                    &e.to_string(),
                );
            } else {
                eprintln!("kat advance: Transition failed: {}", e);
            }
            ExitCode::FAILURE
        }
    }
}

fn run_switch(target: String, json: bool) -> ExitCode {
    let repository = match open_repository(Path::new(".")) {
        Ok(repo) => repo,
        Err(error) => {
            if json {
                MachinePresenter::present_error(None, "OpenFailed", &error.to_string());
            } else {
                eprintln!("kat switch: {error}");
            }
            return ExitCode::FAILURE;
        }
    };

    let ws = match try_open_workspace(repository.root_dir()) {
        Ok(ws) => ws,
        Err(e) => {
            if json {
                MachinePresenter::present_error(
                    Some(&repository),
                    "WorkspaceNotFound",
                    &e.to_string(),
                );
            } else {
                eprintln!("kat switch: Workspace not found: {}", e);
            }
            return ExitCode::FAILURE;
        }
    };

    let target_rev = match std::str::FromStr::from_str(&target) {
        Ok(id) => id,
        Err(_) => {
            if json {
                MachinePresenter::present_error(
                    Some(&repository),
                    "InvalidTarget",
                    "Invalid target revision ID",
                );
            } else {
                eprintln!(
                    "kat switch: Invalid target revision ID format (expected 64-char hex): {}",
                    target
                );
            }
            return ExitCode::FAILURE;
        }
    };

    let divergence = match kat::repository::topology::compare_ancestry(
        repository.object_store(),
        ws.base_revision,
        target_rev,
    ) {
        Ok(d) => d,
        Err(e) => {
            if json {
                MachinePresenter::present_error(Some(&repository), "AncestryError", &e.to_string());
            } else {
                eprintln!("kat switch: Failed to compare ancestry: {}", e);
            }
            return ExitCode::FAILURE;
        }
    };

    use kat::repository::topology::DivergenceState;
    if divergence == DivergenceState::Same {
        if json {
            let data = serde_json::json!({
                "switched": false, "reason": "already at target",
                "workspace_id": ws.id,
                "from_revision": ws.base_revision,
                "to_revision": ws.base_revision
            });
            MachinePresenter::present_success(&repository, &data);
        } else {
            println!("Already at target revision.");
        }
        return ExitCode::SUCCESS;
    }

    let backend =
        match kat::repository::workspace::git::GitWorkspaceBackend::open(repository.root_dir()) {
            Ok(backend) => backend,
            Err(e) => {
                if json {
                    MachinePresenter::present_error(
                        Some(&repository),
                        "WorkspaceError",
                        &e.to_string(),
                    );
                } else {
                    eprintln!("kat switch: Physical workspace not found: {}", e);
                }
                return ExitCode::FAILURE;
            }
        };

    match kat::repository::transition::transition_workspace_to_revision(
        repository.root_dir(),
        &backend,
        target_rev,
    ) {
        Ok(_) => {
            if json {
                let data = serde_json::json!({
                    "switched": true, "target": target_rev.to_string(),
                    "workspace_id": ws.id,
                    "from_revision": ws.base_revision,
                    "to_revision": target_rev
                });
                MachinePresenter::present_success(&repository, &data);
            } else {
                println!("Successfully switched workspace to {}", target_rev);
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            if json {
                MachinePresenter::present_error(
                    Some(&repository),
                    "TransitionFailed",
                    &e.to_string(),
                );
            } else {
                eprintln!("kat switch: Transition failed: {}", e);
            }
            ExitCode::FAILURE
        }
    }
}

/// Display form of a type ID: drops the namespace (`kat.core/requirement` -> `requirement`).
fn short_type(type_id: &str) -> &str {
    type_id.rsplit('/').next().unwrap_or(type_id)
}

#[cfg(test)]
mod tests {
    /// Proves the binary target's test harness runs.
    #[test]
    fn harness_works() {}
}
