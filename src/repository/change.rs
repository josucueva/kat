//! The Change Engine: authoritative, controlled mutation of semantic state
//! (see `docs/prototype-design.md`, "Change Application Flow", and
//! `docs/architecture.md`, "Change Engine").
//!
//! The engine is the only path through which new authoritative semantic
//! states are produced. It composes, in order:
//!
//! ```text
//! prepare    (resolve accepted, load base state + ontology)
//!     ↓
//! apply      (build operations, check preconditions, apply to a candidate)
//!     ↓
//! validate   (ontology conformance + invariants — semantic validity)
//!     ↓
//! materialize (encode + persist V1, S1, C1 — immutable objects)
//!     ↓
//! publish    (compare-and-swap on refs/accepted)
//! ```
//!
//! Phase 0 established the separation of the three validation layers:
//! **encoding validity** (`encoding`), **repository integrity** (`open`),
//! and **semantic validity** (`repository::validation` + preconditions here).
//! This module is the orchestration boundary; it must not own ontology or
//! invariant semantics (those live in `repository::validation`).
//!
//! Step 1.1 is the smallest first piece: **prepare only**. It resolves the
//! accepted repository state and loads the base SemanticState and its
//! OntologyVersion into a reusable [`ChangeContext`]. It performs **no**
//! mutation, no persistence, and no publication.

use std::cmp::Ordering;

use crate::domain::change::ChangeRevision;
use crate::domain::element::{KnowledgeElementVersion, Lifecycle};
use crate::domain::identity::{ChangeId, ElementId, ObjectId, OntologyId, RelationshipId};
use crate::domain::ontology::OntologyVersion;
use crate::domain::operation::Operation;
use crate::domain::property::PropertyValue;
use crate::domain::relationship::RelationshipVersion;
use crate::domain::state::{ElementStateEntry, RelationshipStateEntry, SemanticState};
use crate::encoding::cbor::cmp_encoded_text;
use crate::encoding::decode::DecodingError;
use crate::encoding::decode_canonical;
use crate::encoding::object::{CanonicalObject, CanonicalPayload, ObjectKind};
use crate::encoding::validate::CanonicalStructureError;
use crate::encoding::{canonical_bytes, canonical_object_id};
use crate::repository::object_store::{ObjectStore, ObjectStoreError};
use crate::repository::open::Repository;
use crate::repository::ref_store::{AcceptedRef, RefStoreError};
use crate::repository::validation::invariant::{
    InvariantError, validate_create_element_invariants as validate_candidate_invariants,
    validate_supersede_element_invariants as validate_supersede_candidate_invariants,
    validate_update_element_invariants as validate_update_candidate_invariants,
};
use crate::repository::validation::ontology::{
    OntologyError, validate_element_type, validate_relationship,
};

/// A failing operation-level precondition (operation *application* condition,
/// near the Change Engine rather than in `repository::validation`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreconditionError {
    /// The ElementId already appears in the base state. In v0.1 a state maps
    /// one semantic ID to its current version, so a present ID — active,
    /// deprecated, or superseded — cannot be created; reuse/resurrection is an
    /// explicit operation's concern, not `CreateElement`'s.
    ElementAlreadyExists(ElementId),
    /// The ElementId is not present in the base state (an update targets an
    /// existing element).
    ElementNotFound(ElementId),
    /// The base state maps the element to a different version than the
    /// operation's `expected_version` (element-level optimistic concurrency).
    VersionMismatch {
        /// Stable identity of the element being updated.
        element_id: ElementId,
        /// The version the operation was prepared against (`expected_version`).
        expected: ObjectId,
        /// The version the base state actually maps the element to.
        actual: ObjectId,
    },
    /// The element's current version is not `Active`; update does not perform
    /// lifecycle transitions (deprecation/supersession are explicit operations).
    ElementNotActive(ElementId),
    /// The update patch contains no properties to change.
    EmptyUpdate,
    /// The update patch produces a content-identical version
    /// (`Vn+1` ObjectId == `Vn`); the change would not evolve the state.
    NoEffectiveChange,
    /// The RelationshipId already appears in the base state.
    RelationshipAlreadyExists(RelationshipId),
    /// A relationship of the same type between the same source and target elements already exists in the base state.
    DuplicateRelationshipTriple {
        relationship_type: String,
        source_element_id: ElementId,
        target_element_id: ElementId,
    },
    /// The relationship ID is not mapped in the base state.
    RelationshipNotFound(RelationshipId),
    /// The relationship version in the base state does not match the expected version.
    RelationshipVersionMismatch {
        relationship_id: RelationshipId,
        expected: ObjectId,
        actual: ObjectId,
    },
    /// No active draft session was found.
    DraftNotFound,
    /// The artifact locator is not a valid repository-relative path.
    InvalidLocator(String),
    /// Attempted to commit a draft change transaction with no staged operations.
    EmptyDraftCommit,
    /// The loaded relationship object's ID does not match the requested relationship ID.
    RelationshipIdentityMismatch {
        relationship_id: RelationshipId,
        version_relationship_id: RelationshipId,
    },
    /// Element is not an artifact element type ('kat.core/artifact').
    NotAnArtifact(ElementId),
    /// Artifact has no active direct accountability relationships ('represents', 'derived-from').
    NoAccountabilityRelationships(ElementId),
    /// `AdoptOntologyVersion` expected a different ontology version than the base state has.
    OntologyVersionMismatch {
        expected: ObjectId,
        actual: ObjectId,
    },
    /// The adopted ontology version belongs to a different ontology identity.
    OntologyIdentityMismatch {
        expected: OntologyId,
        actual: OntologyId,
    },
    /// The adopted ontology version is the one the base state already uses.
    OntologyVersionUnchanged,
    /// `AdoptOntologyVersion` must be the only operation in its change.
    OntologyAdoptionNotSole,
    /// The existing state does not conform to the adopted ontology version.
    OntologyAdoptionNonConforming {
        /// The first offending element or relationship.
        subject: String,
        cause: Box<OntologyError>,
    },
}

/// Error produced by the Change Engine.
///
/// Only variants reachable by the engine are defined; further variants
/// (ontology, invariants) are added when the respective steps require them.
#[derive(Debug)]
pub enum ChangeError {
    /// An object store failure while loading a referenced object.
    ObjectStore(ObjectStoreError),
    /// A referenced object failed strict canonical decoding.
    Decoding(DecodingError),
    /// A canonical object failed to encode (fail-closed).
    Encoding(CanonicalStructureError),
    /// A referenced object has a different canonical kind than expected.
    UnexpectedObjectKind {
        /// The canonical kind the repository structure required.
        expected: ObjectKind,
        /// The canonical kind the stored object actually has.
        actual: ObjectKind,
    },
    /// The ObjectStore returned a different ObjectId than the identity derived
    /// during preparation. This is an integrity/programming failure and must
    /// not be silently accepted.
    PersistenceIdentityMismatch {
        /// The canonical kind that was persisted.
        kind: ObjectKind,
        /// The identity derived at preparation time.
        expected: ObjectId,
        /// The identity the ObjectStore content-addressed from the bytes.
        actual: ObjectId,
    },
    /// An operation-level precondition was not satisfied.
    Precondition(PreconditionError),
    /// The candidate violates ontology conformance.
    Ontology(OntologyError),
    /// The candidate violates a semantic repository invariant.
    Invariant(InvariantError),
    /// The candidate state failed whole-repository validation; carries the violations.
    Validation(Vec<crate::repository::validation::repository::ValidationViolation>),
    /// The application input contained a duplicate canonical property key.
    DuplicatePropertyKey(String),
    /// Multi-operation batch staging failed at index k.
    BatchStagingFailed {
        /// Failing operation index (0-indexed).
        index: usize,
        /// Description of the error.
        cause: String,
    },
    /// The accepted repository head changed since this change was prepared
    /// (compare-and-swap conflict). The change's immutable objects remain
    /// stored but unreferenced; prepare against the new head and retry.
    Conflict,
    /// A ref store failure during publication, other than a CAS conflict.
    RefStore(RefStoreError),
    /// A query or validation scan error.
    Query(crate::repository::query::QueryError),
    /// The prepared change is internally inconsistent at the publication
    /// boundary: its `ChangeRevision.result_state` does not match the prepared
    /// `state_id`. Construction (1.5) and persistence (1.6) guarantee these
    /// agree, so a violation here is an integrity/programming failure and the
    /// repository must not make such a Change authoritative.
    PublicationStateMismatch {
        /// The prepared candidate SemanticState ObjectId (`state_id`).
        expected: ObjectId,
        /// The ObjectId the ChangeRevision claims as its result state.
        actual: ObjectId,
    },
}

/// The resolved context a change is prepared against: the accepted head, the
/// selected base SemanticState, and the OntologyVersion interpreting it.
///
/// Carrying the loaded base state and ontology avoids re-reading and
/// re-decoding them for each operation in the change.
use crate::domain::operation::RelationshipReconciliation;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeContext {
    /// The accepted repository head this change is based on. This is also the
    /// `expected` value later passed to the CAS publication step.
    pub accepted: AcceptedRef,
    /// ObjectId of the base SemanticState the change applies to.
    pub base_state_id: ObjectId,
    /// The decoded base SemanticState.
    pub base_state: SemanticState,
    /// The OntologyVersion that interprets the base state.
    pub ontology: OntologyVersion,
    /// Staged element versions from active draft transaction (if any).
    pub staged_element_versions: Vec<KnowledgeElementVersion>,
    /// Staged relationship versions from active draft transaction (if any).
    pub staged_relationship_versions: Vec<RelationshipVersion>,
}

/// Resolves the accepted repository head and loads the base SemanticState and
/// its OntologyVersion into a [`ChangeContext`].
///
/// `prepare_only: no mutation, no persistence, no publication.` The accepted
/// ref and object store are left exactly as they were.
pub fn prepare_change(repository: &Repository) -> Result<ChangeContext, ChangeError> {
    let accepted = repository.accepted.clone();
    let base_state_id = accepted.state;

    let base_state = match load_typed(
        repository.object_store(),
        base_state_id,
        ObjectKind::SemanticState,
    )?
    .payload
    {
        crate::encoding::object::CanonicalPayload::SemanticState(state) => state,
        _ => unreachable!("kind verified by load_typed"),
    };

    let ontology = match load_typed(
        repository.object_store(),
        base_state.ontology_version,
        ObjectKind::OntologyVersion,
    )?
    .payload
    {
        crate::encoding::object::CanonicalPayload::OntologyVersion(ontology) => ontology,
        _ => unreachable!("kind verified by load_typed"),
    };

    Ok(ChangeContext {
        accepted,
        base_state_id,
        base_state,
        ontology,
        staged_element_versions: Vec::new(),
        staged_relationship_versions: Vec::new(),
    })
}

fn load_element_version_context(
    context: &ChangeContext,
    store: &ObjectStore,
    version_id: ObjectId,
) -> Result<KnowledgeElementVersion, ChangeError> {
    for ev in &context.staged_element_versions {
        let obj = CanonicalObject {
            payload: CanonicalPayload::KnowledgeElementVersion(ev.clone()),
        };
        if crate::encoding::hash::canonical_object_id(&obj).ok() == Some(version_id) {
            return Ok(ev.clone());
        }
    }

    match load_typed(store, version_id, ObjectKind::KnowledgeElementVersion)?.payload {
        CanonicalPayload::KnowledgeElementVersion(ev) => Ok(ev),
        _ => unreachable!("kind verified by load_typed"),
    }
}

fn load_relationship_version_context(
    context: &ChangeContext,
    store: &ObjectStore,
    version_id: ObjectId,
) -> Result<RelationshipVersion, ChangeError> {
    for rv in &context.staged_relationship_versions {
        let obj = CanonicalObject {
            payload: CanonicalPayload::RelationshipVersion(rv.clone()),
        };
        if crate::encoding::hash::canonical_object_id(&obj).ok() == Some(version_id) {
            return Ok(rv.clone());
        }
    }

    match load_typed(store, version_id, ObjectKind::RelationshipVersion)?.payload {
        CanonicalPayload::RelationshipVersion(rv) => Ok(rv),
        _ => unreachable!("kind verified by load_typed"),
    }
}

/// Loads `id` from the store (hash verified by `ObjectStore::get`), decodes
/// it canonically, and requires exactly `expected` kind.
fn load_typed(
    store: &ObjectStore,
    id: ObjectId,
    expected: ObjectKind,
) -> Result<CanonicalObject, ChangeError> {
    let bytes = store.get(id)?;
    let object = decode_canonical(&bytes)?;
    let actual = object.object_kind();
    if actual != expected {
        return Err(ChangeError::UnexpectedObjectKind { expected, actual });
    }
    Ok(object)
}

/// Application-level input for a `CreateElement` operation.
///
/// This is the user/application representation, not yet a canonical object.
/// The engine establishes the canonical representation (property ordering) and
/// consumes it; the caller supplies the stable [`ElementId`], so the engine
/// stays deterministic and the CLI/application layer decides when to generate
/// identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateElementInput {
    /// Stable identity of the new element.
    pub element_id: ElementId,
    /// Ontology element type identifier (e.g. `kat.core/requirement`).
    pub type_id: String,
    /// Semantic properties as an unordered application key/value list.
    /// Keys are normalized into canonical order; duplicates are rejected.
    pub properties: Vec<(String, PropertyValue)>,
}

/// A logically-prepared element creation: the new Active knowledge element
/// version, its content identity, and the candidate SemanticState it maps to.
///
/// Distinct from a full [`ChangeRevision`](crate::domain::change::ChangeRevision):
/// nothing here is persisted and no accepted ref is published. `S1` exists
/// only because `V1`'s ObjectId could be derived from its canonical bytes
/// (hashing is not persistence).
#[derive(Debug)]
pub struct PreparedElementCreation {
    /// The change context the element was created against (unchanged).
    pub context: ChangeContext,
    /// The constructed Active `KnowledgeElementVersion`.
    pub element: KnowledgeElementVersion,
    /// The content identity of `element` (SHA-256 of its canonical bytes).
    pub element_version_id: ObjectId,
    /// The candidate SemanticState: base plus `element_id -> element_version_id`
    /// inserted at the canonical position.
    pub candidate_state: SemanticState,
}

/// Applies a single `CreateElement` to `context`, producing a candidate only.
///
/// Step 1.2 is confined to **operation application**: it checks the
/// `ElementId`-uniqueness precondition, builds the new Active
/// `KnowledgeElementVersion` (normalizing property-key order and rejecting
/// duplicates), derives its content identity, and inserts it into a candidate
/// SemanticState at the canonical position.
///
/// It deliberately does **not** perform ontology conformance (1.3) or
/// invariant validation (1.4), and it never persists or publishes.
pub fn apply_create_element(
    context: ChangeContext,
    input: CreateElementInput,
) -> Result<PreparedElementCreation, ChangeError> {
    // Precondition: the ElementId must not already be present in the base
    // state (present at all — active, deprecated, or superseded — is rejected).
    let base_state = &context.base_state;
    if base_state
        .elements
        .iter()
        .any(|e| e.element_id == input.element_id)
    {
        return Err(ChangeError::Precondition(
            PreconditionError::ElementAlreadyExists(input.element_id),
        ));
    }

    // Normalize property keys into canonical order; reject duplicates.
    // Application input may be unordered; the constructed version is canonical.
    let properties = normalize_properties(input.properties)?;

    let element = KnowledgeElementVersion {
        element_id: input.element_id,
        type_id: input.type_id,
        lifecycle: Lifecycle::Active,
        properties,
    };

    // Derive V1's content identity (encode + SHA-256). No persistence occurs.
    let element_version_id = canonical_object_id(&CanonicalObject {
        payload: CanonicalPayload::KnowledgeElementVersion(element.clone()),
    })?;

    // Insert `element_id -> element_version_id` at the canonical position.
    let entry = ElementStateEntry {
        element_id: element.element_id,
        version: element_version_id,
    };
    let mut elements = base_state.elements.clone();
    let insertion_point = match elements.binary_search_by(|e| e.element_id.cmp(&entry.element_id)) {
        // The precondition above guarantees the id is not already present; an
        // `Ok(_)` position is therefore unreachable. Using an `Err` step is
        // the deterministic canonical insertion point.
        Ok(_) => unreachable!("element_id uniqueness precondition checked"),
        Err(pos) => pos,
    };
    elements.insert(insertion_point, entry);

    let candidate_state = SemanticState {
        ontology_version: base_state.ontology_version,
        elements,
        relationships: base_state.relationships.clone(),
    };

    Ok(PreparedElementCreation {
        context,
        element,
        element_version_id,
        candidate_state,
    })
}

/// Application-level input for an `UpdateElement` operation.
///
/// The user/application representation, not yet a canonical object. The patch
/// is the **subset of properties to change** (`operations.md`: "Properties to
/// change"); the engine merges it onto the element's current full property set
/// to construct the immutable `Vn+1`.
///
/// `expected_version` is an explicit input with element-level optimistic
/// concurrency semantics: the engine requires the base state to still map
/// `element_id` to exactly `expected_version` before applying. This is distinct
/// from (and complements) the publication CAS, which protects the
/// repository-level base state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateElementInput {
    /// Stable identity of the element being updated.
    pub element_id: ElementId,
    /// The version the caller observed/expects to be current (`Vn`); the engine
    /// rejects the update if the base state maps the element elsewhere.
    pub expected_version: ObjectId,
    /// The properties to change, as an unordered application key/value list.
    /// Keys are normalized into canonical order; duplicates are rejected;
    /// unspecified properties are preserved.
    pub properties: Vec<(String, PropertyValue)>,
}

