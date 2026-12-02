//! Advisory Graph Quality Diagnostics (GQ-01 to GQ-04) and Aggregated Check Porcelain.

use crate::domain::element::KnowledgeElementVersion;
use crate::domain::identity::ElementId;
use crate::domain::property::PropertyValue;
use crate::domain::relationship::RelationshipVersion;
use crate::domain::state::SemanticState;
use crate::encoding::object::{CanonicalPayload, ObjectKind};
use crate::repository::object_store::ObjectStore;
use crate::repository::open::Repository;
use crate::repository::query::{
    ArtifactAccountabilityReport, QueryError, analyze_artifact_accountability, load_typed,
};
use crate::repository::session::{DraftSessionError, DraftSessionState, read_draft_session};
use crate::repository::validation::repository::{ValidationReport, validate_repository_state};

/// Severity level for graph quality diagnostic findings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum QualitySeverity {
    /// Advisory diagnostic finding (does NOT cause process exit code 1 or repository invalidation).
    Advisory,
}

/// A single advisory graph quality diagnostic finding.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GraphQualityFinding {
    /// Rule identifier (e.g. "GQ-01", "GQ-02", "GQ-03", "GQ-04").
    pub rule_id: String,
    /// Severity level (Advisory).
    pub severity: QualitySeverity,
    /// Target element identity (if target-specific).
    pub target_element_id: Option<ElementId>,
    /// Target element title (if present).
    pub target_title: Option<String>,
    /// Human-oriented description of the finding.
    pub message: String,
    /// Supporting details or context lines.
    pub details: Vec<String>,
}

/// Aggregated graph quality diagnostic report.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GraphQualityReport {
    /// Total count of advisory findings detected.
    pub total_findings: usize,
    /// List of diagnostic findings.
    pub findings: Vec<GraphQualityFinding>,
}

/// Aggregated result for porcelain `kat check`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CheckReport {
    /// True if 0 mechanical invariant or ontology violations exist.
    pub repository_clean: bool,
    /// Staged operation count when the open draft was checked; `None` means accepted state.
    pub draft_staged_operations: Option<usize>,
    /// Mechanical validation report (mechanical consistency).
    pub mechanical_validation: ValidationReport,
    /// Advisory graph quality findings report.
    pub graph_quality: GraphQualityReport,
    /// Artifact accountability report (if available).
    pub artifact_accountability: Option<ArtifactAccountabilityReport>,
}

fn element_title(ev: &crate::domain::element::KnowledgeElementVersion) -> &str {
    for (k, v) in &ev.properties {
        if k.as_str() == "title"
            && let PropertyValue::Text(t) = v
        {
            return t.as_str();
        }
    }
    "<untitled>"
}

