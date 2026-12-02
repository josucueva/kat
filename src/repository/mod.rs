//! Physical repository: object store, reference store, metadata,
//! initialization, and open/integrity.

pub mod auth;
pub mod author;
pub mod change;
pub mod clone;
pub mod conflicts;
pub mod error;
pub mod git_http;
pub mod http;
pub mod hub;
pub mod init;
pub mod materialize;
pub mod metadata;
pub mod migration;
pub mod object_store;
pub mod open;
pub mod query;
pub mod reconcile;
pub mod record;
pub mod ref_store;
pub mod remote;
pub mod remote_config;
pub mod resolve;
pub mod resolve_conflicts;
pub mod selector;
pub mod session;
pub mod topology;
pub mod validation;
pub mod workspace;

pub use author::*;

pub use session::{
    DRAFT_SESSION_VERSION, DraftSession, DraftSessionError, DraftSessionState, abort_draft_session,
    begin_draft_session, draft_session_dir, draft_session_path, has_draft_session,
    mark_draft_session_stale, read_draft_session, read_open_draft, write_draft_session_atomic,
};

pub use auth::{
    AuthorizationAction, AuthorizationAudience, AuthorizationError, AuthorizationGrant,
    AuthorizationPolicy, AuthorizationScope, AuthorizationVerifier,
};
pub use change::{
    AccountArtifactInput, AdoptOntologyVersionInput, ChangeContext, ChangeError, CommitOutcome,
    CreateElementInput, DeprecateElementInput, LinkElementInput, OntologyUpgrade,
    PersistedAccountChange, PersistedChange, PersistedDeprecateChange, PersistedLinkChange,
    PersistedSupersedeChange, PersistedUnlinkChange, PersistedUpdateChange, PreconditionError,
    PreparedAccountChangeRevision, PreparedChangeRevision, PreparedDeprecateChangeRevision,
    PreparedElementAccounted, PreparedElementCreation, PreparedElementDeprecation,
    PreparedElementLinked, PreparedElementSuperseded, PreparedElementUnlinked,
    PreparedElementUpdate, PreparedLinkChangeRevision, PreparedSupersedeChangeRevision,
    PreparedUnlinkChangeRevision, PreparedUpdateChangeRevision, PublishedAccountChange,
    PublishedChange, PublishedDeprecateChange, PublishedLinkChange, PublishedSupersedeChange,
    PublishedUnlinkChange, PublishedUpdateChange, StagedOperationInput, SupersedeElementInput,
    UnlinkElementInput, UpdateElementInput, ValidatedElementAccounted, ValidatedElementCreation,
    ValidatedElementDeprecation, ValidatedElementLinked, ValidatedElementSuperseded,
    ValidatedElementUnlinked, ValidatedElementUpdate, WorkflowReferenceResolution,
    account_artifact, apply_account_artifact, apply_create_element, apply_deprecate_element,
    apply_link_element, apply_supersede_element, apply_unlink_element, apply_update_element,
    commit_draft_session, commit_session_direct, persist_prepared_account_change,
    persist_prepared_change, persist_prepared_deprecate_change, persist_prepared_link_change,
    persist_prepared_supersede_change, persist_prepared_unlink_change,
    persist_prepared_update_change, prepare_account_change_revision, prepare_change,
    prepare_change_revision, prepare_deprecate_change_revision, prepare_link_change_revision,
    prepare_supersede_change_revision, prepare_unlink_change_revision,
    prepare_update_change_revision, publish_persisted_account_change, publish_persisted_change,
    publish_persisted_deprecate_change, publish_persisted_link_change,
    publish_persisted_supersede_change, publish_persisted_unlink_change,
    publish_persisted_update_change, publish_single_operation, stage_operation_into_session,
    upgrade_core_ontology, validate_account_artifact_invariants,
    validate_account_artifact_ontology, validate_create_element_invariants,
    validate_create_element_ontology, validate_deprecate_element_invariants,
    validate_deprecate_element_ontology, validate_link_element_invariants,
    validate_link_element_ontology, validate_supersede_element_invariants,
    validate_supersede_element_ontology, validate_unlink_element_invariants,
    validate_update_element_invariants, validate_update_element_ontology,
};
pub use git_http::GitHttpGateway;
pub use http::{HttpSemanticTransport, HubHttpService};
pub use hub::TrustedHubSemanticTransport;
pub use open::{Repository, open_repository};
pub use query::{
    ArtifactAccountability, ArtifactAccountabilityReport, ArtifactAccountabilitySummary,
    ArtifactBaseline, ArtifactFilter, CandidateEffectSummary, DraftSessionView, ElementTypeSummary,
    ElementTypeView, ElementView, HistoryEntry, ImpactPath, ImpactResult, ImpactStep,
    ImpactedElement, ListFilter, OntologySummary, OntologyTypeView, QueryError,
    RelationshipCapability, RelationshipNeighborhood, RelationshipTypeSummary,
    RelationshipTypeView, RelationshipView, StagedOperationDetail, TracePath, TraceResult,
    TraceStep, TraceTreeEdge, TraceTreeNode, TraversalDirection, active_ontology,
    analyze_artifact_accountability, analyze_artifact_accountability_filtered, analyze_impact,
    history, history_entry_touches_element, impact_propagation_direction, inspect_draft_session,
    inspect_ontology, list_elements, origin_traversal_direction, show_element, show_ontology_type,
    trace_origin,
};
pub use remote::{
    FetchOutcome, ReferenceUpdateFailure, RemoteCoordinator, RemoteError, RemoteReferences,
    RemoteTransportError, SemanticTransport, WorkspaceTransport,
};
pub use resolve::{ResolveError, resolve_element_id, resolve_relationship_id};
pub use validation::invariant::InvariantError;
pub mod validation_repository {
    pub use crate::repository::validation::repository::*;
}
pub use validation::ontology::{OntologyError, validate_element_type, validate_relationship};
pub use validation::repository::{
    CategoryCoverageSummary, ConstraintVerificationDetail, UncoveredElementDetail,
    UnverifiedConstraint, ValidationEvidenceInfo, ValidationReport, ValidationViolation,
    ValidationViolationKind, validate_repository, validate_repository_state,
};
pub mod transition;
pub use transition::{TransitionError, transition_workspace_to_revision};