/// A logically-prepared element update: the previous version, the new Active
/// knowledge element version, its content identity, and the candidate
/// SemanticState it maps to.
///
/// Distinct from a full [`ChangeRevision`](crate::domain::change::ChangeRevision):
/// nothing here is persisted and no accepted ref is published. `Sn+1` exists
/// only because `Vn+1`'s ObjectId could be derived from its canonical bytes
/// (hashing is not persistence). The prepared value carries the decoded
/// previous version so step 2.3 can verify identity/type/lifecycle preservation
/// and the single-state-delta invariant without reloading anything.
#[derive(Debug)]
pub struct PreparedElementUpdate {
    /// The change context the update was applied against (unchanged).
    pub context: ChangeContext,
    /// The decoded current version `Vn` (base state's mapping for `E`).
    pub previous_element: KnowledgeElementVersion,
    /// ObjectId of the current version `Vn`.
    pub previous_version_id: ObjectId,
    /// The `expected_version` supplied to the operation (element-level
    /// optimistic concurrency); the invariant layer verifies it equals the base
    /// mapping for `E`.
    pub expected_version: ObjectId,
    /// The constructed Active `KnowledgeElementVersion` `Vn+1` (identity, type,
    /// and lifecycle preserved; patch merged onto the current properties).
    pub element: KnowledgeElementVersion,
    /// The content identity of `element` (SHA-256 of its canonical bytes).
    pub element_version_id: ObjectId,
    /// The candidate SemanticState: base with exactly `E -> Vn` replaced by
    /// `E -> Vn+1` (nothing else changed).
    pub candidate_state: SemanticState,
}

/// Applies a single `UpdateElement` to `context`, producing a candidate only.
///
/// Step 2.1 is confined to **operation application**: preconditions, loading
/// the current version `Vn`, merging the property patch, constructing `Vn+1`,
/// deriving its content identity, and building the candidate SemanticState. It
/// deliberately does **not** perform ontology conformance (2.2) or invariant
/// validation (2.3), and it never persists or publishes.
///
/// Preconditions (in order):
///
/// ```text
/// element exists in base state
/// current version == expected_version
/// current version decodes as KnowledgeElementVersion
/// current lifecycle == Active
/// patch is not empty
/// ```
///
/// The patch is merged onto the current full property set (unspecified
/// properties preserved), the result is canonicalized, `Vn+1` is built, and a
/// `NoEffectiveChange` is rejected when `Vn+1`'s ObjectId equals `Vn`.
///
/// Requires `repository` to load and decode the current version `Vn` from the
/// ObjectStore (the context carries only its ObjectId).
pub fn apply_update_element(
    repository: &Repository,
    context: ChangeContext,
    input: UpdateElementInput,
) -> Result<PreparedElementUpdate, ChangeError> {
    let base_state = &context.base_state;

    // Precondition: the element must exist in the base state.
    let entry = base_state
        .elements
        .iter()
        .find(|e| e.element_id == input.element_id)
        .ok_or(ChangeError::Precondition(
            PreconditionError::ElementNotFound(input.element_id),
        ))?;

    // Precondition: current version == expected_version (element-level
    // optimistic concurrency).
    let previous_version_id = entry.version;
    if previous_version_id != input.expected_version {
        return Err(ChangeError::Precondition(
            PreconditionError::VersionMismatch {
                element_id: input.element_id,
                expected: input.expected_version,
                actual: previous_version_id,
            },
        ));
    }

    let previous_element =
        load_element_version_context(&context, repository.object_store(), previous_version_id)?;

    // Precondition: the current lifecycle is Active.
    if previous_element.lifecycle != Lifecycle::Active {
        return Err(ChangeError::Precondition(
            PreconditionError::ElementNotActive(input.element_id),
        ));
    }

    // Precondition: the patch is not empty.
    if input.properties.is_empty() {
        return Err(ChangeError::Precondition(PreconditionError::EmptyUpdate));
    }

    // Merge the patch onto the current full property set (preserving
    // unspecified properties), canonicalizing the result. Duplicate patch keys
    // are rejected inside the merge.
    let properties = merge_property_patch(&previous_element.properties, input.properties)?;

    // Construct Vn+1: identity, type, and lifecycle are preserved (the current
    // version is Active by precondition).
    let element = KnowledgeElementVersion {
        element_id: input.element_id,
        type_id: previous_element.type_id.clone(),
        lifecycle: Lifecycle::Active,
        properties,
    };

    // Derive Vn+1's content identity (encode + SHA-256). No persistence occurs.
    let element_version_id = canonical_object_id(&CanonicalObject {
        payload: CanonicalPayload::KnowledgeElementVersion(element.clone()),
    })?;

    // Reject a no-op: if Vn+1 is content-identical to Vn, nothing changed.
    if element_version_id == previous_version_id {
        return Err(ChangeError::Precondition(
            PreconditionError::NoEffectiveChange,
        ));
    }

    // Candidate state: replace exactly `E -> Vn` with `E -> Vn+1`, nothing else.
    let mut elements = base_state.elements.clone();
    let index = elements
        .iter()
        .position(|e| e.element_id == input.element_id)
        .expect("element presence precondition checked above");
    elements[index].version = element_version_id;

    let candidate_state = SemanticState {
        ontology_version: base_state.ontology_version,
        elements,
        relationships: base_state.relationships.clone(),
    };

    Ok(PreparedElementUpdate {
        context,
        previous_element,
        previous_version_id,
        expected_version: input.expected_version,
        element,
        element_version_id,
        candidate_state,
    })
}

/// Application-level input for a `DeprecateElement` operation (step 3.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeprecateElementInput {
    /// Stable identity of the element to deprecate.
    pub element_id: ElementId,
    /// Expected current version ObjectId (`Vn`) for element-level optimistic
    /// concurrency.
    pub expected_version: ObjectId,
}

/// A logically-prepared `DeprecateElement` operation: the operation has been
/// applied to `context` to construct a candidate `KnowledgeElementVersion`
/// `Vn+1` with `lifecycle: Deprecated` and a candidate `SemanticState`, but
/// no validation (3.2/3.3), revision (3.4), persistence (3.5), or publication
/// (3.6) has occurred yet.
#[derive(Debug)]
pub struct PreparedElementDeprecation {
    /// The change context the deprecation was prepared against.
    pub context: ChangeContext,
    /// The previous version `Vn` loaded from the base state.
    pub previous_element: KnowledgeElementVersion,
    /// Content identity of `previous_element` (`Vn`).
    pub previous_version_id: ObjectId,
    /// Expected current version ObjectId (`Vn`) supplied by caller.
    pub expected_version: ObjectId,
    /// The newly-constructed version `Vn+1` (`lifecycle: Deprecated`).
    pub element: KnowledgeElementVersion,
    /// Content identity of `element` (`Vn+1`).
    pub element_version_id: ObjectId,
    /// Candidate `SemanticState`: base with `E -> Vn` replaced by `E -> Vn+1`.
    pub candidate_state: SemanticState,
}

/// Applies a single `DeprecateElement` to `context`, producing a candidate only.
///
/// Preconditions (in order):
/// ```text
/// element exists in base state
/// current version == expected_version
/// current version decodes as KnowledgeElementVersion
/// current lifecycle == Active
/// ```
///
/// Constructs `Vn+1` preserving identity, type, and properties with `lifecycle: Deprecated`.
pub fn apply_deprecate_element(
    repository: &Repository,
    context: ChangeContext,
    input: DeprecateElementInput,
) -> Result<PreparedElementDeprecation, ChangeError> {
    let base_state = &context.base_state;

    // Precondition: the element must exist in the base state.
    let entry = base_state
        .elements
        .iter()
        .find(|e| e.element_id == input.element_id)
        .ok_or(ChangeError::Precondition(
            PreconditionError::ElementNotFound(input.element_id),
        ))?;

    // Precondition: current version == expected_version.
    let previous_version_id = entry.version;
    if previous_version_id != input.expected_version {
        return Err(ChangeError::Precondition(
            PreconditionError::VersionMismatch {
                element_id: input.element_id,
                expected: input.expected_version,
                actual: previous_version_id,
            },
        ));
    }

    let previous_element =
        load_element_version_context(&context, repository.object_store(), previous_version_id)?;

    // Precondition: current lifecycle must be Active.
    if previous_element.lifecycle != Lifecycle::Active {
        return Err(ChangeError::Precondition(
            PreconditionError::ElementNotActive(input.element_id),
        ));
    }

    // Construct Vn+1: identity, type, and properties are preserved; lifecycle = Deprecated.
    let element = KnowledgeElementVersion {
        element_id: input.element_id,
        type_id: previous_element.type_id.clone(),
        lifecycle: Lifecycle::Deprecated,
        properties: previous_element.properties.clone(),
    };

    // Derive Vn+1's content identity. No persistence occurs.
    let element_version_id = canonical_object_id(&CanonicalObject {
        payload: CanonicalPayload::KnowledgeElementVersion(element.clone()),
    })?;

    // Candidate state: replace E -> Vn with E -> Vn+1.
    let mut elements = base_state.elements.clone();
    let index = elements
        .iter()
        .position(|e| e.element_id == input.element_id)
        .expect("element presence precondition checked above");
    elements[index].version = element_version_id;

    let candidate_state = SemanticState {
        ontology_version: base_state.ontology_version,
        elements,
        relationships: base_state.relationships.clone(),
    };

    Ok(PreparedElementDeprecation {
        context,
        previous_element,
        previous_version_id,
        expected_version: input.expected_version,
        element,
        element_version_id,
        candidate_state,
    })
}

/// Application-level input for a `SupersedeElement` operation (step 4.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupersedeElementInput {
    /// Stable identity of the existing element to supersede.
    pub existing_element_id: ElementId,
    /// Expected current version ObjectId (`Vn`) of `existing_element_id` for
    /// element-level optimistic concurrency.
    pub expected_existing_version: ObjectId,
    /// Stable identity of the new replacement element.
    pub replacement_element_id: ElementId,
    /// Ontology type identifier for the new replacement element.
    pub replacement_type_id: String,
    /// Initial properties for the new replacement element.
    pub replacement_properties: Vec<(String, PropertyValue)>,
    /// Stable identity of the superseding relationship.
    pub relationship_id: RelationshipId,
}

/// A logically-prepared `SupersedeElement` operation: candidate versions
/// for superseded element (`V1'`, `lifecycle: Superseded`), replacement element
/// (`V2`, `lifecycle: Active`), relationship (`R1Version`), and candidate `SemanticState`.
#[derive(Debug)]
pub struct PreparedElementSuperseded {
    /// The change context the operation was prepared against.
    pub context: ChangeContext,
    /// The superseded element's ID (`E1`).
    pub existing_element_id: ElementId,
    /// The previous version `V1` loaded from the base state.
    pub previous_existing_element: KnowledgeElementVersion,
    /// The previous version ID of `E1` (`V1`).
    pub previous_existing_version_id: ObjectId,
    /// Expected version ID of `E1` (`V1`).
    pub expected_existing_version: ObjectId,
    /// The new version of `E1` (`V1'`, `lifecycle: Superseded`).
    pub existing_element: KnowledgeElementVersion,
    /// Content identity of `existing_element` (`V1'`).
    pub new_existing_version_id: ObjectId,
    /// The replacement element's ID (`E2`).
    pub replacement_element_id: ElementId,
    /// The new replacement element version (`V2`, `lifecycle: Active`).
    pub replacement_element: KnowledgeElementVersion,
    /// Content identity of `replacement_element` (`V2`).
    pub replacement_version_id: ObjectId,
    /// The relationship's ID (`R1`).
    pub relationship_id: RelationshipId,
    /// The new relationship version (`R1Version`).
    pub relationship: RelationshipVersion,
    /// Content identity of `relationship` (`R1Version ID`).
    pub relationship_version_id: ObjectId,
    /// Candidate `SemanticState` containing `E1 -> V1'`, `E2 -> V2`, `R1 -> R1Version`.
    pub candidate_state: SemanticState,
}

/// Applies a single `SupersedeElement` to `context`, producing a candidate only.
///
/// Preconditions (in order):
/// ```text
/// existing element E1 exists in base state
/// current version of E1 == expected_existing_version
/// replacement element E2 does NOT exist in base state
/// relationship R1 does NOT exist in base state
/// current version of E1 decodes as KnowledgeElementVersion
/// current lifecycle of E1 == Active
/// ```
///
/// Constructs:
/// - `V1'`: `E1` with `lifecycle: Superseded` (identity, type, properties preserved).
/// - `V2`: `E2` with `lifecycle: Active`, canonicalized replacement properties.
/// - `R1Version`: `source: E2`, `type: "kat.core/supersedes"`, `target: E1`.
/// - Candidate `SemanticState`: replaces `E1 -> V1` with `E1 -> V1'`, inserts `E2 -> V2`, inserts `R1 -> R1Version`.
pub fn apply_supersede_element(
    repository: &Repository,
    context: ChangeContext,
    input: SupersedeElementInput,
) -> Result<PreparedElementSuperseded, ChangeError> {
    let base_state = &context.base_state;

    // 1. Precondition: existing element E1 must exist in the base state.
    let entry = base_state
        .elements
        .iter()
        .find(|e| e.element_id == input.existing_element_id)
        .ok_or(ChangeError::Precondition(
            PreconditionError::ElementNotFound(input.existing_element_id),
        ))?;

    // 2. Precondition: current version of E1 == expected_existing_version.
    let previous_existing_version_id = entry.version;
    if previous_existing_version_id != input.expected_existing_version {
        return Err(ChangeError::Precondition(
            PreconditionError::VersionMismatch {
                element_id: input.existing_element_id,
                expected: input.expected_existing_version,
                actual: previous_existing_version_id,
            },
        ));
    }

    // 3. Precondition: replacement element E2 must NOT exist in the base state.
    if base_state
        .elements
        .iter()
        .any(|e| e.element_id == input.replacement_element_id)
    {
        return Err(ChangeError::Precondition(
            PreconditionError::ElementAlreadyExists(input.replacement_element_id),
        ));
    }

    // 4. Precondition: relationship R1 must NOT exist in the base state.
    if base_state
        .relationships
        .iter()
        .any(|r| r.relationship_id == input.relationship_id)
    {
        return Err(ChangeError::Precondition(
            PreconditionError::RelationshipAlreadyExists(input.relationship_id),
        ));
    }

    // 5. Precondition: load and decode E1's current version V1.
    let previous_existing_element = load_element_version_context(
        &context,
        repository.object_store(),
        previous_existing_version_id,
    )?;

    // 6. Precondition: E1's current lifecycle must be Active.
    if previous_existing_element.lifecycle != Lifecycle::Active {
        return Err(ChangeError::Precondition(
            PreconditionError::ElementNotActive(input.existing_element_id),
        ));
    }

    // Canonicalize replacement properties
    let replacement_properties = normalize_properties(input.replacement_properties)?;

    // Construct V1' (E1 with lifecycle: Superseded)
    let existing_element = KnowledgeElementVersion {
        element_id: input.existing_element_id,
        type_id: previous_existing_element.type_id.clone(),
        lifecycle: Lifecycle::Superseded,
        properties: previous_existing_element.properties.clone(),
    };
    let new_existing_version_id = canonical_object_id(&CanonicalObject {
        payload: CanonicalPayload::KnowledgeElementVersion(existing_element.clone()),
    })?;

    // Construct V2 (E2 with lifecycle: Active)
    let replacement_element = KnowledgeElementVersion {
        element_id: input.replacement_element_id,
        type_id: input.replacement_type_id,
        lifecycle: Lifecycle::Active,
        properties: replacement_properties,
    };
    let replacement_version_id = canonical_object_id(&CanonicalObject {
        payload: CanonicalPayload::KnowledgeElementVersion(replacement_element.clone()),
    })?;

    // Construct R1Version (source: E2, type: "kat.core/supersedes", target: E1)
    let relationship = RelationshipVersion {
        relationship_id: input.relationship_id,
        source_element_id: input.replacement_element_id,
        relationship_type: "kat.core/supersedes".to_string(),
        target_element_id: input.existing_element_id,
        properties: vec![],
    };
    let relationship_version_id = canonical_object_id(&CanonicalObject {
        payload: CanonicalPayload::RelationshipVersion(relationship.clone()),
    })?;

    // Construct candidate SemanticState:
    // - Replace E1 -> V1 with E1 -> V1'
    // - Insert E2 -> V2
    // - Insert R1 -> R1Version
    // Sort canonical elements & relationships.
    let mut elements = base_state.elements.clone();
    let index = elements
        .iter()
        .position(|e| e.element_id == input.existing_element_id)
        .expect("presence checked above");
    elements[index].version = new_existing_version_id;
    elements.push(ElementStateEntry {
        element_id: input.replacement_element_id,
        version: replacement_version_id,
    });
    elements.sort_by_key(|e| e.element_id);

    let mut relationships = base_state.relationships.clone();
    relationships.push(RelationshipStateEntry {
        relationship_id: input.relationship_id,
        version: relationship_version_id,
    });
    relationships.sort_by_key(|r| r.relationship_id);

    let candidate_state = SemanticState {
        ontology_version: base_state.ontology_version,
        elements,
        relationships,
    };

    Ok(PreparedElementSuperseded {
        context,
        existing_element_id: input.existing_element_id,
        previous_existing_element,
        previous_existing_version_id,
        expected_existing_version: input.expected_existing_version,
        existing_element,
        new_existing_version_id,
        replacement_element_id: input.replacement_element_id,
        replacement_element,
        replacement_version_id,
        relationship_id: input.relationship_id,
        relationship,
        relationship_version_id,
        candidate_state,
    })
}

