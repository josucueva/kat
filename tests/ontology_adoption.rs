//! `AdoptOntologyVersion` (operation kind 8) and `kat ontology upgrade`.

use std::path::Path;
use std::process::{Command, Output};

use kat::domain::identity::{ElementId, ObjectId, RelationshipId};
use kat::domain::ontology::OntologyVersion;
use kat::domain::operation::Operation;
use kat::domain::property::PropertyValue;
use kat::domain::revision::RepositoryRevision;
use kat::domain::workspace::Workspace;
use kat::encoding::cbor::canonical_bytes;
use kat::encoding::decode_canonical;
use kat::encoding::object::{CanonicalObject, CanonicalPayload};
use kat::repository::OntologyError;
use kat::repository::change::{
    AdoptOntologyVersionInput, ChangeError, CreateElementInput, LinkElementInput, OntologyUpgrade,
    PreconditionError, StagedOperationInput, publish_single_operation,
    stage_operation_into_session, upgrade_core_ontology,
};
use kat::repository::init::{init_repository, initial_core_ontology};
use kat::repository::open::{Repository, open_repository};
use kat::repository::ref_store::{AcceptedRef, FileRefStore};
use kat::repository::session::begin_draft_session;
use kat::repository::workspace::state::{read_workspace_state, write_workspace_state_atomic};
use uuid::Uuid;

fn put_ontology(repo: &Repository, ontology: OntologyVersion) -> ObjectId {
    let bytes = canonical_bytes(&CanonicalObject {
        payload: CanonicalPayload::OntologyVersion(ontology),
    })
    .unwrap();
    repo.object_store().put(&bytes).unwrap()
}

/// The core ontology as it was before Step 14.6: `represents` could only
/// target implementations and there was no `contributes-to`.
fn old_core(id: kat::domain::identity::OntologyId) -> OntologyVersion {
    let mut o = initial_core_ontology(id);
    o.relationship_types
        .retain(|r| r.type_id != "kat.core/contributes-to");
    for r in &mut o.relationship_types {
        if r.type_id == "kat.core/represents" {
            r.allowed_target_types = vec!["kat.core/implementation".into()];
        }
    }
    o
}

fn adopt(expected: ObjectId, new: ObjectId) -> StagedOperationInput {
    StagedOperationInput::AdoptOntologyVersion(AdoptOntologyVersionInput {
        expected_ontology_version: expected,
        new_ontology_version: new,
    })
}

fn precondition(err: ChangeError) -> PreconditionError {
    match err {
        ChangeError::Precondition(p) => p,
        other => panic!("expected a precondition error, got {other}"),
    }
}

fn create(dir: &Path, n: u128, type_id: &str) -> ElementId {
    let repo = &open_repository(dir).unwrap();
    let element_id = ElementId::from_uuid(Uuid::from_u128(n));
    publish_single_operation(
        repo,
        StagedOperationInput::CreateElement(CreateElementInput {
            element_id,
            type_id: type_id.into(),
            properties: vec![("title".into(), PropertyValue::Text(format!("e{n}")))],
        }),
        None,
    )
    .unwrap();
    element_id
}

fn link(dir: &Path, n: u128, kind: &str, source: ElementId, target: ElementId) {
    let repo = &open_repository(dir).unwrap();
    publish_single_operation(
        repo,
        StagedOperationInput::LinkElement(LinkElementInput {
            relationship_id: RelationshipId::from_uuid(Uuid::from_u128(n)),
            relationship_type_id: kind.into(),
            source_element_id: source,
            target_element_id: target,
            properties: vec![],
        }),
        None,
    )
    .unwrap();
}

/// Fresh repository whose empty state uses `old_core` (no elements yet).
fn repo_with_ontology(
    dir: &Path,
    f: impl FnOnce(kat::domain::identity::OntologyId) -> OntologyVersion,
) -> Repository {
    init_repository(dir).unwrap();
    let repo = open_repository(dir).unwrap();
    let ontology = f(ontology_id_of(&repo));
    let id = put_ontology(&repo, ontology);
    let mut state = match decode_canonical(&repo.object_store().get(repo.accepted.state).unwrap())
        .unwrap()
        .payload
    {
        CanonicalPayload::SemanticState(s) => s,
        _ => unreachable!(),
    };
    state.ontology_version = id;
    let state_id = repo
        .object_store()
        .put(
            &canonical_bytes(&CanonicalObject {
                payload: CanonicalPayload::SemanticState(state),
            })
            .unwrap(),
        )
        .unwrap();
    repo.ref_store()
        .compare_and_swap_accepted(
            &repo.accepted,
            &AcceptedRef {
                state: state_id,
                change: None,
            },
        )
        .unwrap();
    open_repository(dir).unwrap()
}