/// Runs advisory graph quality rule checks against `state`, overlaying staged
/// draft versions that are not yet in the object store.
pub fn analyze_graph_quality(
    store: &ObjectStore,
    state: &SemanticState,
    staged_elements: &[KnowledgeElementVersion],
    staged_relationships: &[RelationshipVersion],
) -> Result<GraphQualityReport, QueryError> {
    let mut relationships = Vec::with_capacity(state.relationships.len());
    for entry in &state.relationships {
        match staged_relationships
            .iter()
            .find(|r| r.relationship_id == entry.relationship_id)
        {
            Some(staged) => relationships.push(staged.clone()),
            None => {
                match load_typed(store, entry.version, ObjectKind::RelationshipVersion)?.payload {
                    CanonicalPayload::RelationshipVersion(rel) => relationships.push(rel),
                    _ => unreachable!("kind verified by load_typed"),
                }
            }
        }
    }

    let mut findings = Vec::new();

    for entry in &state.elements {
        let element = match staged_elements
            .iter()
            .find(|e| e.element_id == entry.element_id)
        {
            Some(staged) => staged.clone(),
            None => match load_typed(store, entry.version, ObjectKind::KnowledgeElementVersion)?
                .payload
            {
                CanonicalPayload::KnowledgeElementVersion(element) => element,
                _ => unreachable!("kind verified by load_typed"),
            },
        };
        let element_id = entry.element_id;
        let incoming: Vec<&str> = relationships
            .iter()
            .filter(|r| r.target_element_id == element_id)
            .map(|r| r.relationship_type.as_str())
            .collect();
        let outgoing: Vec<&str> = relationships
            .iter()
            .filter(|r| r.source_element_id == element_id)
            .map(|r| r.relationship_type.as_str())
            .collect();
        let total_rels = incoming.len() + outgoing.len();
        let title = element_title(&element).to_string();

        // GQ-01: Isolated Unlinked Element
        if total_rels == 0 {
            findings.push(GraphQualityFinding {
                rule_id: "GQ-01".to_string(),
                severity: QualitySeverity::Advisory,
                target_element_id: Some(element_id),
                target_title: Some(title.clone()),
                message: "has no incoming or outgoing relationships".to_string(),
                details: vec!["Consider linking this element to upstream requirements or downstream realizations".to_string()],
            });
        }

        // GQ-02: Requirement Lacks Realization Path
        let type_id = element.type_id.as_str();
        if type_id == "kat.core/requirement"
            || type_id == "kat.core/user-story"
            || type_id == "kat.core/use-case"
            || type_id == "kat.core/goal"
            || type_id == "requirement"
        {
            let has_realization = incoming
                .iter()
                .any(|rel| *rel == "kat.core/realizes" || *rel == "realizes");
            if !has_realization {
                findings.push(GraphQualityFinding {
                    rule_id: "GQ-02".to_string(),
                    severity: QualitySeverity::Advisory,
                    target_element_id: Some(element_id),
                    target_title: Some(title.clone()),
                    message: "has no active incoming realization path via kat.core/realizes".to_string(),
                    details: vec!["Link an implementation element to this requirement using 'kat link --type kat.core/realizes'".to_string()],
                });
            }
        }

        // GQ-03: Implementation Without Artifact Representation Route
        if type_id == "kat.core/implementation"
            || type_id == "kat.core/code"
            || type_id == "kat.core/service"
            || type_id == "kat.core/module"
            || type_id == "implementation"
        {
            let has_artifact_route = incoming
                .iter()
                .any(|rel| *rel == "kat.core/represents" || *rel == "represents");
            if !has_artifact_route {
                findings.push(GraphQualityFinding {
                    rule_id: "GQ-03".to_string(),
                    severity: QualitySeverity::Advisory,
                    target_element_id: Some(element_id),
                    target_title: Some(title.clone()),
                    message: "no modeled Artifact representation route".to_string(),
                    details: vec!["Link an artifact element to this implementation using 'kat link --type kat.core/represents'".to_string()],
                });
            }
        }

        // GQ-04: Design Decision Without Consequence Route
        if type_id == "kat.core/design-decision"
            || type_id == "kat.core/architecture"
            || type_id == "kat.core/decision"
            || type_id == "kat.core/model"
            || type_id == "design-decision"
        {
            let has_consequence = outgoing.iter().any(|rel| {
                matches!(
                    *rel,
                    "kat.core/addresses" | "addresses" | "kat.core/guides" | "guides"
                )
            });
            if !has_consequence {
                findings.push(GraphQualityFinding {
                    rule_id: "GQ-04".to_string(),
                    severity: QualitySeverity::Advisory,
                    target_element_id: Some(element_id),
                    target_title: Some(title.clone()),
                    message: "no consequence route through addresses or guides".to_string(),
                    details: vec![
                        "Link this design decision to a requirement using kat.core/addresses or to an implementation using kat.core/guides".to_string(),
                    ],
                });
            }
        }
    }

    Ok(GraphQualityReport {
        total_findings: findings.len(),
        findings,
    })
}