/// Application-level input for a `Link` operation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinkElementInput {
    pub relationship_id: RelationshipId,
    pub relationship_type_id: String,
    pub source_element_id: ElementId,
    pub target_element_id: ElementId,
    pub properties: Vec<(String, PropertyValue)>,
}

/// Typestate guard proving a `LinkElementInput` was successfully validated
/// against base-state preconditions and candidate state constructed.
#[derive(Debug)]
pub struct PreparedElementLinked {
    pub context: ChangeContext,
    pub source_element: KnowledgeElementVersion,
    pub target_element: KnowledgeElementVersion,
    pub relationship_id: RelationshipId,
    pub relationship: RelationshipVersion,
    pub relationship_version_id: ObjectId,
    pub candidate_state: SemanticState,
    pub candidate_state_id: ObjectId,
}

/// Applies a single `Link` to `context`, producing a candidate state only.
///
/// Preconditions (in order):
/// 1. Source element `Es` exists in base state.
/// 2. Target element `Et` exists in base state.
/// 3. Source element `Es` current lifecycle == `Active`.
/// 4. Relationship `R1` does NOT exist in base state.
/// 5. Relationship triple `(type, source, target)` does NOT already exist in base state.
///
/// Constructs:
/// - `R1Version`: relationship `R1` linking `Es -> Et` with type `relationship_type_id`.
/// - Candidate `SemanticState`: inserts `R1 -> R1Version` at canonical sorted location.
pub fn apply_link_element(
    repository: &Repository,
    context: ChangeContext,
    input: LinkElementInput,
) -> Result<PreparedElementLinked, ChangeError> {
    let base_state = &context.base_state;

    // 1. Precondition: source element Es must exist in base state.
    let source_entry = base_state
        .elements
        .iter()
        .find(|e| e.element_id == input.source_element_id)
        .ok_or(ChangeError::Precondition(
            PreconditionError::ElementNotFound(input.source_element_id),
        ))?;

    // 2. Precondition: target element Et must exist in base state.
    let target_entry = base_state
        .elements
        .iter()
        .find(|e| e.element_id == input.target_element_id)
        .ok_or(ChangeError::Precondition(
            PreconditionError::ElementNotFound(input.target_element_id),
        ))?;

    // 3. Precondition: source element Es lifecycle must be Active.
    let source_element =
        load_element_version_context(&context, repository.object_store(), source_entry.version)?;

    if source_element.lifecycle != Lifecycle::Active {
        return Err(ChangeError::Precondition(
            PreconditionError::ElementNotActive(input.source_element_id),
        ));
    }

    // Load target element (target lifecycle may be Active, Deprecated, or Superseded).
    let target_element =
        load_element_version_context(&context, repository.object_store(), target_entry.version)?;

    // 4. Precondition: relationship R1 does NOT already exist in base state.
    if base_state
        .relationships
        .iter()
        .any(|r| r.relationship_id == input.relationship_id)
    {
        return Err(ChangeError::Precondition(
            PreconditionError::RelationshipAlreadyExists(input.relationship_id),
        ));
    }

    // 5. Precondition: semantic triple (type, source, target) does NOT already exist in base state.
    for rel_entry in &base_state.relationships {
        let rel_v = load_relationship_version_context(
            &context,
            repository.object_store(),
            rel_entry.version,
        )?;

        if rel_v.relationship_type == input.relationship_type_id
            && rel_v.source_element_id == input.source_element_id
            && rel_v.target_element_id == input.target_element_id
        {
            return Err(ChangeError::Precondition(
                PreconditionError::DuplicateRelationshipTriple {
                    relationship_type: input.relationship_type_id.clone(),
                    source_element_id: input.source_element_id,
                    target_element_id: input.target_element_id,
                },
            ));
        }
    }

    // Canonicalize properties
    let properties = normalize_properties(input.properties)?;

    // Construct RelationshipVersion
    let relationship = RelationshipVersion {
        relationship_id: input.relationship_id,
        source_element_id: input.source_element_id,
        relationship_type: input.relationship_type_id,
        target_element_id: input.target_element_id,
        properties,
    };

    let relationship_version_id = canonical_object_id(&CanonicalObject {
        payload: CanonicalPayload::RelationshipVersion(relationship.clone()),
    })?;

    // Candidate SemanticState: insert R1 -> R1Version at canonical sorted location.
    let entry = RelationshipStateEntry {
        relationship_id: input.relationship_id,
        version: relationship_version_id,
    };
    let mut relationships = base_state.relationships.clone();
    let pos =
        match relationships.binary_search_by(|r| r.relationship_id.cmp(&entry.relationship_id)) {
            Ok(_) => unreachable!("relationship_id uniqueness checked above"),
            Err(p) => p,
        };
    relationships.insert(pos, entry);

    let candidate_state = SemanticState {
        ontology_version: base_state.ontology_version,
        elements: base_state.elements.clone(),
        relationships,
    };

    let candidate_state_id = canonical_object_id(&CanonicalObject {
        payload: CanonicalPayload::SemanticState(candidate_state.clone()),
    })?;

    Ok(PreparedElementLinked {
        context,
        source_element,
        target_element,
        relationship_id: input.relationship_id,
        relationship,
        relationship_version_id,
        candidate_state,
        candidate_state_id,
    })
}

/// Input for unlinking an active relationship.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnlinkElementInput {
    /// The stable identity of the relationship to remove.
    pub relationship_id: RelationshipId,
    /// The expected version of the relationship in the base state.
    pub expected_version: ObjectId,
}

/// The result of successfully applying [`UnlinkElementInput`] to a [`ChangeContext`].
#[derive(Debug)]
pub struct PreparedElementUnlinked {
    /// The change context (base state, ontology, etc.).
    pub context: ChangeContext,
    /// The relationship ID being unlinked.
    pub relationship_id: RelationshipId,
    /// The expected relationship version ObjectId.
    pub expected_version: ObjectId,
    /// The resolved relationship version decoded from the repository.
    pub previous_relationship: RelationshipVersion,
    /// The resolved relationship version ObjectId in the base state.
    pub previous_relationship_version_id: ObjectId,
    /// The proposed candidate semantic state ($S_{n+1}$).
    pub candidate_state: SemanticState,
}

/// Applies Step 6.1 of the Change Application Flow: unlinks an active relationship from base state.
///
/// Preconditions enforced:
/// 1. Relationship `R1` exists in base state `relationships`.
/// 2. Base state's mapped version for `R1` matches `input.expected_version`.
/// 3. Loaded `R1V` from ObjectStore is a `RelationshipVersion` payload.
/// 4. `R1V.relationship_id` matches `input.relationship_id`.
///
/// Endpoint lifecycle is intentionally NOT checked (unlinking is permitted on Deprecated/Superseded endpoints).
pub fn apply_unlink_element(
    repository: &Repository,
    context: ChangeContext,
    input: UnlinkElementInput,
) -> Result<PreparedElementUnlinked, ChangeError> {
    // 1. Find R1 in base state relationships
    let base_rel_entry = context
        .base_state
        .relationships
        .iter()
        .find(|r| r.relationship_id == input.relationship_id)
        .ok_or(ChangeError::Precondition(
            PreconditionError::RelationshipNotFound(input.relationship_id),
        ))?;

    // 2. Require actual version == expected_version
    if base_rel_entry.version != input.expected_version {
        return Err(ChangeError::Precondition(
            PreconditionError::RelationshipVersionMismatch {
                relationship_id: input.relationship_id,
                expected: input.expected_version,
                actual: base_rel_entry.version,
            },
        ));
    }

    let previous_relationship_version_id = base_rel_entry.version;

    let previous_relationship = load_relationship_version_context(
        &context,
        repository.object_store(),
        previous_relationship_version_id,
    )?;

    // 4. Defensive check: previous_relationship.relationship_id == input.relationship_id
    if previous_relationship.relationship_id != input.relationship_id {
        return Err(ChangeError::Precondition(
            PreconditionError::RelationshipIdentityMismatch {
                relationship_id: input.relationship_id,
                version_relationship_id: previous_relationship.relationship_id,
            },
        ));
    }

    // 5. Candidate state: clone base state and remove R1 from relationships
    let mut candidate_state = context.base_state.clone();
    candidate_state
        .relationships
        .retain(|r| r.relationship_id != input.relationship_id);

    Ok(PreparedElementUnlinked {
        context,
        relationship_id: input.relationship_id,
        expected_version: input.expected_version,
        previous_relationship,
        previous_relationship_version_id,
        candidate_state,
    })
}

/// Input for re-baselining an artifact's direct accountability relationships.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountArtifactInput {
    /// Stable artifact element identity.
    pub artifact_id: ElementId,
}

/// A prepared account artifact operation containing baseline reconciliations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedElementAccounted {
    pub context: ChangeContext,
    pub artifact_id: ElementId,
    pub reconciliations: Vec<RelationshipReconciliation>,
    pub candidate_state: SemanticState,
    pub candidate_state_id: ObjectId,
}

/// A validated account artifact operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedElementAccounted {
    pub prepared: PreparedElementAccounted,
}

/// Applies `AccountArtifact` to `context`, finding all direct active accountability
/// relationships (`represents`, `derived-from`) originating from `artifact_id`,
/// and capturing target element current version ObjectIds.
pub fn apply_account_artifact(
    repository: &Repository,
    context: ChangeContext,
    input: AccountArtifactInput,
) -> Result<PreparedElementAccounted, ChangeError> {
    let art_entry = context
        .base_state
        .elements
        .iter()
        .find(|e| e.element_id == input.artifact_id)
        .ok_or(ChangeError::Precondition(
            PreconditionError::ElementNotFound(input.artifact_id),
        ))?;

    let art_version =
        load_element_version_context(&context, repository.object_store(), art_entry.version)?;

    if art_version.lifecycle != Lifecycle::Active {
        return Err(ChangeError::Precondition(
            PreconditionError::ElementNotActive(input.artifact_id),
        ));
    }

    let type_short = art_version
        .type_id
        .rsplit('/')
        .next()
        .unwrap_or(&art_version.type_id);
    if type_short != "artifact" {
        return Err(ChangeError::Precondition(PreconditionError::NotAnArtifact(
            input.artifact_id,
        )));
    }

    let mut reconciliations = Vec::new();
    for rel_entry in &context.base_state.relationships {
        let rel_v = load_relationship_version_context(
            &context,
            repository.object_store(),
            rel_entry.version,
        )?;

        if rel_v.source_element_id == input.artifact_id {
            let rel_type_short = rel_v
                .relationship_type
                .rsplit('/')
                .next()
                .unwrap_or(&rel_v.relationship_type);
            let is_accountability = matches!(
                rel_type_short,
                "represents" | "derived-from" | "derived_from"
            );
            if is_accountability {
                for target_entry in context
                    .base_state
                    .elements
                    .iter()
                    .filter(|e| e.element_id == rel_v.target_element_id)
                {
                    let target_v = load_element_version_context(
                        &context,
                        repository.object_store(),
                        target_entry.version,
                    )?;
                    if target_v.lifecycle != Lifecycle::Active {
                        return Err(ChangeError::Precondition(
                            PreconditionError::ElementNotActive(rel_v.target_element_id),
                        ));
                    }

                    reconciliations.push(RelationshipReconciliation {
                        relationship_id: rel_v.relationship_id,
                        expected_relationship_version: rel_entry.version,
                        target_element_id: rel_v.target_element_id,
                        reconciled_target_version: target_entry.version,
                    });
                }
            }
        }
    }

    if reconciliations.is_empty() {
        return Err(ChangeError::Precondition(
            PreconditionError::NoAccountabilityRelationships(input.artifact_id),
        ));
    }

    reconciliations.sort_by_key(|a| a.relationship_id);

    let mut any_changed = false;
    for rec in &reconciliations {
        let baseline_version = crate::repository::query::resolve_relationship_baseline_version(
            repository,
            rec.relationship_id,
            rec.target_element_id,
            &[],
        );

        if baseline_version.ok() != Some(rec.reconciled_target_version) {
            any_changed = true;
            break;
        }
    }

    if !any_changed {
        return Err(ChangeError::Precondition(
            PreconditionError::NoEffectiveChange,
        ));
    }

    let candidate_state = context.base_state.clone();
    let state_obj = CanonicalObject {
        payload: CanonicalPayload::SemanticState(candidate_state.clone()),
    };
    let candidate_state_id = canonical_object_id(&state_obj)?;

    Ok(PreparedElementAccounted {
        context,
        artifact_id: input.artifact_id,
        reconciliations,
        candidate_state,
        candidate_state_id,
    })
}

/// Input for moving the repository to a newer version of its ontology.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdoptOntologyVersionInput {
    /// The ontology version the caller believes the base state uses.
    pub expected_ontology_version: ObjectId,
    /// The already-stored OntologyVersion to adopt.
    pub new_ontology_version: ObjectId,
}

/// Applies `AdoptOntologyVersion` to `context` and returns the candidate state:
/// the base state with only `ontology_version` replaced. Fails closed unless
/// the new version exists, shares the ontology identity, differs from the
/// current one, and every element and relationship of the state conforms to it.
fn apply_adopt_ontology_version(
    store: &ObjectStore,
    context: &ChangeContext,
    input: &AdoptOntologyVersionInput,
) -> Result<SemanticState, ChangeError> {
    let current = context.base_state.ontology_version;
    if input.expected_ontology_version != current {
        return Err(ChangeError::Precondition(
            PreconditionError::OntologyVersionMismatch {
                expected: input.expected_ontology_version,
                actual: current,
            },
        ));
    }
    if input.new_ontology_version == current {
        return Err(ChangeError::Precondition(
            PreconditionError::OntologyVersionUnchanged,
        ));
    }
    let new_ontology = match load_typed(
        store,
        input.new_ontology_version,
        ObjectKind::OntologyVersion,
    )?
    .payload
    {
        CanonicalPayload::OntologyVersion(o) => o,
        _ => unreachable!("kind verified by load_typed"),
    };
    if new_ontology.ontology_id != context.ontology.ontology_id {
        return Err(ChangeError::Precondition(
            PreconditionError::OntologyIdentityMismatch {
                expected: context.ontology.ontology_id,
                actual: new_ontology.ontology_id,
            },
        ));
    }

    let nonconforming = |subject: String, cause: OntologyError| {
        ChangeError::Precondition(PreconditionError::OntologyAdoptionNonConforming {
            subject,
            cause: Box::new(cause),
        })
    };
    let mut element_types = std::collections::HashMap::new();
    for entry in &context.base_state.elements {
        let element = load_element_version_context(context, store, entry.version)?;
        validate_element_type(&new_ontology, &element.type_id)
            .map_err(|e| nonconforming(format!("element {}", entry.element_id), e))?;
        element_types.insert(entry.element_id, element.type_id);
    }
    for entry in &context.base_state.relationships {
        let rel = load_relationship_version_context(context, store, entry.version)?;
        let endpoint_type = |id: ElementId| {
            element_types
                .get(&id)
                .ok_or(ChangeError::Precondition(
                    PreconditionError::ElementNotFound(id),
                ))
                .cloned()
        };
        validate_relationship(
            &new_ontology,
            &rel.relationship_type,
            &endpoint_type(rel.source_element_id)?,
            &endpoint_type(rel.target_element_id)?,
        )
        .map_err(|e| nonconforming(format!("relationship {}", entry.relationship_id), e))?;
    }

    let mut candidate = context.base_state.clone();
    candidate.ontology_version = input.new_ontology_version;
    Ok(candidate)
}

/// Result of [`upgrade_core_ontology`].
#[derive(Debug)]
pub enum OntologyUpgrade {
    /// The repository already uses this binary's core ontology definition.
    AlreadyCurrent { ontology_version: ObjectId },
    /// The repository moved to this binary's core ontology definition.
    Upgraded {
        previous_version: ObjectId,
        new_version: ObjectId,
        diff: Box<crate::domain::ontology::OntologyDiff>,
        state_id: ObjectId,
        change_revision_id: ObjectId,
    },
}

/// Moves the repository to this binary's core ontology (keeping the
/// repository's ontology identity) with a single `AdoptOntologyVersion` change.
pub fn upgrade_core_ontology(
    repository: &Repository,
    description: Option<String>,
) -> Result<OntologyUpgrade, ChangeError> {
    let context = prepare_change(repository)?;
    let previous_version = context.base_state.ontology_version;
    let new_ontology = crate::repository::init::initial_core_ontology(context.ontology.ontology_id);
    let bytes = canonical_bytes(&CanonicalObject {
        payload: CanonicalPayload::OntologyVersion(new_ontology.clone()),
    })?;
    let new_version = repository.object_store().put(&bytes)?;
    if new_version == previous_version {
        return Ok(OntologyUpgrade::AlreadyCurrent {
            ontology_version: previous_version,
        });
    }
    let diff = crate::domain::ontology::OntologyDiff::between(&context.ontology, &new_ontology);
    let (_, published) = publish_single_operation(
        repository,
        StagedOperationInput::AdoptOntologyVersion(AdoptOntologyVersionInput {
            expected_ontology_version: previous_version,
            new_ontology_version: new_version,
        }),
        description,
    )?;
    Ok(OntologyUpgrade::Upgraded {
        previous_version,
        new_version,
        diff: Box::new(diff),
        state_id: published.persisted.prepared.state_id,
        change_revision_id: published.persisted.prepared.change_revision_id,
    })
}