fn accepted_state(repo: &Repository) -> kat::domain::state::SemanticState {
    match decode_canonical(&repo.object_store().get(repo.accepted.state).unwrap())
        .unwrap()
        .payload
    {
        CanonicalPayload::SemanticState(s) => s,
        _ => unreachable!(),
    }
}

fn current_ontology_id(repo: &Repository) -> ObjectId {
    accepted_state(repo).ontology_version
}

fn ontology_id_of(repo: &Repository) -> kat::domain::identity::OntologyId {
    match decode_canonical(&repo.object_store().get(current_ontology_id(repo)).unwrap())
        .unwrap()
        .payload
    {
        CanonicalPayload::OntologyVersion(o) => o.ontology_id,
        _ => unreachable!(),
    }
}

#[test]
fn adoption_replaces_only_the_ontology_version() {
    let dir = tempfile::tempdir().unwrap();
    repo_with_ontology(dir.path(), old_core);
    let artifact = create(dir.path(), 1, "kat.core/artifact");
    let repo = open_repository(dir.path()).unwrap();
    let before = accepted_state(&repo);
    let old = before.ontology_version;
    let new = put_ontology(&repo, initial_core_ontology(ontology_id_of(&repo)));

    let (op, published) = publish_single_operation(&repo, adopt(old, new), None).unwrap();
    assert_eq!(
        op,
        Operation::AdoptOntologyVersion {
            expected_ontology_version: old,
            new_ontology_version: new
        }
    );
    assert_eq!(published.persisted.prepared.change.operations, vec![op]);

    let repo = open_repository(dir.path()).unwrap();
    let after = accepted_state(&repo);
    assert_eq!(after.ontology_version, new);
    assert_eq!(after.elements, before.elements);
    assert_eq!(after.relationships, before.relationships);
    assert_eq!(after.elements[0].element_id, artifact);
    // State validation and later changes load the adopted ontology.
    assert!(
        kat::repository::validation_repository::validate_repository(&repo)
            .unwrap()
            .violations
            .is_empty()
    );
    let validation = create(dir.path(), 2, "kat.core/validation");
    link(dir.path(), 10, "kat.core/represents", artifact, validation);
}

#[test]
fn adoption_rejection_paths() {
    let dir = tempfile::tempdir().unwrap();
    let repo = repo_with_ontology(dir.path(), old_core);
    let ontology_id = ontology_id_of(&repo);
    let current = current_ontology_id(&repo);
    let newer = put_ontology(&repo, initial_core_ontology(ontology_id));

    // wrong expected version
    assert_eq!(
        precondition(publish_single_operation(&repo, adopt(newer, newer), None).unwrap_err()),
        PreconditionError::OntologyVersionMismatch {
            expected: newer,
            actual: current
        }
    );
    // unchanged
    assert_eq!(
        precondition(publish_single_operation(&repo, adopt(current, current), None).unwrap_err()),
        PreconditionError::OntologyVersionUnchanged
    );
    // missing object
    let missing = ObjectId::from_bytes([7; 32]);
    assert!(matches!(
        publish_single_operation(&repo, adopt(current, missing), None).unwrap_err(),
        ChangeError::ObjectStore(_)
    ));
    // wrong kind of object
    let state_id = repo.accepted.state;
    assert!(matches!(
        publish_single_operation(&repo, adopt(current, state_id), None).unwrap_err(),
        ChangeError::UnexpectedObjectKind { .. }
    ));
    // different ontology identity
    let foreign = put_ontology(
        &repo,
        initial_core_ontology(kat::domain::identity::OntologyId::new()),
    );
    assert!(matches!(
        precondition(publish_single_operation(&repo, adopt(current, foreign), None).unwrap_err()),
        PreconditionError::OntologyIdentityMismatch { .. }
    ));
    // nothing was published by any rejected attempt
    assert_eq!(open_repository(dir.path()).unwrap().accepted, repo.accepted);
}

