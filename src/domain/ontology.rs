//! Ontology versions (see `spec/canonical-format.cddl`, `ontology-version`).

use crate::domain::identity::OntologyId;

/// One immutable version of the repository ontology.
///
/// Element and relationship type definitions are ordered vectors (matching
/// the canonical sorted-array form), not sets or maps, so that malformed
/// input such as unsorted or duplicate definitions remains observable to the
/// canonical validator.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct OntologyVersion {
    /// Stable identity of the ontology, unchanged across versions.
    pub ontology_id: OntologyId,
    /// Available knowledge element types, canonically sorted by `type_id`.
    pub element_types: Vec<ElementTypeDefinition>,
    /// Available relationship types, canonically sorted by `type_id`.
    pub relationship_types: Vec<RelationshipTypeDefinition>,
}

/// Definition of one knowledge element type.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct ElementTypeDefinition {
    /// Stable textual type identifier (e.g. `kat.core/requirement`).
    pub type_id: String,
    /// Human-readable name.
    pub name: String,
}

/// Definition of one relationship type.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct RelationshipTypeDefinition {
    /// Stable textual relationship identifier (e.g. `kat.core/addresses`).
    pub type_id: String,
    /// Human-readable name.
    pub name: String,
    /// Allowed source element types, canonically sorted, unique.
    pub allowed_source_types: Vec<String>,
    /// Allowed target element types, canonically sorted, unique.
    pub allowed_target_types: Vec<String>,
}

/// Differences between two versions of an ontology, as type identifiers.
///
/// Changed relationship types carry a short description of what changed
/// (name, allowed sources, allowed targets).
#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize)]
pub struct OntologyDiff {
    pub added_element_types: Vec<String>,
    pub changed_element_types: Vec<String>,
    pub removed_element_types: Vec<String>,
    pub added_relationship_types: Vec<String>,
    pub changed_relationship_types: Vec<String>,
    pub removed_relationship_types: Vec<String>,
}

impl OntologyDiff {
    /// Computes what `new` adds, changes, and removes relative to `old`.
    pub fn between(old: &OntologyVersion, new: &OntologyVersion) -> Self {
        let mut diff = Self::default();
        for t in &new.element_types {
            match old.element_types.iter().find(|o| o.type_id == t.type_id) {
                None => diff.added_element_types.push(t.type_id.clone()),
                Some(o) if o.name != t.name => diff.changed_element_types.push(format!(
                    "{}: name \"{}\" -> \"{}\"",
                    t.type_id, o.name, t.name
                )),
                Some(_) => {}
            }
        }
        for o in &old.element_types {
            if !new.element_types.iter().any(|t| t.type_id == o.type_id) {
                diff.removed_element_types.push(o.type_id.clone());
            }
        }
        for t in &new.relationship_types {
            let Some(o) = old
                .relationship_types
                .iter()
                .find(|o| o.type_id == t.type_id)
            else {
                diff.added_relationship_types.push(t.type_id.clone());
                continue;
            };
            let mut parts = Vec::new();
            if o.name != t.name {
                parts.push(format!("name \"{}\" -> \"{}\"", o.name, t.name));
            }
            for (label, old_list, new_list) in [
                ("sources", &o.allowed_source_types, &t.allowed_source_types),
                ("targets", &o.allowed_target_types, &t.allowed_target_types),
            ] {
                let delta: Vec<String> = new_list
                    .iter()
                    .filter(|x| !old_list.contains(x))
                    .map(|x| format!("+{x}"))
                    .chain(
                        old_list
                            .iter()
                            .filter(|x| !new_list.contains(x))
                            .map(|x| format!("-{x}")),
                    )
                    .collect();
                if !delta.is_empty() {
                    parts.push(format!("allowed {label} {}", delta.join(" ")));
                }
            }
            if !parts.is_empty() {
                diff.changed_relationship_types.push(format!(
                    "{}: {}",
                    t.type_id,
                    parts.join("; ")
                ));
            }
        }
        for o in &old.relationship_types {
            if !new
                .relationship_types
                .iter()
                .any(|t| t.type_id == o.type_id)
            {
                diff.removed_relationship_types.push(o.type_id.clone());
            }
        }
        diff
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn ontology(rels: Vec<RelationshipTypeDefinition>) -> OntologyVersion {
        OntologyVersion {
            ontology_id: OntologyId::from_uuid(Uuid::nil()),
            element_types: vec![ElementTypeDefinition {
                type_id: "t/a".into(),
                name: "A".into(),
            }],
            relationship_types: rels,
        }
    }

    fn rel(id: &str, targets: &[&str]) -> RelationshipTypeDefinition {
        RelationshipTypeDefinition {
            type_id: id.into(),
            name: id.into(),
            allowed_source_types: vec!["t/a".into()],
            allowed_target_types: targets.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn diff_reports_added_changed_and_removed_types() {
        let old = ontology(vec![rel("r/keep", &["t/a"]), rel("r/gone", &["t/a"])]);
        let mut new = ontology(vec![rel("r/keep", &["t/a", "t/b"]), rel("r/new", &["t/a"])]);
        new.element_types.push(ElementTypeDefinition {
            type_id: "t/b".into(),
            name: "B".into(),
        });
        let diff = OntologyDiff::between(&old, &new);
        assert_eq!(diff.added_element_types, ["t/b"]);
        assert_eq!(diff.added_relationship_types, ["r/new"]);
        assert_eq!(
            diff.changed_relationship_types,
            ["r/keep: allowed targets +t/b"]
        );
        assert_eq!(diff.removed_relationship_types, ["r/gone"]);
        assert_eq!(OntologyDiff::between(&new, &new), OntologyDiff::default());
    }
}