/// Ontology validation stage for `AccountArtifact` (passthrough: accountability relationships are pre-existing).
pub fn validate_account_artifact_ontology(
    prepared: PreparedElementAccounted,
) -> Result<PreparedElementAccounted, ChangeError> {
    Ok(prepared)
}

/// Invariant validation stage for `AccountArtifact`.
pub fn validate_account_artifact_invariants(
    prepared: PreparedElementAccounted,
) -> Result<ValidatedElementAccounted, ChangeError> {
    if prepared.reconciliations.is_empty() {
        return Err(ChangeError::Precondition(
            PreconditionError::NoAccountabilityRelationships(prepared.artifact_id),
        ));
    }

    // Verify reconciliations are strictly sorted by relationship_id
    if !prepared
        .reconciliations
        .windows(2)
        .all(|w| w[0].relationship_id < w[1].relationship_id)
    {
        return Err(ChangeError::Invariant(
            crate::repository::validation::invariant::InvariantError::InvalidCanonicalStructure(
                crate::encoding::validate::CanonicalStructureError::SemanticRelationshipsUnordered,
            ),
        ));
    }

    // Verify all 4 relationships between (R, RV, E, EV) against candidate_state
    for rec in &prepared.reconciliations {
        // 1. candidate_state.relationships[R] == RV
        let rel_entry = prepared
            .candidate_state
            .relationships
            .iter()
            .find(|r| r.relationship_id == rec.relationship_id)
            .ok_or(ChangeError::Precondition(
                PreconditionError::RelationshipNotFound(rec.relationship_id),
            ))?;
        if rel_entry.version != rec.expected_relationship_version {
            return Err(ChangeError::Precondition(
                PreconditionError::RelationshipVersionMismatch {
                    relationship_id: rec.relationship_id,
                    expected: rec.expected_relationship_version,
                    actual: rel_entry.version,
                },
            ));
        }

        // 2. candidate_state.elements[E] == EV
        let elem_entry = prepared
            .candidate_state
            .elements
            .iter()
            .find(|e| e.element_id == rec.target_element_id)
            .ok_or(ChangeError::Precondition(
                PreconditionError::ElementNotFound(rec.target_element_id),
            ))?;
        if elem_entry.version != rec.reconciled_target_version {
            return Err(ChangeError::Precondition(
                PreconditionError::VersionMismatch {
                    element_id: rec.target_element_id,
                    expected: rec.reconciled_target_version,
                    actual: elem_entry.version,
                },
            ));
        }
    }

    Ok(ValidatedElementAccounted { prepared })
}

/// Applies the step 5.2 ontology-conformance stage to a prepared element link:
/// the newly constructed relationship type must exist in the base `OntologyVersion`,
/// and the source and target element types must be allowed for that relationship type.
pub fn validate_link_element_ontology(
    prepared: PreparedElementLinked,
) -> Result<PreparedElementLinked, ChangeError> {
    validate_relationship(
        &prepared.context.ontology,
        &prepared.relationship.relationship_type,
        &prepared.source_element.type_id,
        &prepared.target_element.type_id,
    )?;
    Ok(prepared)
}

/// Applies the step 2.2 ontology-conformance stage to a prepared element
/// update: the newly constructed `Vn+1.type_id` must exist in the base
/// `OntologyVersion`.
///
/// This **reuses** [`validate_element_type`] — there is no Update-specific
/// ontology semantics. It validates `prepared.element.type_id` (the newly
/// built `Vn+1`), not any independently supplied type. Because step 2.1
/// preserves the type, this effectively proves the updated version remains
/// conformant with the authoritative base ontology. The validator uses **only**
/// `prepared.context.ontology` — the ontology loaded from the repository's
/// `base_state.ontology_version` — never a global core. Step 2.2 enforces this
/// single rule (`Vn+1.type_id ∈ base ontology.element_types`) and nothing else:
/// no property-schema validation, no invariant validation (2.3), no
/// persistence, no ChangeRevision, no CAS.
pub fn validate_update_element_ontology(
    prepared: PreparedElementUpdate,
) -> Result<PreparedElementUpdate, ChangeError> {
    validate_element_type(&prepared.context.ontology, &prepared.element.type_id)?;
    Ok(prepared)
}

/// Applies the step 3.2 ontology-conformance stage to a prepared element
/// deprecation: the newly constructed `Vn+1.type_id` must exist in the base
/// `OntologyVersion`.
///
/// This **reuses** [`validate_element_type`]. It validates `prepared.element.type_id`
/// (the newly built `Vn+1`), proving the deprecated version remains conformant
/// with the base ontology. Purely preparatory; no persistence or CAS.
pub fn validate_deprecate_element_ontology(
    prepared: PreparedElementDeprecation,
) -> Result<PreparedElementDeprecation, ChangeError> {
    validate_element_type(&prepared.context.ontology, &prepared.element.type_id)?;
    Ok(prepared)
}

/// Applies the step 4.2 ontology-conformance stage to a prepared element
/// supersession.
///
/// Validates:
/// 1. `replacement_element.type_id` exists in the base `OntologyVersion`.
/// 2. `relationship.relationship_type` exists in the base `OntologyVersion`.
/// 3. `relationship.source_element_id`'s type (`replacement_element.type_id`) is an allowed source type.
/// 4. `relationship.target_element_id`'s type (`existing_element.type_id`) is an allowed target type.
///
/// Uses ONLY `prepared.context.ontology`. Purely preparatory: returns `Ok(prepared)`,
/// leaving ObjectStore and accepted ref untouched.
pub fn validate_supersede_element_ontology(
    prepared: PreparedElementSuperseded,
) -> Result<PreparedElementSuperseded, ChangeError> {
    validate_element_type(
        &prepared.context.ontology,
        &prepared.replacement_element.type_id,
    )?;
    validate_relationship(
        &prepared.context.ontology,
        &prepared.relationship.relationship_type,
        &prepared.replacement_element.type_id,
        &prepared.existing_element.type_id,
    )?;
    Ok(prepared)
}

/// A `PreparedElementUpdate` that has passed the Phase 2 semantic validation
/// pipeline (ontology conformance 2.2 + invariant validation 2.3).
///
/// The wrapped [`PreparedElementUpdate`] is not exposed for mutation and is
/// consumed only by step 2.4 (`prepare_update_revision`), so a `ChangeRevision`
/// cannot be constructed from an unvalidated update through the normal API. The
/// type system guarantees the pipeline is not bypassable.
#[derive(Debug)]
pub struct ValidatedElementUpdate {
    prepared: PreparedElementUpdate,
}

impl ValidatedElementUpdate {
    /// Borrows the underlying prepared update (read-only; it remains validated
    /// and cannot be moved out to construct a revision directly).
    pub fn prepared(&self) -> &PreparedElementUpdate {
        &self.prepared
    }
}

/// Applies the step 2.3 invariant stage to a prepared element update.
///
/// Validates the **candidate SemanticState** invariants — the normative
/// single-state-delta rule plus identity/type/lifecycle preservation, Vn+1
/// identity + reference, and candidate coherence — via
/// [`validate_update_candidate_invariants`]. It does **not** require
/// persistence (Vn+1/Sn+1 are not yet in the ObjectStore — that is 2.5 and
/// repository open/integrity), and it never publishes. Pure: no side effects.
///
/// Returns a [`ValidatedElementUpdate`] so that step 2.4 can only construct a
/// `ChangeRevision` from a validated candidate.
pub fn validate_update_element_invariants(
    prepared: PreparedElementUpdate,
) -> Result<ValidatedElementUpdate, ChangeError> {
    validate_update_candidate_invariants(&prepared)?;
    Ok(ValidatedElementUpdate { prepared })
}

/// A `PreparedElementDeprecation` that has passed the Phase 3 semantic validation
/// pipeline (ontology conformance 3.2 + invariant validation 3.3).
#[derive(Debug)]
pub struct ValidatedElementDeprecation {
    prepared: PreparedElementDeprecation,
}

impl ValidatedElementDeprecation {
    /// Borrows the underlying prepared deprecation (read-only).
    pub fn prepared(&self) -> &PreparedElementDeprecation {
        &self.prepared
    }
}

/// Applies the step 3.3 invariant stage to a prepared element deprecation.
///
/// Validates candidate-state invariants via
/// [`validate_deprecate_element_invariants`].
pub fn validate_deprecate_element_invariants(
    prepared: PreparedElementDeprecation,
) -> Result<ValidatedElementDeprecation, ChangeError> {
    crate::repository::validation::invariant::validate_deprecate_element_invariants(&prepared)?;
    Ok(ValidatedElementDeprecation { prepared })
}

/// A `PreparedElementSuperseded` that has passed the Phase 4 semantic validation
/// pipeline (ontology conformance 4.2 + invariant validation 4.3).
#[derive(Debug)]
pub struct ValidatedElementSuperseded {
    prepared: PreparedElementSuperseded,
}

impl ValidatedElementSuperseded {
    /// Borrows the underlying prepared supersession (read-only).
    pub fn prepared(&self) -> &PreparedElementSuperseded {
        &self.prepared
    }
}

/// Applies the step 4.3 invariant stage to a prepared element supersession.
///
/// Validates candidate-state invariants via [`validate_supersede_candidate_invariants`].
pub fn validate_supersede_element_invariants(
    prepared: PreparedElementSuperseded,
) -> Result<ValidatedElementSuperseded, ChangeError> {
    validate_supersede_candidate_invariants(&prepared)?;
    Ok(ValidatedElementSuperseded { prepared })
}

/// A `PreparedElementLinked` that has passed the Phase 5 semantic validation
/// pipeline (ontology conformance 5.2 + invariant validation 5.3).
#[derive(Debug)]
pub struct ValidatedElementLinked {
    prepared: PreparedElementLinked,
}

impl ValidatedElementLinked {
    /// Borrows the underlying prepared link (read-only).
    pub fn prepared(&self) -> &PreparedElementLinked {
        &self.prepared
    }
}

/// Applies the step 5.3 invariant stage to a prepared element link.
///
/// Validates candidate-state invariants via [`validate_link_candidate_invariants`].
pub fn validate_link_element_invariants(
    prepared: PreparedElementLinked,
) -> Result<ValidatedElementLinked, ChangeError> {
    crate::repository::validation::invariant::validate_link_element_invariants(&prepared)?;
    Ok(ValidatedElementLinked { prepared })
}

/// A `PreparedElementUnlinked` that has passed Step 6.2 invariant validation.
#[derive(Debug)]
pub struct ValidatedElementUnlinked {
    prepared: PreparedElementUnlinked,
}

impl ValidatedElementUnlinked {
    /// Borrows the underlying prepared unlink (read-only).
    pub fn prepared(&self) -> &PreparedElementUnlinked {
        &self.prepared
    }
}

/// Applies the Step 6.2 invariant validation stage to a prepared element unlink.
pub fn validate_unlink_element_invariants(
    prepared: PreparedElementUnlinked,
) -> Result<ValidatedElementUnlinked, ChangeError> {
    crate::repository::validation::invariant::validate_unlink_element_invariants(&prepared)?;
    Ok(ValidatedElementUnlinked { prepared })
}

/// Applies the step 1.3 ontology-conformance stage to a prepared element
/// creation: the element's `type_id` must exist in the base `OntologyVersion`.
///
/// The validator uses **only** `prepared.context.ontology` — the ontology
/// loaded from the repository's `base_state.ontology_version` — never a global
/// core ontology. Step 1.3 enforces this single rule and nothing else: no
/// invariant validation (1.4), no persistence, no ChangeRevision, no CAS.
pub fn validate_create_element_ontology(
    prepared: PreparedElementCreation,
) -> Result<PreparedElementCreation, ChangeError> {
    validate_element_type(&prepared.context.ontology, &prepared.element.type_id)?;
    Ok(prepared)
}

/// Applies the step 1.4 invariant stage to a prepared element creation.
///
/// Validates the **candidate SemanticState** invariants (structural canonical
/// form, Active lifecycle, correct V1 identity + reference, preserved ontology
/// and unrelated content). It does **not** require persistence (V1/S1 are not
/// yet in the ObjectStore — that is 1.6 and repository open/integrity), and it
/// never publishes. Pure: no side effects.
///
/// Returns a [`ValidatedElementCreation`] so that a `ChangeRevision` can only
/// be constructed from a candidate that has passed ontology + invariant
/// validation (the type system enforces this; a raw `PreparedElementCreation`
/// cannot be used to prepare a revision).
pub fn validate_create_element_invariants(
    prepared: PreparedElementCreation,
) -> Result<ValidatedElementCreation, ChangeError> {
    validate_candidate_invariants(&prepared)?;
    Ok(ValidatedElementCreation { prepared })
}

/// A `CreateElement` candidate that has passed the Phase 1 semantic validation
/// pipeline (ontology conformance 1.3 + invariant validation 1.4).
///
/// The wrapped [`PreparedElementCreation`] is not exposed for mutation and is
/// consumed only by [`prepare_change_revision`], so a `ChangeRevision` cannot
/// be constructed through the normal API from an unvalidated candidate. The
/// type system guarantees the pipeline is not bypassable.
#[derive(Debug)]
pub struct ValidatedElementCreation {
    prepared: PreparedElementCreation,
}

impl ValidatedElementCreation {
    /// Borrows the underlying prepared creation (read-only; it remains
    /// validated and cannot be moved out to construct a revision directly).
    pub fn prepared(&self) -> &PreparedElementCreation {
        &self.prepared
    }
}

/// A logically-prepared ChangeRevision: the derived candidate-state ObjectId,
/// the full `ChangeRevision`, and its content identity.
///
/// Still purely preparatory: V1/S1/C1 ObjectIds are known but **no object is
/// persisted** and the accepted ref is unchanged.
#[derive(Debug)]
pub struct PreparedChangeRevision {
    /// The validated element creation this change wraps.
    pub creation: PreparedElementCreation,
    /// ObjectId of the candidate SemanticState (`S1`), derived from its
    /// canonical bytes.
    pub state_id: ObjectId,
    /// The ChangeRevision (`C1`).
    pub change: ChangeRevision,
    /// ObjectId of `change`, derived from its canonical bytes.
    pub change_revision_id: ObjectId,
}

/// Constructs the `ChangeRevision` for a validated `CreateElement`, deriving
/// all content identities. Step 1.5 remains **purely preparatory**: it
/// computes `S1` and `C1` ObjectIds but persists and publishes nothing.
///
/// `change_id` and `description` are supplied by the caller (application/CLI
/// layer); the engine stays deterministic. `dependencies` is the accepted
/// Change head (`context.accepted.change`), recording causal ancestry without
/// hardcoding "first Change" semantics:
///
/// ```text
/// accepted.change == none      -> dependencies == []
/// accepted.change == Some(Cn)  -> dependencies == [Cn]
/// ```
///
/// `result_state` and `change_revision_id` are derived here (encode-then-hash),
/// which also exercises canonical structural validation.
pub fn prepare_change_revision(
    validated: ValidatedElementCreation,
    change_id: ChangeId,
    description: Option<String>,
) -> Result<PreparedChangeRevision, ChangeError> {
    let creation = validated.prepared;

    // S1 ObjectId derived from the candidate state's canonical bytes.
    let state_id = canonical_object_id(&CanonicalObject {
        payload: CanonicalPayload::SemanticState(creation.candidate_state.clone()),
    })?;

    // Dependencies = the accepted Change head (canonically ordered; at most
    // one at this linear stage).
    let dependencies: Vec<ObjectId> = creation.context.accepted.change.into_iter().collect();

    let change = ChangeRevision {
        change_id,
        base_states: vec![creation.context.base_state_id],
        result_state: state_id,
        operations: vec![Operation::CreateElement {
            new_version: creation.element_version_id,
        }],
        dependencies,
        description,
    };

    // C1 ObjectId derived from the ChangeRevision's canonical bytes.
    let change_revision_id = canonical_object_id(&CanonicalObject {
        payload: CanonicalPayload::ChangeRevision(change.clone()),
    })?;

    Ok(PreparedChangeRevision {
        creation,
        state_id,
        change,
        change_revision_id,
    })
}

/// A logically-prepared Update ChangeRevision: the derived candidate-state
/// ObjectId, the full `ChangeRevision`, and its content identity.
///
/// Still purely preparatory: Vn+1/Sn+1/Cn+1 ObjectIds are known but **no object
/// is persisted** and the accepted ref is unchanged.
#[derive(Debug)]
pub struct PreparedUpdateChangeRevision {
    /// The prepared element update this change wraps.
    pub update: PreparedElementUpdate,
    /// ObjectId of the candidate SemanticState (`Sn+1`), derived from its
    /// canonical bytes.
    pub state_id: ObjectId,
    /// The ChangeRevision (`Cn+1`).
    pub change: ChangeRevision,
    /// ObjectId of `change`, derived from its canonical bytes.
    pub change_revision_id: ObjectId,
}