#[test]
fn adoption_must_be_the_only_operation() {
    let dir = tempfile::tempdir().unwrap();
    let repo = repo_with_ontology(dir.path(), old_core);
    let current = current_ontology_id(&repo);
    let newer = put_ontology(&repo, initial_core_ontology(ontology_id_of(&repo)));

    // adopt after another operation
    let mut session = begin_draft_session(&repo, None).unwrap();
    stage_operation_into_session(
        &repo,
        &mut session,
        StagedOperationInput::CreateElement(CreateElementInput {
            element_id: ElementId::from_uuid(Uuid::from_u128(1)),
            type_id: "kat.core/requirement".into(),
            properties: vec![("title".into(), PropertyValue::Text("r".into()))],
        }),
    )
    .unwrap();
    assert_eq!(
        precondition(
            stage_operation_into_session(&repo, &mut session, adopt(current, newer)).unwrap_err()
        ),
        PreconditionError::OntologyAdoptionNotSole
    );
    std::fs::remove_file(dir.path().join(".kat/work/change/session.json")).unwrap();

    // another operation after adopt
    let mut session = begin_draft_session(&repo, None).unwrap();
    stage_operation_into_session(&repo, &mut session, adopt(current, newer)).unwrap();
    let err = stage_operation_into_session(
        &repo,
        &mut session,
        StagedOperationInput::CreateElement(CreateElementInput {
            element_id: ElementId::from_uuid(Uuid::from_u128(2)),
            type_id: "kat.core/requirement".into(),
            properties: vec![("title".into(), PropertyValue::Text("r".into()))],
        }),
    )
    .unwrap_err();
    assert_eq!(
        precondition(err),
        PreconditionError::OntologyAdoptionNotSole
    );
}

#[test]
fn adoption_rejects_state_that_does_not_conform_to_the_new_ontology() {
    let dir = tempfile::tempdir().unwrap();
    let repo = repo_with_ontology(dir.path(), initial_core_ontology);
    let ontology_id = ontology_id_of(&repo);
    let current = current_ontology_id(&repo);
    let requirement = create(dir.path(), 1, "kat.core/requirement");
    let implementation = create(dir.path(), 2, "kat.core/implementation");
    link(
        dir.path(),
        10,
        "kat.core/realizes",
        implementation,
        requirement,
    );
    let repo = open_repository(dir.path()).unwrap();

    // Lacks an element type in use.
    let mut no_requirement = initial_core_ontology(ontology_id);
    no_requirement
        .element_types
        .retain(|t| t.type_id != "kat.core/requirement");
    let new = put_ontology(&repo, no_requirement);
    match precondition(publish_single_operation(&repo, adopt(current, new), None).unwrap_err()) {
        PreconditionError::OntologyAdoptionNonConforming { subject, cause } => {
            assert_eq!(subject, format!("element {requirement}"));
            assert_eq!(
                *cause,
                OntologyError::UnknownElementType("kat.core/requirement".into())
            );
        }
        other => panic!("unexpected {other}"),
    }

    // Keeps every type but no longer allows the relationship's source.
    let mut narrow = initial_core_ontology(ontology_id);
    for r in &mut narrow.relationship_types {
        if r.type_id == "kat.core/realizes" {
            r.allowed_source_types = vec!["kat.core/artifact".into()];
        }
    }
    let new = put_ontology(&repo, narrow);
    let err = publish_single_operation(&repo, adopt(current, new), None).unwrap_err();
    let message = err.to_string();
    match precondition(err) {
        PreconditionError::OntologyAdoptionNonConforming { subject, cause } => {
            assert_eq!(
                subject,
                format!(
                    "relationship {}",
                    RelationshipId::from_uuid(Uuid::from_u128(10))
                )
            );
            assert!(matches!(
                *cause,
                OntologyError::RelationshipSourceTypeNotAllowed { .. }
            ));
            assert!(message.contains("kat.core/implementation"));
        }
        other => panic!("unexpected {other}"),
    }
    assert_eq!(
        current_ontology_id(&open_repository(dir.path()).unwrap()),
        current
    );
}

#[test]
fn upgrade_core_ontology_reports_diff_then_already_current() {
    let dir = tempfile::tempdir().unwrap();
    let repo = repo_with_ontology(dir.path(), old_core);
    match upgrade_core_ontology(&repo, None).unwrap() {
        OntologyUpgrade::Upgraded { diff, .. } => {
            assert_eq!(diff.added_relationship_types, ["kat.core/contributes-to"]);
            assert_eq!(
                diff.changed_relationship_types,
                ["kat.core/represents: allowed targets +kat.core/validation"]
            );
        }
        other => panic!("unexpected {other:?}"),
    }
    let repo = open_repository(dir.path()).unwrap();
    assert!(matches!(
        upgrade_core_ontology(&repo, None).unwrap(),
        OntologyUpgrade::AlreadyCurrent { .. }
    ));
}

// ---- CLI ----

fn run(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kat"))
        .args(args)
        .current_dir(root)
        .output()
        .expect("kat process starts")
}