/// Performs comprehensive mechanical repository check and advisory graph quality analysis.
pub fn run_check(
    repository: &Repository,
    context: Option<crate::repository::query::AccountabilityContext>,
) -> Result<CheckReport, QueryError> {
    let store = repository.object_store();
    // An open draft is what `kat commit` would publish, so check that candidate.
    let draft = match read_draft_session(repository.root_dir()) {
        Ok(session) => Some(session).filter(|session| session.status == DraftSessionState::Open),
        Err(DraftSessionError::NotFound) => None,
        Err(error) => {
            return Err(QueryError::ObjectStore(
                crate::repository::object_store::ObjectStoreError::Io(std::io::Error::other(
                    error.to_string(),
                )),
            ));
        }
    };
    let accepted_state;
    let (state, staged_elements, staged_relationships) = match &draft {
        Some(session) => (
            &session.working_state,
            session.staged_element_versions.as_slice(),
            session.staged_relationship_versions.as_slice(),
        ),
        None => {
            let accepted = repository.ref_store().read_accepted()?;
            accepted_state =
                match load_typed(store, accepted.state, ObjectKind::SemanticState)?.payload {
                    CanonicalPayload::SemanticState(state) => state,
                    _ => unreachable!("kind verified by load_typed"),
                };
            (&accepted_state, &[][..], &[][..])
        }
    };

    let mechanical_validation =
        validate_repository_state(store, state, staged_elements, staged_relationships)?;
    let repository_clean = mechanical_validation.violations.is_empty();
    let graph_quality = analyze_graph_quality(store, state, staged_elements, staged_relationships)?;
    let artifact_accountability = Some(analyze_artifact_accountability(repository, context)?);

    Ok(CheckReport {
        repository_clean,
        draft_staged_operations: draft.as_ref().map(|session| session.operations.len()),
        mechanical_validation,
        graph_quality,
        artifact_accountability,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::init::init_repository;

    #[test]
    fn run_check_on_clean_repo_returns_clean_with_gq_findings() {
        let dir = tempfile::tempdir().unwrap();
        let _repo = init_repository(dir.path()).unwrap();
        let opened = crate::repository::open::open_repository(dir.path()).unwrap();

        let report = run_check(&opened, None).unwrap();
        assert!(report.repository_clean);
        assert_eq!(report.graph_quality.total_findings, 0);
    }

    #[test]
    fn run_check_fails_when_accountability_cannot_read_history() {
        use crate::repository::author::{AuthorClaim, compile_and_stage_claims};
        use crate::repository::change::commit_draft_session;

        let dir = tempfile::tempdir().unwrap();
        init_repository(dir.path()).unwrap();
        let repo = crate::repository::open::open_repository(dir.path()).unwrap();
        let create = |t: &str, h: &str| AuthorClaim::CreateElement {
            type_id: t.to_string(),
            title: h.to_string(),
            description: None,
            handle: Some(h.to_string()),
            locator: None,
        };
        compile_and_stage_claims(
            &repo,
            &[
                create("kat.core/implementation", "@r"),
                create("kat.core/artifact", "@a"),
                AuthorClaim::LinkElement {
                    source_ref: "@a".to_string(),
                    relationship_type_id: "kat.core/represents".to_string(),
                    target_ref: "@r".to_string(),
                },
            ],
        )
        .unwrap();
        commit_draft_session(&repo).unwrap();
        compile_and_stage_claims(&repo, &[create("kat.core/requirement", "@r2")]).unwrap();
        commit_draft_session(&repo).unwrap();
        assert!(
            run_check(&repo, None)
                .unwrap()
                .artifact_accountability
                .is_some()
        );

        // Remove the oldest ChangeRevision: only accountability walks history.
        let oldest = crate::repository::query::history(&repo)
            .unwrap()
            .pop()
            .unwrap()
            .revision_id;
        std::fs::remove_file(dir.path().join(".kat/objects").join(oldest.to_string())).unwrap();

        assert!(run_check(&repo, None).is_err());
    }
}