/// Constructs the `ChangeRevision` for a validated `UpdateElement`, deriving
/// all content identities. Step 2.4 remains **purely preparatory**: it
/// computes `Sn+1` and `Cn+1` ObjectIds but persists and publishes nothing.
///
/// `change_id` and `description` are supplied by the caller (application/CLI
/// layer); the engine stays deterministic. `dependencies` is the accepted
/// Change head (`context.accepted.change`), recording causal ancestry without
/// hardcoding "first Change" semantics:
///
/// ```text
/// accepted.change == none      -> dependencies == []
/// accepted.change == Some(Cn)  -> dependencies == [Cn]
/// ```
///
/// `result_state` and `change_revision_id` are derived here (encode-then-hash),
/// which also exercises canonical structural validation.
pub fn prepare_update_change_revision(
    validated: ValidatedElementUpdate,
    change_id: ChangeId,
    description: Option<String>,
) -> Result<PreparedUpdateChangeRevision, ChangeError> {
    let update = validated.prepared;

    // Sn+1 ObjectId derived from the candidate state's canonical bytes.
    let state_id = canonical_object_id(&CanonicalObject {
        payload: CanonicalPayload::SemanticState(update.candidate_state.clone()),
    })?;

    // Dependencies = the accepted Change head (canonically ordered; at most
    // one at this linear stage).
    let dependencies: Vec<ObjectId> = update.context.accepted.change.into_iter().collect();

    let change = ChangeRevision {
        change_id,
        base_states: vec![update.context.base_state_id],
        result_state: state_id,
        operations: vec![Operation::UpdateElement {
            element_id: update.element.element_id,
            expected_version: update.previous_version_id,
            new_version: update.element_version_id,
        }],
        dependencies,
        description,
    };

    // Cn+1 ObjectId derived from the ChangeRevision's canonical bytes.
    let change_revision_id = canonical_object_id(&CanonicalObject {
        payload: CanonicalPayload::ChangeRevision(change.clone()),
    })?;

    Ok(PreparedUpdateChangeRevision {
        update,
        state_id,
        change,
        change_revision_id,
    })
}

/// A logically-prepared Deprecate ChangeRevision: the derived candidate-state
/// ObjectId, the full `ChangeRevision`, and its content identity.
///
/// Still purely preparatory: Vn+1/Sn+1/Cn+1 ObjectIds are known but **no object
/// is persisted** and the accepted ref is unchanged.
#[derive(Debug)]
pub struct PreparedDeprecateChangeRevision {
    /// The prepared element deprecation this change wraps.
    pub deprecation: PreparedElementDeprecation,
    /// ObjectId of the candidate SemanticState (`Sn+1`).
    pub state_id: ObjectId,
    /// The ChangeRevision (`Cn+1`).
    pub change: ChangeRevision,
    /// ObjectId of `change`.
    pub change_revision_id: ObjectId,
}

/// Constructs the `ChangeRevision` for a validated `DeprecateElement`, deriving
/// all content identities. Step 3.4 remains **purely preparatory**.
pub fn prepare_deprecate_change_revision(
    validated: ValidatedElementDeprecation,
    change_id: ChangeId,
    description: Option<String>,
) -> Result<PreparedDeprecateChangeRevision, ChangeError> {
    let deprecation = validated.prepared;

    // Sn+1 ObjectId derived from the candidate state's canonical bytes.
    let state_id = canonical_object_id(&CanonicalObject {
        payload: CanonicalPayload::SemanticState(deprecation.candidate_state.clone()),
    })?;

    // Dependencies = the accepted Change head.
    let dependencies: Vec<ObjectId> = deprecation.context.accepted.change.into_iter().collect();

    let change = ChangeRevision {
        change_id,
        base_states: vec![deprecation.context.base_state_id],
        result_state: state_id,
        operations: vec![Operation::DeprecateElement {
            element_id: deprecation.element.element_id,
            expected_version: deprecation.previous_version_id,
            new_version: deprecation.element_version_id,
        }],
        dependencies,
        description,
    };

    // Cn+1 ObjectId derived from the ChangeRevision's canonical bytes.
    let change_revision_id = canonical_object_id(&CanonicalObject {
        payload: CanonicalPayload::ChangeRevision(change.clone()),
    })?;

    Ok(PreparedDeprecateChangeRevision {
        deprecation,
        state_id,
        change,
        change_revision_id,
    })
}

/// A logically-prepared Supersede ChangeRevision: the derived candidate-state
/// ObjectId, the full `ChangeRevision`, and its content identity.
///
/// Still purely preparatory: candidate object IDs are known but **no object
/// is persisted** and the accepted ref is unchanged.
#[derive(Debug)]
pub struct PreparedSupersedeChangeRevision {
    /// The prepared element supersession this change wraps.
    pub supersede: PreparedElementSuperseded,
    /// ObjectId of the candidate SemanticState (`Sn+1`).
    pub state_id: ObjectId,
    /// The ChangeRevision (`Cn+1`).
    pub change: ChangeRevision,
    /// ObjectId of `change`.
    pub change_revision_id: ObjectId,
}

/// Constructs the `ChangeRevision` for a validated `SupersedeElement`, deriving
/// all content identities. Step 4.4 remains **purely preparatory**.
pub fn prepare_supersede_change_revision(
    validated: ValidatedElementSuperseded,
    change_id: ChangeId,
    description: Option<String>,
) -> Result<PreparedSupersedeChangeRevision, ChangeError> {
    let supersede = validated.prepared;

    // Sn+1 ObjectId derived from the candidate state's canonical bytes.
    let state_id = canonical_object_id(&CanonicalObject {
        payload: CanonicalPayload::SemanticState(supersede.candidate_state.clone()),
    })?;

    // Dependencies = the accepted Change head.
    let dependencies: Vec<ObjectId> = supersede.context.accepted.change.into_iter().collect();

    let change = ChangeRevision {
        change_id,
        base_states: vec![supersede.context.base_state_id],
        result_state: state_id,
        operations: vec![Operation::Supersede {
            existing_element: supersede.existing_element_id,
            expected_existing_version: supersede.previous_existing_version_id,
            replacement_element: supersede.replacement_element_id,
            replacement_version: supersede.replacement_version_id,
            superseding_relationship: supersede.relationship_version_id,
        }],
        dependencies,
        description,
    };

    // Cn+1 ObjectId derived from the ChangeRevision's canonical bytes.
    let change_revision_id = canonical_object_id(&CanonicalObject {
        payload: CanonicalPayload::ChangeRevision(change.clone()),
    })?;

    Ok(PreparedSupersedeChangeRevision {
        supersede,
        state_id,
        change,
        change_revision_id,
    })
}

/// A logically-prepared Link ChangeRevision: the derived candidate-state
/// ObjectId, the full `ChangeRevision`, and its content identity.
///
/// Still purely preparatory: R1V/Sn+1/Cn+1 ObjectIds are known but **no object
/// is persisted** and the accepted ref is unchanged.
#[derive(Debug)]
pub struct PreparedLinkChangeRevision {
    /// The prepared element link this change wraps.
    pub link: PreparedElementLinked,
    /// ObjectId of the candidate SemanticState (`Sn+1`).
    pub state_id: ObjectId,
    /// The ChangeRevision (`Cn+1`).
    pub change: ChangeRevision,
    /// ObjectId of `change`.
    pub change_revision_id: ObjectId,
}

/// Constructs the `ChangeRevision` for a validated `LinkElement`, deriving
/// all content identities. Step 5.4 remains **purely preparatory**: it
/// computes `Sn+1` and `Cn+1` ObjectIds but persists and publishes nothing.
///
/// `change_id` and `description` are supplied by the caller (application/CLI
/// layer); the engine stays deterministic. `dependencies` is the accepted
/// Change head (`context.accepted.change`), recording causal ancestry:
///
/// ```text
/// accepted.change == none      -> dependencies == []
/// accepted.change == Some(Cn)  -> dependencies == [Cn]
/// ```
///
/// `result_state` and `change_revision_id` are derived here (encode-then-hash),
/// which also exercises canonical structural validation.
pub fn prepare_link_change_revision(
    validated: ValidatedElementLinked,
    change_id: ChangeId,
    description: Option<String>,
) -> Result<PreparedLinkChangeRevision, ChangeError> {
    let link = validated.prepared;

    // Sn+1 ObjectId derived from the candidate state's canonical bytes.
    let state_id = canonical_object_id(&CanonicalObject {
        payload: CanonicalPayload::SemanticState(link.candidate_state.clone()),
    })?;

    // Dependencies = the accepted Change head.
    let dependencies: Vec<ObjectId> = link.context.accepted.change.into_iter().collect();

    let change = ChangeRevision {
        change_id,
        base_states: vec![link.context.base_state_id],
        result_state: state_id,
        operations: vec![Operation::Link {
            new_relationship_version: link.relationship_version_id,
        }],
        dependencies,
        description,
    };

    // Cn+1 ObjectId derived from the ChangeRevision's canonical bytes.
    let change_revision_id = canonical_object_id(&CanonicalObject {
        payload: CanonicalPayload::ChangeRevision(change.clone()),
    })?;

    Ok(PreparedLinkChangeRevision {
        link,
        state_id,
        change,
        change_revision_id,
    })
}

/// A logically-prepared Unlink ChangeRevision: the derived candidate-state
/// ObjectId, the full `ChangeRevision`, and its content identity.
#[derive(Debug)]
pub struct PreparedUnlinkChangeRevision {
    /// The prepared element unlink this change wraps.
    pub unlink: PreparedElementUnlinked,
    /// ObjectId of the candidate SemanticState (`Sn+1`).
    pub state_id: ObjectId,
    /// The ChangeRevision (`Cn+1`).
    pub change: ChangeRevision,
    /// ObjectId of `change`.
    pub change_revision_id: ObjectId,
}

/// Constructs the `ChangeRevision` for a validated `UnlinkElement`, deriving
/// all content identities. Step 6.3 remains **purely preparatory**: it
/// computes `Sn+1` and `Cn+1` ObjectIds but persists and publishes nothing.
pub fn prepare_unlink_change_revision(
    validated: ValidatedElementUnlinked,
    change_id: ChangeId,
    description: Option<String>,
) -> Result<PreparedUnlinkChangeRevision, ChangeError> {
    let unlink = validated.prepared;

    let state_id = canonical_object_id(&CanonicalObject {
        payload: CanonicalPayload::SemanticState(unlink.candidate_state.clone()),
    })?;

    let dependencies: Vec<ObjectId> = unlink.context.accepted.change.into_iter().collect();

    let change = ChangeRevision {
        change_id,
        base_states: vec![unlink.context.base_state_id],
        result_state: state_id,
        operations: vec![Operation::Unlink {
            relationship_id: unlink.relationship_id,
            expected_version: unlink.expected_version,
        }],
        dependencies,
        description,
    };

    let change_revision_id = canonical_object_id(&CanonicalObject {
        payload: CanonicalPayload::ChangeRevision(change.clone()),
    })?;

    Ok(PreparedUnlinkChangeRevision {
        unlink,
        state_id,
        change,
        change_revision_id,
    })
}

/// A prepared account artifact change revision.
#[derive(Debug)]
pub struct PreparedAccountChangeRevision {
    pub account: PreparedElementAccounted,
    pub state_id: ObjectId,
    pub change: ChangeRevision,
    pub change_revision_id: ObjectId,
}

/// Constructs the `ChangeRevision` for a validated `AccountArtifact`.
pub fn prepare_account_change_revision(
    validated: ValidatedElementAccounted,
    change_id: ChangeId,
    description: Option<String>,
) -> Result<PreparedAccountChangeRevision, ChangeError> {
    let account = validated.prepared;

    let state_id = canonical_object_id(&CanonicalObject {
        payload: CanonicalPayload::SemanticState(account.candidate_state.clone()),
    })?;

    let dependencies: Vec<ObjectId> = account.context.accepted.change.into_iter().collect();

    let change = ChangeRevision {
        change_id,
        base_states: vec![account.context.base_state_id],
        result_state: state_id,
        operations: vec![Operation::AccountArtifact {
            artifact_id: account.artifact_id,
            reconciliations: account.reconciliations.clone(),
        }],
        dependencies,
        description,
    };

    let change_revision_id = canonical_object_id(&CanonicalObject {
        payload: CanonicalPayload::ChangeRevision(change.clone()),
    })?;

    Ok(PreparedAccountChangeRevision {
        account,
        state_id,
        change,
        change_revision_id,
    })
}

/// A prepared change whose immutable objects have been materialized into the
/// ObjectStore (V1, S1, C1), but which has **not** been published.
///
/// The accepted ref is untouched — the new objects are unreferenced (an
/// intentionally-valid, harmless state). Step 1.7 publication will require
/// this type so a Change cannot be published before its objects are persisted.
#[derive(Debug)]
pub struct PersistedChange {
    /// The prepared change whose objects were just persisted.
    pub prepared: PreparedChangeRevision,
}

/// Materializes a prepared, validated change's immutable objects into the
/// ObjectStore in reference order — `V1`, `S1`, then `C1`:
///
/// ```text
/// C1 -> S1 -> V1
/// ```
///
/// Each `ObjectStore::put` returns the content-derived ObjectId (the store
/// hashes the bytes itself), which is verified against the identity derived at
/// preparation time. A mismatch is an integrity/programming failure and is
/// rejected. Step 1.6 does **not** publish: `refs/accepted` is left exactly as
/// it was. No rollback/GC — objects persisted before a failure remain as
/// unreachable immutable objects (harmless; reclaimable by a future GC).
fn persist_single_change_objects(
    store: &ObjectStore,
    elements: &[&KnowledgeElementVersion],
    relationships: &[&RelationshipVersion],
    state: &SemanticState,
    state_id: ObjectId,
    change: &ChangeRevision,
    change_revision_id: ObjectId,
) -> Result<(), ChangeError> {
    for ev in elements {
        let bytes = canonical_bytes(&CanonicalObject {
            payload: CanonicalPayload::KnowledgeElementVersion((*ev).clone()),
        })?;
        let id = store.put(&bytes)?;
        let expected = canonical_object_id(&CanonicalObject {
            payload: CanonicalPayload::KnowledgeElementVersion((*ev).clone()),
        })?;
        if id != expected {
            return Err(identity_mismatch(
                ObjectKind::KnowledgeElementVersion,
                expected,
                id,
            ));
        }
    }
    for rv in relationships {
        let bytes = canonical_bytes(&CanonicalObject {
            payload: CanonicalPayload::RelationshipVersion((*rv).clone()),
        })?;
        let id = store.put(&bytes)?;
        let expected = canonical_object_id(&CanonicalObject {
            payload: CanonicalPayload::RelationshipVersion((*rv).clone()),
        })?;
        if id != expected {
            return Err(identity_mismatch(
                ObjectKind::RelationshipVersion,
                expected,
                id,
            ));
        }
    }
    let s_bytes = canonical_bytes(&CanonicalObject {
        payload: CanonicalPayload::SemanticState(state.clone()),
    })?;
    let s_id = store.put(&s_bytes)?;
    if s_id != state_id {
        return Err(identity_mismatch(ObjectKind::SemanticState, state_id, s_id));
    }
    let c_bytes = canonical_bytes(&CanonicalObject {
        payload: CanonicalPayload::ChangeRevision(change.clone()),
    })?;
    let c_id = store.put(&c_bytes)?;
    if c_id != change_revision_id {
        return Err(identity_mismatch(
            ObjectKind::ChangeRevision,
            change_revision_id,
            c_id,
        ));
    }
    Ok(())
}

fn publish_persisted_cas_internal(
    repository: &Repository,
    expected: &AcceptedRef,
    state_id: ObjectId,
    change_revision_id: ObjectId,
    change_result_state: ObjectId,
) -> Result<AcceptedRef, ChangeError> {
    if change_result_state != state_id {
        return Err(ChangeError::PublicationStateMismatch {
            expected: state_id,
            actual: change_result_state,
        });
    }
    let new = AcceptedRef {
        state: state_id,
        change: Some(change_revision_id),
    };
    match repository
        .ref_store()
        .compare_and_swap_accepted(expected, &new)
    {
        Ok(()) => Ok(new),
        Err(RefStoreError::Conflict) => Err(ChangeError::Conflict),
        Err(err) => Err(ChangeError::RefStore(err)),
    }
}

pub fn persist_prepared_change(
    repository: &Repository,
    prepared: PreparedChangeRevision,
) -> Result<PersistedChange, ChangeError> {
    persist_single_change_objects(
        repository.object_store(),
        &[&prepared.creation.element],
        &[],
        &prepared.creation.candidate_state,
        prepared.state_id,
        &prepared.change,
        prepared.change_revision_id,
    )?;
    Ok(PersistedChange { prepared })
}

/// A prepared update change whose immutable objects have been materialized into
/// the ObjectStore (Vn+1, Sn+1, Cn+1), but which has **not** been published.
#[derive(Debug)]
pub struct PersistedUpdateChange {
    /// The prepared update change whose objects were just persisted.
    pub prepared: PreparedUpdateChangeRevision,
}

/// Materializes a prepared, validated update change's immutable objects into
/// the ObjectStore in reference order — `Vn+1`, `Sn+1`, then `Cn+1`.
pub fn persist_prepared_update_change(
    repository: &Repository,
    prepared: PreparedUpdateChangeRevision,
) -> Result<PersistedUpdateChange, ChangeError> {
    persist_single_change_objects(
        repository.object_store(),
        &[&prepared.update.element],
        &[],
        &prepared.update.candidate_state,
        prepared.state_id,
        &prepared.change,
        prepared.change_revision_id,
    )?;
    Ok(PersistedUpdateChange { prepared })
}

/// A prepared deprecate change whose immutable objects have been materialized into
/// the ObjectStore (`Vn+1`, `Sn+1`, `Cn+1`), but which has **not** been published.
#[derive(Debug)]
pub struct PersistedDeprecateChange {
    /// The prepared deprecate change whose objects were just persisted.
    pub prepared: PreparedDeprecateChangeRevision,
}