fn success(root: &Path, args: &[&str]) -> String {
    let out = run(root, args);
    assert!(
        out.status.success(),
        "kat {args:?} failed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn failure(root: &Path, args: &[&str]) -> String {
    let out = run(root, args);
    assert!(!out.status.success(), "kat {args:?} unexpectedly succeeded");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn element_id(output: &str) -> String {
    output
        .lines()
        .find_map(|l| {
            l.trim()
                .strip_prefix("element_id:")
                .map(|v| v.trim().to_owned())
        })
        .unwrap_or_else(|| panic!("no element_id in:\n{output}"))
}

/// Rewrites a freshly initialized (empty) v0.5 repository to the old core
/// ontology: new S0 and initial RepositoryRevision, same workspace snapshot.
fn downgrade_to_old_core(root: &Path) {
    let repo = open_repository(root).unwrap();
    let old = put_ontology(&repo, old_core(ontology_id_of(&repo)));
    let mut state = accepted_state(&repo);
    state.ontology_version = old;
    let state_id = repo
        .object_store()
        .put(
            &canonical_bytes(&CanonicalObject {
                payload: CanonicalPayload::SemanticState(state),
            })
            .unwrap(),
        )
        .unwrap();
    let workspace = read_workspace_state(root).unwrap();
    let mut revision: RepositoryRevision = repo.read_revision(workspace.base_revision).unwrap();
    revision.semantic_state = kat::domain::identity::SemanticStateId::from_object_id(state_id);
    let revision_id = repo
        .object_store()
        .put(
            &canonical_bytes(&CanonicalObject {
                payload: CanonicalPayload::RepositoryRevision(revision),
            })
            .unwrap(),
        )
        .unwrap();
    FileRefStore::new(root.join(".kat"))
        .compare_and_swap_accepted(
            &repo.accepted,
            &AcceptedRef {
                state: state_id,
                change: None,
            },
        )
        .unwrap();
    write_workspace_state_atomic(
        root,
        &Workspace {
            id: workspace.id,
            base_revision: kat::domain::identity::RepositoryRevisionId::from_object_id(revision_id),
        },
    )
    .unwrap();
}

#[test]
fn ontology_upgrade_end_to_end() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    success(root, &["init"]);
    downgrade_to_old_core(root);

    let requirement = element_id(&success(
        root,
        &["create", "requirement", "--title", "Req A"],
    ));
    let implementation = element_id(&success(
        root,
        &["create", "implementation", "--title", "Impl"],
    ));
    let validation = element_id(&success(
        root,
        &["create", "validation", "--title", "Tests"],
    ));
    let artifact = element_id(&success(
        root,
        &["create", "artifact", "--title", "tests.rs"],
    ));

    // Rejected before the upgrade.
    let rejected = failure(root, &["link", "represents", &artifact, &validation]);
    assert!(
        rejected.contains("does not allow target element type"),
        "{rejected}"
    );
    assert!(
        failure(
            root,
            &["link", "contributes-to", &implementation, &requirement]
        )
        .contains("contributes-to")
    );

    // Upgrade refuses while a draft is open.
    success(root, &["change", "begin"]);
    assert!(failure(root, &["ontology", "upgrade"]).contains("draft"));
    success(root, &["abort"]);

    let upgraded = success(root, &["ontology", "upgrade"]);
    assert!(upgraded.contains("kat.core/contributes-to"), "{upgraded}");
    assert!(upgraded.contains("kat.core/represents"), "{upgraded}");
    assert!(upgraded.contains("+kat.core/validation"), "{upgraded}");

    // Second upgrade is a no-op.
    assert!(success(root, &["ontology", "upgrade"]).contains("already current"));
    let json: serde_json::Value =
        serde_json::from_str(&success(root, &["ontology", "upgrade", "--json"])).unwrap();
    assert_eq!(json["data"]["upgraded"], false);

    // Now both links work.
    success(root, &["link", "represents", &artifact, &validation]);
    success(
        root,
        &["link", "contributes-to", &implementation, &requirement],
    );

    // contributes-to is not realization: GQ-02 still flags the requirement.
    let check = String::from_utf8(run(root, &["check"]).stdout).unwrap();
    let gq02: Vec<&str> = check.lines().filter(|l| l.contains("GQ-02")).collect();
    assert!(
        gq02.iter().any(|l| l.contains("Req A")),
        "GQ-02 must flag the requirement:\n{check}"
    );

    // History shows the adoption; kat record publishes everything.
    let history = success(root, &["history"]);
    assert!(history.contains("adopt ontology version"), "{history}");
    success(root, &["record"]);
    success(root, &["validate"]);
}