/// Materializes a prepared, validated deprecate change's immutable objects into
/// the ObjectStore in reference order: `Vn+1`, `Sn+1`, then `Cn+1`.
pub fn persist_prepared_deprecate_change(
    repository: &Repository,
    prepared: PreparedDeprecateChangeRevision,
) -> Result<PersistedDeprecateChange, ChangeError> {
    persist_single_change_objects(
        repository.object_store(),
        &[&prepared.deprecation.element],
        &[],
        &prepared.deprecation.candidate_state,
        prepared.state_id,
        &prepared.change,
        prepared.change_revision_id,
    )?;
    Ok(PersistedDeprecateChange { prepared })
}

/// A prepared supersede change whose immutable objects have been materialized into
/// the ObjectStore (`V1_next`, `V2_initial`, `R1_initial`, `Sn+1`, `Cn+1`), but which
/// has **not** been published.
#[derive(Debug)]
pub struct PersistedSupersedeChange {
    /// The prepared supersede change whose objects were just persisted.
    pub prepared: PreparedSupersedeChangeRevision,
}

/// Materializes a prepared, validated supersede change's immutable objects into
/// the ObjectStore in reference dependency order:
/// `V1_next` -> `V2_initial` -> `R1_initial` -> `Sn+1` -> `Cn+1`.
pub fn persist_prepared_supersede_change(
    repository: &Repository,
    prepared: PreparedSupersedeChangeRevision,
) -> Result<PersistedSupersedeChange, ChangeError> {
    persist_single_change_objects(
        repository.object_store(),
        &[
            &prepared.supersede.existing_element,
            &prepared.supersede.replacement_element,
        ],
        &[&prepared.supersede.relationship],
        &prepared.supersede.candidate_state,
        prepared.state_id,
        &prepared.change,
        prepared.change_revision_id,
    )?;
    Ok(PersistedSupersedeChange { prepared })
}

/// A prepared link change whose immutable objects have been materialized into
/// the ObjectStore (`R1_initial`, `Sn+1`, `Cn+1`), but which has **not** been published.
#[derive(Debug)]
pub struct PersistedLinkChange {
    /// The prepared link change whose objects were just persisted.
    pub prepared: PreparedLinkChangeRevision,
}

/// Materializes a prepared, validated link change's immutable objects into
/// the ObjectStore in reference dependency order:
/// `R1_initial` -> `Sn+1` -> `Cn+1`.
pub fn persist_prepared_link_change(
    repository: &Repository,
    prepared: PreparedLinkChangeRevision,
) -> Result<PersistedLinkChange, ChangeError> {
    persist_single_change_objects(
        repository.object_store(),
        &[],
        &[&prepared.link.relationship],
        &prepared.link.candidate_state,
        prepared.state_id,
        &prepared.change,
        prepared.change_revision_id,
    )?;
    Ok(PersistedLinkChange { prepared })
}

/// A prepared unlink change whose immutable objects have been materialized into
/// the ObjectStore (`Sn+1`, `Cn+1`), but which has **not** been published.
#[derive(Debug)]
pub struct PersistedUnlinkChange {
    /// The prepared unlink change whose objects were just persisted.
    pub prepared: PreparedUnlinkChangeRevision,
}

/// Materializes a prepared, validated unlink change's immutable objects into
/// the ObjectStore in reference dependency order:
/// `Sn+1` -> `Cn+1`.
pub fn persist_prepared_unlink_change(
    repository: &Repository,
    prepared: PreparedUnlinkChangeRevision,
) -> Result<PersistedUnlinkChange, ChangeError> {
    persist_single_change_objects(
        repository.object_store(),
        &[],
        &[],
        &prepared.unlink.candidate_state,
        prepared.state_id,
        &prepared.change,
        prepared.change_revision_id,
    )?;
    Ok(PersistedUnlinkChange { prepared })
}

/// A prepared account artifact change whose immutable objects have been materialized into ObjectStore.
#[derive(Debug)]
pub struct PersistedAccountChange {
    pub prepared: PreparedAccountChangeRevision,
}

/// Materializes a prepared account artifact change's objects into ObjectStore (`Sn+1`, `Cn+1`).
pub fn persist_prepared_account_change(
    repository: &Repository,
    prepared: PreparedAccountChangeRevision,
) -> Result<PersistedAccountChange, ChangeError> {
    persist_single_change_objects(
        repository.object_store(),
        &[],
        &[],
        &prepared.account.candidate_state,
        prepared.state_id,
        &prepared.change,
        prepared.change_revision_id,
    )?;
    Ok(PersistedAccountChange { prepared })
}

/// A published account artifact change.
#[derive(Debug)]
pub struct PublishedAccountChange {
    pub persisted: PersistedAccountChange,
    pub accepted: AcceptedRef,
}

/// Publishes an already-persisted account artifact change.
pub fn publish_persisted_account_change(
    repository: &Repository,
    persisted: PersistedAccountChange,
) -> Result<PublishedAccountChange, ChangeError> {
    let accepted = publish_persisted_cas_internal(
        repository,
        &persisted.prepared.account.context.accepted,
        persisted.prepared.state_id,
        persisted.prepared.change_revision_id,
        persisted.prepared.change.result_state,
    )?;
    Ok(PublishedAccountChange {
        persisted,
        accepted,
    })
}

/// Single-operation pipeline: re-baselines artifact accountability relationships directly into accepted head.
pub fn account_artifact(
    repository: &Repository,
    input: AccountArtifactInput,
    description: Option<String>,
) -> Result<PublishedAccountChange, ChangeError> {
    let context = prepare_change(repository)?;
    let prep = apply_account_artifact(repository, context, input)?;
    let ont = validate_account_artifact_ontology(prep)?;
    let val = validate_account_artifact_invariants(ont)?;
    let change_id = ChangeId::new();
    let prep_rev = prepare_account_change_revision(val, change_id, description)?;
    let persisted = persist_prepared_account_change(repository, prep_rev)?;
    publish_persisted_account_change(repository, persisted)
}

/// A persisted update change that has been atomically published as the
/// repository's accepted head (step 2.6).
#[derive(Debug)]
pub struct PublishedUpdateChange {
    /// The persisted update change that was just published.
    pub persisted: PersistedUpdateChange,
    /// The new accepted repository head (`state: Sn+1`, `change: Some(Cn+1)`).
    pub accepted: AcceptedRef,
}

/// Publishes an already-persisted update change by atomically advancing the
/// accepted State and Change head.
pub fn publish_persisted_update_change(
    repository: &Repository,
    persisted: PersistedUpdateChange,
) -> Result<PublishedUpdateChange, ChangeError> {
    let accepted = publish_persisted_cas_internal(
        repository,
        &persisted.prepared.update.context.accepted,
        persisted.prepared.state_id,
        persisted.prepared.change_revision_id,
        persisted.prepared.change.result_state,
    )?;
    Ok(PublishedUpdateChange {
        persisted,
        accepted,
    })
}

/// A persisted deprecate change that has been atomically published as the
/// repository's accepted head (step 3.6).
#[derive(Debug)]
pub struct PublishedDeprecateChange {
    /// The persisted deprecate change that was just published.
    pub persisted: PersistedDeprecateChange,
    /// The new accepted repository head (`state: Sn+1`, `change: Some(Cn+1)`).
    pub accepted: AcceptedRef,
}

/// Publishes an already-persisted deprecate change by atomically advancing the
/// accepted State and Change head.
pub fn publish_persisted_deprecate_change(
    repository: &Repository,
    persisted: PersistedDeprecateChange,
) -> Result<PublishedDeprecateChange, ChangeError> {
    let accepted = publish_persisted_cas_internal(
        repository,
        &persisted.prepared.deprecation.context.accepted,
        persisted.prepared.state_id,
        persisted.prepared.change_revision_id,
        persisted.prepared.change.result_state,
    )?;
    Ok(PublishedDeprecateChange {
        persisted,
        accepted,
    })
}

/// A persisted supersede change that has been atomically published as the
/// repository's accepted head (step 4.6).
#[derive(Debug)]
pub struct PublishedSupersedeChange {
    /// The persisted supersede change that was just published.
    pub persisted: PersistedSupersedeChange,
    /// The new accepted repository head (`state: Sn+1`, `change: Some(Cn+1)`).
    pub accepted: AcceptedRef,
}

/// Publishes an already-persisted supersede change by atomically advancing the
/// accepted State and Change head.
pub fn publish_persisted_supersede_change(
    repository: &Repository,
    persisted: PersistedSupersedeChange,
) -> Result<PublishedSupersedeChange, ChangeError> {
    let accepted = publish_persisted_cas_internal(
        repository,
        &persisted.prepared.supersede.context.accepted,
        persisted.prepared.state_id,
        persisted.prepared.change_revision_id,
        persisted.prepared.change.result_state,
    )?;
    Ok(PublishedSupersedeChange {
        persisted,
        accepted,
    })
}

/// A persisted link change that has been atomically published as the
/// repository's accepted head (step 5.6).
#[derive(Debug)]
pub struct PublishedLinkChange {
    /// The persisted link change that was just published.
    pub persisted: PersistedLinkChange,
    /// The new accepted repository head (`state: Sn+1`, `change: Some(Cn+1)`).
    pub accepted: AcceptedRef,
}

/// Publishes an already-persisted link change by atomically advancing the
/// accepted State and Change head.
pub fn publish_persisted_link_change(
    repository: &Repository,
    persisted: PersistedLinkChange,
) -> Result<PublishedLinkChange, ChangeError> {
    let accepted = publish_persisted_cas_internal(
        repository,
        &persisted.prepared.link.context.accepted,
        persisted.prepared.state_id,
        persisted.prepared.change_revision_id,
        persisted.prepared.change.result_state,
    )?;
    Ok(PublishedLinkChange {
        persisted,
        accepted,
    })
}

/// A persisted unlink change that has been atomically published as the
/// repository's accepted head (step 6.5).
#[derive(Debug)]
pub struct PublishedUnlinkChange {
    /// The persisted unlink change that was just published.
    pub persisted: PersistedUnlinkChange,
    /// The new accepted repository head (`state: Sn+1`, `change: Some(Cn+1)`).
    pub accepted: AcceptedRef,
}

/// Publishes an already-persisted unlink change by atomically advancing the
/// accepted State and Change head.
pub fn publish_persisted_unlink_change(
    repository: &Repository,
    persisted: PersistedUnlinkChange,
) -> Result<PublishedUnlinkChange, ChangeError> {
    let accepted = publish_persisted_cas_internal(
        repository,
        &persisted.prepared.unlink.context.accepted,
        persisted.prepared.state_id,
        persisted.prepared.change_revision_id,
        persisted.prepared.change.result_state,
    )?;
    Ok(PublishedUnlinkChange {
        persisted,
        accepted,
    })
}

/// An ephemeral interaction-layer mapping from a draft workflow reference (e.g. `@req-auth`)
/// to its resolved canonical `ElementId` and convenient current-state unique hex prefix.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkflowReferenceResolution {
    /// Ephemeral workflow reference handle name (e.g. `"@req-auth"`).
    pub handle: String,
    /// Convenient reference string that is unique in the accepted state produced by this commit.
    /// Note: `reference` is not guaranteed to remain unique in future accepted states;
    /// the permanent canonical `element_id` must always accompany it.
    pub reference: String,
    /// Permanent canonical identity (UUID).
    pub element_id: ElementId,
}

/// Outcome of committing a draft session, wrapping the published change and any ephemeral
/// workflow reference resolutions derived at publication time.
#[derive(Debug)]
pub struct CommitOutcome {
    /// The published change revision.
    pub published_change: PublishedChange,
    /// Ephemeral workflow reference resolutions derived during publication before draft cleanup.
    pub workflow_reference_resolutions: Vec<WorkflowReferenceResolution>,
}

/// A published change revision.
///
/// Publication only moves `refs/accepted`; the immutable objects were already
/// materialized by persistence (step 1.6). `accepted` is the new head
/// `{ state: S1, change: Some(C1) }`, with `C1.result_state == S1`.
#[derive(Debug)]
pub struct PublishedChange {
    /// The persisted change that was just published.
    pub persisted: PersistedChange,
    /// The new accepted repository head (`state: S1`, `change: Some(C1)`).
    pub accepted: AcceptedRef,
}

/// Publishes an already-persisted change by atomically advancing the accepted
/// State and Change head — **and only if** the repository is still at the
/// accepted ref the change was prepared against.
///
/// The core is a single compare-and-swap:
///
/// ```text
/// expected = persisted.prepared.creation.context.accepted
/// new      = { state: S1, change: Some(C1) }
/// compare_and_swap_accepted(expected, new)
/// ```
///
/// All semantic preparation, validation, encoding, hashing, and persistence
/// already happened before this step, so publication is intentionally trivial.
/// The API requires a [`PersistedChange`] — a raw `PreparedChangeRevision`
/// cannot reach it, so a change cannot be published before its immutable
/// objects exist in the ObjectStore (a compile-time pipeline guarantee).
///
/// Before the CAS, the publication-boundary invariant
/// `prepared.change.result_state == prepared.state_id` is verified fail-fast
/// (construction in 1.5 already guarantees it; this is a defensive check at
/// the point where the Change becomes authoritative). `new.state ==
/// C1.result_state` and `new.change == C1 ObjectId` then hold by construction,
/// because `new` is built from the prepared identities.
///
/// On a CAS conflict the accepted ref is left as the concurrent winner and
/// this change's objects remain stored but unreferenced — that is the intended
/// concurrency outcome, not corruption, and nothing is rolled back. The
/// repository-open integrity layer independently verifies the persisted
/// relationship later.
pub fn publish_persisted_change(
    repository: &Repository,
    persisted: PersistedChange,
) -> Result<PublishedChange, ChangeError> {
    let prepared = &persisted.prepared;

    // Critical publication-boundary invariant: the ChangeRevision's result
    // state must be exactly the prepared SemanticState S1. Construction (1.5)
    // and persistence (1.6) guarantee this by construction; this cheap check
    // runs at the point where the repository is about to make the Change
    // authoritative.
    if prepared.change.result_state != prepared.state_id {
        return Err(ChangeError::PublicationStateMismatch {
            expected: prepared.state_id,
            actual: prepared.change.result_state,
        });
    }

    // expected: the accepted ref the change was prepared against.
    // new: S1 + C1, built from the prepared identities, so by construction
    // new.state == C1.result_state and new.change == C1 ObjectId.
    let expected = &prepared.creation.context.accepted;
    let new = AcceptedRef {
        state: prepared.state_id,
        change: Some(prepared.change_revision_id),
    };

    match repository
        .ref_store()
        .compare_and_swap_accepted(expected, &new)
    {
        Ok(()) => Ok(PublishedChange {
            persisted,
            accepted: new,
        }),
        // The accepted head moved since preparation: surface the domain-level
        // conflict. The losing change's objects remain stored, unreferenced.
        Err(RefStoreError::Conflict) => Err(ChangeError::Conflict),
        Err(e) => Err(ChangeError::RefStore(e)),
    }
}

fn identity_mismatch(kind: ObjectKind, expected: ObjectId, actual: ObjectId) -> ChangeError {
    ChangeError::PersistenceIdentityMismatch {
        kind,
        expected,
        actual,
    }
}

/// Sorts property keys into canonical order (bytewise comparison of their full
/// deterministic CBOR encodings, RFC 8949 §4.2.1) and rejects duplicate keys.
///
/// This *establishes* the canonical representation from possibly-unordered
/// application input; it is distinct from `canonical_bytes()` refusing to
/// repair an already-constructed canonical object.
fn normalize_properties(
    properties: Vec<(String, PropertyValue)>,
) -> Result<Vec<(String, PropertyValue)>, ChangeError> {
    let mut props = properties.into_iter().collect::<Vec<_>>();
    props.sort_by(|a, b| cmp_encoded_text(&a.0, &b.0));
    for pair in props.windows(2) {
        if cmp_encoded_text(&pair[0].0, &pair[1].0) == Ordering::Equal {
            return Err(ChangeError::DuplicatePropertyKey(pair[1].0.clone()));
        }
    }
    Ok(props)
}

/// Overlays an update **patch** onto a base property set.
///
/// The patch is the subset of properties to change (`operations.md`): keys
/// present in the patch replace the base value, new keys are added, and all
/// other (unspecified) base properties are preserved. The patch is normalized
/// first (canonical order + duplicate-key rejection, via [`normalize_properties`]),
/// then the merged result is re-canonicalized by encoded-key order.
fn merge_property_patch(
    base: &[(String, PropertyValue)],
    patch: Vec<(String, PropertyValue)>,
) -> Result<Vec<(String, PropertyValue)>, ChangeError> {
    let patch = normalize_properties(patch)?;
    let mut merged = base.to_vec();
    for (key, value) in patch {
        if let Some(slot) = merged.iter_mut().find(|(k, _)| *k == key) {
            slot.1 = value;
        } else {
            merged.push((key, value));
        }
    }
    merged.sort_by(|a, b| cmp_encoded_text(&a.0, &b.0));
    Ok(merged)
}

use crate::repository::session::{
    DraftSession, DraftSessionState, abort_draft_session, mark_draft_session_stale,
    read_draft_session, write_draft_session_atomic,
};

/// Input variants for staging a semantic mutation operation into a draft change session.
#[derive(Debug, Clone)]
pub enum StagedOperationInput {
    /// Create a new knowledge element.
    CreateElement(CreateElementInput),
    /// Update an existing knowledge element.
    UpdateElement(UpdateElementInput),
    /// Deprecate an existing knowledge element.
    DeprecateElement(DeprecateElementInput),
    /// Supersede an existing knowledge element with a replacement element.
    SupersedeElement(SupersedeElementInput),
    /// Link two knowledge elements with a relationship.
    LinkElement(LinkElementInput),
    /// Unlink an existing relationship.
    UnlinkElement(UnlinkElementInput),
    /// Re-baseline an artifact's accountability relationships.
    AccountArtifact(AccountArtifactInput),
    /// Move the repository to a newer version of its ontology.
    AdoptOntologyVersion(AdoptOntologyVersionInput),
}

/// Stages one mutation operation in memory onto the working candidate of an open draft change session without persisting to disk.
pub fn stage_operation_in_memory(
    repository: &Repository,
    session: &mut DraftSession,
    input: StagedOperationInput,
) -> Result<Operation, ChangeError> {
    if session.status == DraftSessionState::Stale {
        return Err(ChangeError::Conflict);
    }

    let adopting = matches!(input, StagedOperationInput::AdoptOntologyVersion(_));
    let has_adoption = session
        .operations
        .iter()
        .any(|op| matches!(op, Operation::AdoptOntologyVersion { .. }));
    if has_adoption || (adopting && !session.operations.is_empty()) {
        return Err(ChangeError::Precondition(
            PreconditionError::OntologyAdoptionNotSole,
        ));
    }

    let store = repository.object_store();
    let ontology_bytes = store.get(session.working_state.ontology_version)?;
    let ontology_canonical = decode_canonical(&ontology_bytes)?;
    let ontology = match ontology_canonical.payload {
        CanonicalPayload::OntologyVersion(o) => o,
        _ => {
            return Err(ChangeError::UnexpectedObjectKind {
                expected: ObjectKind::OntologyVersion,
                actual: ontology_canonical.object_kind(),
            });
        }
    };

    let context = ChangeContext {
        accepted: AcceptedRef {
            state: session.base_state_id,
            change: session.base_change_id,
        },
        base_state_id: session.base_state_id,
        base_state: session.working_state.clone(),
        ontology,
        staged_element_versions: session.staged_element_versions.clone(),
        staged_relationship_versions: session.staged_relationship_versions.clone(),
    };

    let (op, candidate_state) = match input {
        StagedOperationInput::CreateElement(in_val) => {
            let prep = apply_create_element(context, in_val)?;
            let ont = validate_create_element_ontology(prep)?;
            let val = validate_create_element_invariants(ont)?;
            session
                .staged_element_versions
                .push(val.prepared.element.clone());
            let op = Operation::CreateElement {
                new_version: val.prepared.element_version_id,
            };
            (op, val.prepared.candidate_state)
        }
        StagedOperationInput::UpdateElement(in_val) => {
            let prep = apply_update_element(repository, context, in_val)?;
            let ont = validate_update_element_ontology(prep)?;
            let val = validate_update_element_invariants(ont)?;
            session
                .staged_element_versions
                .push(val.prepared.element.clone());
            let op = Operation::UpdateElement {
                element_id: val.prepared.element.element_id,
                expected_version: val.prepared.previous_version_id,
                new_version: val.prepared.element_version_id,
            };
            (op, val.prepared.candidate_state)
        }
        StagedOperationInput::DeprecateElement(in_val) => {
            let prep = apply_deprecate_element(repository, context, in_val)?;
            let ont = validate_deprecate_element_ontology(prep)?;
            let val = validate_deprecate_element_invariants(ont)?;
            session
                .staged_element_versions
                .push(val.prepared.element.clone());
            let op = Operation::DeprecateElement {
                element_id: val.prepared.element.element_id,
                expected_version: val.prepared.previous_version_id,
                new_version: val.prepared.element_version_id,
            };
            (op, val.prepared.candidate_state)
        }
        StagedOperationInput::SupersedeElement(in_val) => {
            let prep = apply_supersede_element(repository, context, in_val)?;
            let ont = validate_supersede_element_ontology(prep)?;
            let val = validate_supersede_element_invariants(ont)?;
            session
                .staged_element_versions
                .push(val.prepared.existing_element.clone());
            session
                .staged_element_versions
                .push(val.prepared.replacement_element.clone());
            session
                .staged_relationship_versions
                .push(val.prepared.relationship.clone());
            let op = Operation::Supersede {
                existing_element: val.prepared.existing_element_id,
                expected_existing_version: val.prepared.expected_existing_version,
                replacement_element: val.prepared.replacement_element_id,
                replacement_version: val.prepared.replacement_version_id,
                superseding_relationship: val.prepared.relationship_version_id,
            };
            (op, val.prepared.candidate_state)
        }
        StagedOperationInput::LinkElement(in_val) => {
            let prep = apply_link_element(repository, context, in_val)?;
            let ont = validate_link_element_ontology(prep)?;
            let val = validate_link_element_invariants(ont)?;
            session
                .staged_relationship_versions
                .push(val.prepared.relationship.clone());
            let op = Operation::Link {
                new_relationship_version: val.prepared.relationship_version_id,
            };
            (op, val.prepared.candidate_state)
        }
        StagedOperationInput::UnlinkElement(in_val) => {
            let prep = apply_unlink_element(repository, context, in_val)?;
            let val = validate_unlink_element_invariants(prep)?;
            let op = Operation::Unlink {
                relationship_id: val.prepared.relationship_id,
                expected_version: val.prepared.expected_version,
            };
            (op, val.prepared.candidate_state)
        }
        StagedOperationInput::AccountArtifact(in_val) => {
            let prep = apply_account_artifact(repository, context, in_val)?;
            let ont = validate_account_artifact_ontology(prep)?;
            let val = validate_account_artifact_invariants(ont)?;
            let op = Operation::AccountArtifact {
                artifact_id: val.prepared.artifact_id,
                reconciliations: val.prepared.reconciliations.clone(),
            };
            (op, val.prepared.candidate_state)
        }
        StagedOperationInput::AdoptOntologyVersion(in_val) => {
            let candidate = apply_adopt_ontology_version(store, &context, &in_val)?;
            let op = Operation::AdoptOntologyVersion {
                expected_ontology_version: in_val.expected_ontology_version,
                new_ontology_version: in_val.new_ontology_version,
            };
            (op, candidate)
        }
    };

    session.operations.push(op.clone());
    session.working_state = candidate_state;
    Ok(op)
}

/// Stages one mutation operation onto the working candidate of an open draft change session and persists to disk.
pub fn stage_operation_into_session(
    repository: &Repository,
    session: &mut DraftSession,
    input: StagedOperationInput,
) -> Result<Operation, ChangeError> {
    let op = stage_operation_in_memory(repository, session, input)?;
    write_draft_session_atomic(repository.root_dir(), session).map_err(|e| {
        ChangeError::RefStore(crate::repository::ref_store::RefStoreError::Parse(
            e.to_string(),
        ))
    })?;

    Ok(op)
}

/// Atomically stages an ordered batch of mutation operations into an open draft change session.
///
/// ENFORCES ATOMIC BATCH ROLLBACK INVARIANT:
/// If operation k (0 <= k < M) in `inputs` fails validation or precondition check:
/// 1. Memory working state and staged objects roll back to pre-batch session.
/// 2. `.kat/work/change/session.json` on disk is NEVER modified or written.
/// 3. Returns `Err(ChangeError::BatchStagingFailed)` detailing index k and failing cause.
pub fn stage_batch_operations_into_session(
    repository: &Repository,
    inputs: Vec<StagedOperationInput>,
) -> Result<(Vec<Operation>, DraftSession), ChangeError> {
    let root = repository.root_dir();
    let original_session = read_draft_session(root).map_err(draft_read_error)?;

    if original_session.status == DraftSessionState::Stale {
        return Err(ChangeError::Conflict);
    }

    let mut working_session = original_session.clone();
    let mut staged_ops = Vec::new();

    for (index, input) in inputs.into_iter().enumerate() {
        let op = match stage_operation_in_memory(repository, &mut working_session, input) {
            Ok(op) => op,
            Err(ChangeError::Precondition(PreconditionError::NoEffectiveChange)) => {
                // Ignore no-op operations
                continue;
            }
            Err(err) => {
                // Atomic rollback: original_session remains unchanged, session.json on disk is untouched.
                return Err(ChangeError::BatchStagingFailed {
                    index,
                    cause: err.to_string(),
                });
            }
        };
        staged_ops.push(op);
    }

    // Persist only after ALL operations in the batch have succeeded.
    write_draft_session_atomic(root, &working_session).map_err(|e| {
        ChangeError::RefStore(crate::repository::ref_store::RefStoreError::Parse(
            e.to_string(),
        ))
    })?;

    Ok((staged_ops, working_session))
}

/// Commits an in-memory session directly to the repository via atomic CAS without touching disk draft files.
pub fn commit_session_direct(
    repository: &Repository,
    session: &DraftSession,
) -> Result<CommitOutcome, ChangeError> {
    if session.status == DraftSessionState::Stale {
        return Err(ChangeError::Conflict);
    }

    let current_accepted = repository
        .ref_store()
        .read_accepted()
        .map_err(ChangeError::RefStore)?;

    if current_accepted.state != session.base_state_id {
        return Err(ChangeError::Conflict);
    }

    if session.operations.is_empty() {
        return Err(ChangeError::Precondition(
            PreconditionError::EmptyDraftCommit,
        ));
    }

    if session.operations.len() > 1
        && session
            .operations
            .iter()
            .any(|op| matches!(op, Operation::AdoptOntologyVersion { .. }))
    {
        return Err(ChangeError::Precondition(
            PreconditionError::OntologyAdoptionNotSole,
        ));
    }

    let store = repository.object_store();

    // Whole-candidate validation preview
    let report = crate::repository::validation::repository::validate_repository_state(
        store,
        &session.working_state,
        &session.staged_element_versions,
        &session.staged_relationship_versions,
    )?;
    if !report.violations.is_empty() {
        return Err(ChangeError::Validation(report.violations));
    }

    // Derive publication workflow reference resolutions
    let mut workflow_reference_resolutions = Vec::new();
    for binding in &session.workflow_references {
        let reference = crate::repository::resolve::shortest_unique_element_prefix(
            &session.working_state,
            binding.target_element_id,
        );
        workflow_reference_resolutions.push(WorkflowReferenceResolution {
            handle: binding.handle.clone(),
            reference,
            element_id: binding.target_element_id,
        });
    }
    workflow_reference_resolutions.sort_by(|a, b| a.handle.cmp(&b.handle));

    // Materialize all staged element versions
    for ev in &session.staged_element_versions {
        let obj = CanonicalObject {
            payload: CanonicalPayload::KnowledgeElementVersion(ev.clone()),
        };
        let bytes = canonical_bytes(&obj)?;
        store.put(&bytes)?;
    }

    // Materialize all staged relationship versions
    for rv in &session.staged_relationship_versions {
        let obj = CanonicalObject {
            payload: CanonicalPayload::RelationshipVersion(rv.clone()),
        };
        let bytes = canonical_bytes(&obj)?;
        store.put(&bytes)?;
    }

    // Materialize candidate SemanticState
    let state_obj = CanonicalObject {
        payload: CanonicalPayload::SemanticState(session.working_state.clone()),
    };
    let state_bytes = canonical_bytes(&state_obj)?;
    let result_state_id = store.put(&state_bytes)?;

    // Construct single ChangeRevision
    let change_id = ChangeId::new();
    let change_revision = ChangeRevision {
        change_id,
        result_state: result_state_id,
        base_states: vec![session.base_state_id],
        dependencies: current_accepted.change.into_iter().collect(),
        description: session.description.clone(),
        operations: session.operations.clone(),
    };

    let change_obj = CanonicalObject {
        payload: CanonicalPayload::ChangeRevision(change_revision.clone()),
    };
    let change_bytes = canonical_bytes(&change_obj)?;
    let change_revision_id = store.put(&change_bytes)?;

    // Perform atomic CAS
    let new_accepted = AcceptedRef {
        state: result_state_id,
        change: Some(change_revision_id),
    };

    match repository
        .ref_store()
        .compare_and_swap_accepted(&current_accepted, &new_accepted)
    {
        Ok(()) => {
            let ontology_bytes = store.get(session.working_state.ontology_version)?;
            let ontology_canonical = decode_canonical(&ontology_bytes)?;
            let ontology = match ontology_canonical.payload {
                CanonicalPayload::OntologyVersion(o) => o,
                _ => unreachable!(),
            };

            let dummy_creation = PreparedElementCreation {
                context: ChangeContext {
                    accepted: current_accepted,
                    base_state_id: session.base_state_id,
                    base_state: session.working_state.clone(),
                    ontology,
                    staged_element_versions: session.staged_element_versions.clone(),
                    staged_relationship_versions: session.staged_relationship_versions.clone(),
                },
                element: KnowledgeElementVersion {
                    element_id: ElementId::from_uuid(uuid::Uuid::nil()),
                    type_id: "kat.core/requirement".into(),
                    lifecycle: crate::domain::element::Lifecycle::Active,
                    properties: vec![],
                },
                element_version_id: result_state_id,
                candidate_state: session.working_state.clone(),
            };

            let prepared = PreparedChangeRevision {
                creation: dummy_creation,
                state_id: result_state_id,
                change_revision_id,
                change: change_revision,
            };

            let persisted = PersistedChange { prepared };

            let published_change = PublishedChange {
                persisted,
                accepted: new_accepted,
            };

            Ok(CommitOutcome {
                published_change,
                workflow_reference_resolutions,
            })
        }
        Err(RefStoreError::Conflict) => Err(ChangeError::Conflict),
        Err(e) => Err(ChangeError::RefStore(e)),
    }
}

/// Commits an open draft change session, performing whole-candidate validation,
/// materializing canonical objects, and publishing via atomic CAS.
/// Only a missing session file means "no draft"; an unreadable one must surface.
fn draft_read_error(error: crate::repository::session::DraftSessionError) -> ChangeError {
    match error {
        crate::repository::session::DraftSessionError::NotFound => {
            ChangeError::Precondition(PreconditionError::DraftNotFound)
        }
        other => ChangeError::RefStore(crate::repository::ref_store::RefStoreError::Parse(
            other.to_string(),
        )),
    }
}

pub fn commit_draft_session(repository: &Repository) -> Result<CommitOutcome, ChangeError> {
    let root = repository.root_dir();
    let session = read_draft_session(root).map_err(draft_read_error)?;

    match commit_session_direct(repository, &session) {
        Ok(outcome) => {
            let _ = abort_draft_session(root);
            Ok(outcome)
        }
        Err(ChangeError::Conflict) => {
            let _ = mark_draft_session_stale(root);
            Err(ChangeError::Conflict)
        }
        Err(e) => Err(e),
    }
}

/// Publishes a single operation directly as a standalone ChangeRevision without disk draft session files.
pub fn publish_single_operation(
    repository: &Repository,
    input: StagedOperationInput,
    description: Option<String>,
) -> Result<(Operation, PublishedChange), ChangeError> {
    let context = prepare_change(repository)?;
    let mut session = DraftSession {
        schema_version: crate::repository::session::DRAFT_SESSION_VERSION,
        status: crate::repository::session::DraftSessionState::Open,
        base_state_id: context.base_state_id,
        base_change_id: context.accepted.change,
        created_at: String::new(),
        description,
        operations: Vec::new(),
        staged_element_versions: Vec::new(),
        staged_relationship_versions: Vec::new(),
        working_state: context.base_state,
        workflow_references: Vec::new(),
    };
    let op = stage_operation_in_memory(repository, &mut session, input)?;
    let outcome = commit_session_direct(repository, &session)?;
    Ok((op, outcome.published_change))
}

impl std::fmt::Display for PreconditionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ElementAlreadyExists(e0) => {
                write!(f, "element {e0} already exists in the base state")
            }
            Self::ElementNotFound(e0) => write!(f, "element {e0} not found in the base state"),
            Self::VersionMismatch {
                element_id,
                expected,
                actual,
                ..
            } => write!(
                f,
                "element {element_id} is at version {actual}, but the operation expected {expected}"
            ),
            Self::ElementNotActive(e0) => {
                write!(f, "element {e0} is not active and cannot be updated")
            }
            Self::EmptyUpdate => write!(f, "update contains no properties to change"),
            Self::NoEffectiveChange => write!(
                f,
                "update produces no effective change (the new version is identical to the current version)"
            ),
            Self::RelationshipAlreadyExists(e0) => {
                write!(f, "relationship {e0} already exists in the base state")
            }
            Self::DuplicateRelationshipTriple {
                relationship_type,
                source_element_id,
                target_element_id,
                ..
            } => write!(
                f,
                "relationship of type '{relationship_type}' already exists between source element {source_element_id} and target element {target_element_id} in the base state"
            ),
            Self::RelationshipNotFound(e0) => {
                write!(f, "relationship {e0} was not found in the base state")
            }
            Self::RelationshipVersionMismatch {
                relationship_id,
                expected,
                actual,
                ..
            } => write!(
                f,
                "expected relationship version {expected} for relationship {relationship_id}, but found {actual} in the base state"
            ),
            Self::DraftNotFound => write!(
                f,
                "no open draft change transaction found at .kat/work/change/session.json"
            ),
            Self::InvalidLocator(e0) => {
                write!(
                    f,
                    "invalid locator '{e0}': must be relative and must not start with '.kat' or contain '..'"
                )
            }
            Self::EmptyDraftCommit => write!(
                f,
                "cannot commit a draft change transaction with zero staged operations"
            ),
            Self::RelationshipIdentityMismatch {
                relationship_id,
                version_relationship_id,
                ..
            } => write!(
                f,
                "relationship version object maps to relationship {version_relationship_id}, expected {relationship_id}"
            ),
            Self::NotAnArtifact(e0) => write!(
                f,
                "element {e0} is not an artifact element type ('kat.core/artifact')"
            ),
            Self::NoAccountabilityRelationships(e0) => write!(
                f,
                "artifact {e0} has no active direct accountability relationships ('represents', 'derived-from')"
            ),
            Self::OntologyVersionMismatch { expected, actual } => write!(
                f,
                "the operation expected ontology version {expected}, but the base state uses {actual}"
            ),
            Self::OntologyIdentityMismatch { expected, actual } => write!(
                f,
                "the new ontology version belongs to ontology {actual}, but the repository uses ontology {expected}"
            ),
            Self::OntologyVersionUnchanged => write!(
                f,
                "the new ontology version is identical to the current ontology version"
            ),
            Self::OntologyAdoptionNotSole => write!(
                f,
                "AdoptOntologyVersion must be the only operation in its change"
            ),
            Self::OntologyAdoptionNonConforming { subject, cause } => write!(
                f,
                "the existing state does not conform to the new ontology version: {subject}: {cause}"
            ),
        }
    }
}

impl std::error::Error for PreconditionError {}

impl std::fmt::Display for ChangeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ObjectStore(e0) => write!(f, "object store error: {e0}"),
            Self::Decoding(e0) => write!(f, "decoding error: {e0}"),
            Self::Encoding(e0) => write!(f, "encoding error: {e0}"),
            Self::UnexpectedObjectKind {
                expected, actual, ..
            } => write!(f, "expected object kind {expected}, found {actual}"),
            Self::PersistenceIdentityMismatch {
                kind,
                expected,
                actual,
                ..
            } => write!(
                f,
                "persisted identity mismatch for {kind}: expected {expected}, actual {actual}"
            ),
            Self::Precondition(e0) => write!(f, "precondition violated: {e0}"),
            Self::Ontology(e0) => write!(f, "ontology conformance error: {e0}"),
            Self::Invariant(e0) => write!(f, "invariant violated: {e0}"),
            Self::Validation(violations) => {
                write!(f, "candidate state failed validation:")?;
                for v in violations {
                    write!(f, "\n  - {}", v.message)?;
                }
                Ok(())
            }
            Self::DuplicatePropertyKey(e0) => write!(f, "duplicate property key: {e0}"),
            Self::BatchStagingFailed { index, cause, .. } => {
                write!(f, "batch staging failed at index {index}: {cause}")
            }
            Self::Conflict => write!(
                f,
                "accepted repository state changed since this change was prepared; re-prepare against the new head and retry"
            ),
            Self::RefStore(e0) => write!(f, "ref store error: {e0}"),
            Self::Query(e0) => write!(f, "query error: {e0}"),
            Self::PublicationStateMismatch {
                expected, actual, ..
            } => write!(
                f,
                "cannot publish inconsistent change: result_state {actual} does not match prepared state {expected}"
            ),
        }
    }
}

impl std::error::Error for ChangeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::ObjectStore(err) => Some(err),
            Self::Decoding(err) => Some(err),
            Self::Encoding(err) => Some(err),
            Self::Precondition(err) => Some(err),
            Self::Ontology(err) => Some(err),
            Self::Invariant(err) => Some(err),
            Self::RefStore(err) => Some(err),
            Self::Query(err) => Some(err),
            _ => None,
        }
    }
}

impl From<ObjectStoreError> for ChangeError {
    fn from(err: ObjectStoreError) -> Self {
        Self::ObjectStore(err)
    }
}
impl From<DecodingError> for ChangeError {
    fn from(err: DecodingError) -> Self {
        Self::Decoding(err)
    }
}
impl From<CanonicalStructureError> for ChangeError {
    fn from(err: CanonicalStructureError) -> Self {
        Self::Encoding(err)
    }
}
impl From<PreconditionError> for ChangeError {
    fn from(err: PreconditionError) -> Self {
        Self::Precondition(err)
    }
}
impl From<OntologyError> for ChangeError {
    fn from(err: OntologyError) -> Self {
        Self::Ontology(err)
    }
}
impl From<InvariantError> for ChangeError {
    fn from(err: InvariantError) -> Self {
        Self::Invariant(err)
    }
}
impl From<RefStoreError> for ChangeError {
    fn from(err: RefStoreError) -> Self {
        Self::RefStore(err)
    }
}
impl From<crate::repository::query::QueryError> for ChangeError {
    fn from(err: crate::repository::query::QueryError) -> Self {
        Self::Query(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::identity::{ElementId, OntologyId};
    use crate::domain::state::ElementStateEntry;
    use crate::encoding::canonical_object_id;
    use crate::encoding::object::{CanonicalObject, CanonicalPayload};
    use crate::encoding::validate::CanonicalValidate;
    use crate::repository::init::{init_repository, initial_core_ontology};
    use crate::repository::open::open_repository;
    use uuid::Uuid;

    fn element_id(n: u128) -> ElementId {
        ElementId::from_uuid(Uuid::from_u128(n))
    }

    fn object_id(n: u8) -> ObjectId {
        ObjectId::from_bytes([n; 32])
    }

    /// A `ChangeContext` over a manually constructed base state. `accepted`
    /// references `object_id(1)`; the base state's `ontology_version` is `object_id(2)`.
    fn context_with_base(elements: Vec<ElementStateEntry>) -> ChangeContext {
        context_with_parts(
            elements,
            initial_core_ontology(OntologyId::from_uuid(Uuid::nil())),
        )
    }

    /// A `ChangeContext` whose active ontology is `ontology` (the authoritative,
    /// base-state-referenced ontology for validation, not a global core).
    fn context_with_parts(
        elements: Vec<ElementStateEntry>,
        ontology: OntologyVersion,
    ) -> ChangeContext {
        let base_state = SemanticState {
            ontology_version: object_id(2),
            elements,
            relationships: vec![],
        };
        ChangeContext {
            accepted: AcceptedRef {
                state: object_id(1),
                change: None,
            },
            base_state_id: object_id(1),
            base_state,
            ontology,
            staged_element_versions: Vec::new(),
            staged_relationship_versions: Vec::new(),
        }
    }

    fn input(
        id: u128,
        type_id: &str,
        properties: Vec<(&str, PropertyValue)>,
    ) -> CreateElementInput {
        CreateElementInput {
            element_id: element_id(id),
            type_id: type_id.to_string(),
            properties: properties
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
        }
    }

    #[test]
    fn prepare_change_unit_loads_context() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let init = init_repository(root).unwrap();

        let repo = open_repository(root).unwrap();
        let context = prepare_change(&repo).unwrap();

        assert_eq!(context.accepted.state, init.state);
        assert_eq!(context.accepted.change, None);
        assert_eq!(context.base_state_id, init.state);
        assert_eq!(context.base_state.ontology_version, init.ontology);
        assert!(context.base_state.elements.is_empty());
        assert!(context.base_state.relationships.is_empty());
        assert_eq!(context.ontology.element_types.len(), 7);
        assert_eq!(context.ontology.relationship_types.len(), 11);
    }

    #[test]
    fn create_builds_active_element_with_canonical_properties_and_identity() {
        let context = context_with_base(vec![]);
        // Deliberately unordered application input.
        let prepared = apply_create_element(
            context,
            input(
                7,
                "kat.core/requirement",
                vec![
                    ("description", PropertyValue::Text("A requirement".into())),
                    ("title", PropertyValue::Text("The title".into())),
                ],
            ),
        )
        .unwrap();

        // Active lifecycle, supplied identity, supplied type.
        assert_eq!(prepared.element.lifecycle, Lifecycle::Active);
        assert_eq!(prepared.element.element_id, element_id(7));
        assert_eq!(prepared.element.type_id, "kat.core/requirement");

        // Properties canonicalized into canonical key order.
        let keys: Vec<&str> = prepared
            .element
            .properties
            .iter()
            .map(|(k, _)| k.as_str())
            .collect();
        assert_eq!(keys, ["title", "description"]);

        // Content identity equals the independent encode-then-hash.
        let expected_id = canonical_object_id(&CanonicalObject {
            payload: CanonicalPayload::KnowledgeElementVersion(prepared.element.clone()),
        })
        .unwrap();
        assert_eq!(prepared.element_version_id, expected_id);

        // Candidate SemanticState: ontology unchanged, relationships unchanged,
        // exactly one element mapping E7 -> V1.
        assert_eq!(prepared.candidate_state.ontology_version, object_id(2));
        assert!(prepared.candidate_state.relationships.is_empty());
        assert_eq!(
            prepared.candidate_state.elements,
            vec![ElementStateEntry {
                element_id: element_id(7),
                version: expected_id,
            }]
        );

        // Base state and accepted ref untouched (no mutation, no publication).
        assert!(prepared.context.base_state.elements.is_empty());
        assert_eq!(prepared.context.accepted.change, None);
    }

    #[test]
    fn create_rejects_when_element_id_already_in_base_state() {
        let base = vec![ElementStateEntry {
            element_id: element_id(9),
            version: object_id(5),
        }];
        let context = context_with_base(base);

        let err = apply_create_element(
            context,
            input(
                9,
                "kat.core/requirement",
                vec![("title", PropertyValue::Text("dup".into()))],
            ),
        )
        .unwrap_err();

        assert!(matches!(
            err,
            ChangeError::Precondition(PreconditionError::ElementAlreadyExists(id)) if id == element_id(9)
        ));
    }

    #[test]
    fn create_rejects_duplicate_property_key() {
        let context = context_with_base(vec![]);
        let err = apply_create_element(
            context,
            input(
                1,
                "kat.core/requirement",
                vec![
                    ("title", PropertyValue::Text("a".into())),
                    ("title", PropertyValue::Text("b".into())),
                ],
            ),
        )
        .unwrap_err();
        assert!(matches!(err, ChangeError::DuplicatePropertyKey(k) if k == "title"));
    }

    #[test]
    fn create_accepts_unknown_type_at_step_1_2() {
        // No ontology conformance yet (that is step 1.3); a bogus type reaches
        // the candidate successfully at 1.2, proving the layers are independent.
        let context = context_with_base(vec![]);
        let prepared =
            apply_create_element(context, input(4, "kat.core/not-a-real-type", vec![])).unwrap();
        assert_eq!(prepared.element.type_id, "kat.core/not-a-real-type");
    }

    #[test]
    fn create_inserts_into_nonempty_base_keeping_canonical_order() {
        // Base: E1 and E3 present; creating E2 must land between them.
        let base = vec![
            ElementStateEntry {
                element_id: element_id(1),
                version: object_id(1),
            },
            ElementStateEntry {
                element_id: element_id(3),
                version: object_id(3),
            },
        ];
        let context = context_with_base(base);
        let prepared =
            apply_create_element(context, input(2, "kat.core/requirement", vec![])).unwrap();

        let ids: Vec<u128> = prepared
            .candidate_state
            .elements
            .iter()
            .map(|e| e.element_id.as_uuid().as_u128())
            .collect();
        assert_eq!(ids, [1, 2, 3]);

        // Candidate is structurally canonical: sorted and unique.
        prepared
            .candidate_state
            .validate_canonical_structure()
            .unwrap();
    }

    #[test]
    fn ontology_validation_accepts_known_core_types() {
        for (type_id, id) in [
            ("kat.core/requirement", 1),
            ("kat.core/constraint", 2),
            ("kat.core/implementation", 3),
        ] {
            let prepared =
                apply_create_element(context_with_base(vec![]), input(id, type_id, vec![]))
                    .unwrap();
            let validated = validate_create_element_ontology(prepared).unwrap();
            assert_eq!(validated.element.type_id, type_id);
        }
    }

    #[test]
    fn ontology_validation_rejects_unknown_type() {
        let prepared = apply_create_element(
            context_with_base(vec![]),
            input(9, "kat.core/not-a-real-type", vec![]),
        )
        .unwrap();

        let err = validate_create_element_ontology(prepared).unwrap_err();
        assert!(matches!(
            err,
            ChangeError::Ontology(OntologyError::UnknownElementType(t))
                if t == "kat.core/not-a-real-type"
        ));
    }

    #[test]
    fn ontology_validation_uses_the_base_ontology_not_a_global_core() {
        // A custom authoritative ontology defining only "constraint" — no
        // "requirement". The context's loaded ontology must decide, not a
        // hardcoded core.
        let custom = crate::domain::ontology::OntologyVersion {
            ontology_id: OntologyId::from_uuid(Uuid::from_u128(99)),
            element_types: vec![crate::domain::ontology::ElementTypeDefinition {
                type_id: "kat.core/constraint".into(),
                name: "Constraint".into(),
            }],
            relationship_types: vec![],
        };

        // "requirement" is not in the authoritative (base) ontology -> rejected.
        let prepared = apply_create_element(
            ChangeContext {
                ontology: custom.clone(),
                ..context_with_base(vec![])
            },
            input(2, "kat.core/requirement", vec![]),
        )
        .unwrap();
        let err = validate_create_element_ontology(prepared).unwrap_err();
        assert!(matches!(
            err,
            ChangeError::Ontology(OntologyError::UnknownElementType(t))
                if t == "kat.core/requirement"
        ));
    }

    #[test]
    fn ontology_validation_does_not_mutate_the_prepared_creation() {
        let prepared = apply_create_element(
            context_with_base(vec![]),
            input(7, "kat.core/requirement", vec![]),
        )
        .unwrap();
        let element_before = prepared.element.clone();
        let candidate_before = prepared.candidate_state.clone();
        let context_before_ontology = prepared.context.ontology.clone();

        let validated = validate_create_element_ontology(prepared).unwrap();

        assert_eq!(validated.element, element_before);
        assert_eq!(validated.candidate_state, candidate_before);
        assert_eq!(validated.context.ontology, context_before_ontology);
    }

    #[test]
    fn prepare_change_revision_first_change_has_no_dependencies() {
        let context = context_with_base(vec![]);
        let validated = validate_create_element_invariants(
            validate_create_element_ontology(
                apply_create_element(context, input(5, "kat.core/requirement", vec![])).unwrap(),
            )
            .unwrap(),
        )
        .unwrap();

        let change_id = crate::domain::identity::ChangeId::from_uuid(Uuid::from_u128(7));
        let revision = prepare_change_revision(validated, change_id, None).unwrap();

        // First Change: accepted.change == none -> dependencies == [].
        assert_eq!(revision.change.base_states, vec![object_id(1)]);
        assert!(revision.change.dependencies.is_empty());
        assert_eq!(revision.change.description, None);
        assert_eq!(revision.change.change_id, change_id);
        assert!(matches!(
            &revision.change.operations[0],
            Operation::CreateElement { new_version } if *new_version == revision.creation.element_version_id
        ));
        assert_eq!(revision.change.result_state, revision.state_id);
    }

    #[test]
    fn prepare_change_revision_records_accepted_change_head_as_dependency() {
        // A later Change: the accepted head is Some(Cn) -> dependencies == [Cn].
        let previous = object_id(50);
        let context = ChangeContext {
            accepted: AcceptedRef {
                state: object_id(1),
                change: Some(previous),
            },
            ..context_with_base(vec![])
        };
        let validated = validate_create_element_invariants(
            validate_create_element_ontology(
                apply_create_element(context, input(6, "kat.core/requirement", vec![])).unwrap(),
            )
            .unwrap(),
        )
        .unwrap();

        let change_id = crate::domain::identity::ChangeId::from_uuid(Uuid::from_u128(8));
        let revision = prepare_change_revision(validated, change_id, None).unwrap();

        assert_eq!(revision.change.dependencies, vec![previous]);
        assert_eq!(revision.change.base_states, vec![object_id(1)]);
    }

    #[test]
    fn prepare_change_revision_preserves_supplied_description() {
        let context = context_with_base(vec![]);
        let validated = validate_create_element_invariants(
            validate_create_element_ontology(
                apply_create_element(context, input(9, "kat.core/requirement", vec![])).unwrap(),
            )
            .unwrap(),
        )
        .unwrap();

        let change_id = crate::domain::identity::ChangeId::from_uuid(Uuid::from_u128(9));
        let revision =
            prepare_change_revision(validated, change_id, Some("create requirement".to_string()))
                .unwrap();
        assert_eq!(
            revision.change.description.as_deref(),
            Some("create requirement")
        );
    }

    #[test]
    fn atomic_batch_staging_rollback_preserves_session_json_byte_for_byte() {
        let temp = tempfile::tempdir().unwrap();
        crate::repository::init::init_repository(temp.path()).unwrap();
        let repository = crate::repository::open::open_repository(temp.path()).unwrap();
        let _session = crate::repository::session::begin_draft_session(
            &repository,
            Some("batch test".to_string()),
        )
        .unwrap();

        let session_path = crate::repository::session::draft_session_path(temp.path());
        let pre_batch_bytes = std::fs::read(&session_path).unwrap();

        let valid_op =
            StagedOperationInput::CreateElement(input(10, "kat.core/requirement", vec![]));
        let invalid_op =
            StagedOperationInput::CreateElement(input(11, "invalid.type/unknown", vec![]));

        // Batch with operation 0 valid, operation 1 invalid -> batch fails
        let err = stage_batch_operations_into_session(&repository, vec![valid_op, invalid_op])
            .unwrap_err();

        assert!(matches!(
            err,
            ChangeError::BatchStagingFailed { index: 1, .. }
        ));

        // Milestone 3 Invariant Verification: session.json on disk remains byte-for-byte identical to pre-batch
        let post_batch_bytes = std::fs::read(&session_path).unwrap();
        assert_eq!(pre_batch_bytes, post_batch_bytes);
    }
}
