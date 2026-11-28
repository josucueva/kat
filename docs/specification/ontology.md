# Ontology

## Purpose

The ontology defines the types of software knowledge represented by KAT and the relationships that may exist between them.

It provides a shared semantic vocabulary for the KAT model.

The ontology defines:

* Knowledge element types
* Relationship types
* Valid source and target types for relationships
* Basic semantic meaning of each relationship

The ontology does not define storage structures, database schemas, programming language types, or architecture-specific concepts.

## Principles

The ontology follows the core principles of KAT.

### Software knowledge is broader than source code

The ontology represents knowledge across different levels of software development, including intent, requirements, constraints, decisions, implementations, artifacts, and validation.

Source code is represented as an Artifact and may represent or derive from semantic Implementation knowledge; it is not itself the authoritative semantic model.

### The specification is authoritative

Intent, requirements, constraints, design decisions, and their relationships form the knowledge that defines the intended software state.

Implementation, artifacts, and validation remain traceable to that authoritative knowledge.

### Knowledge must remain traceable

Relationships are explicit and typed so that knowledge can be followed across different abstraction levels and through software evolution.

### Knowledge must be actionable

Relationships are not only descriptive.

They provide semantic information that can be used by KAT for tracing, impact analysis, validation, explanation, and evolution.

### The ontology is architecture-independent

The core ontology does not assume a particular software architecture, framework, programming language, or deployment model.

Concepts such as Controller, Service, Repository, Port, Adapter, Microservice, or Database are therefore not core KAT element types.

Such concepts may later be represented through extensions to the ontology.

# Knowledge Element

A Knowledge Element is an identifiable unit of software knowledge represented by KAT.

All knowledge elements have a stable identity.

The initial core knowledge element types are:

```text
Knowledge Element

    Intent
    Requirement
    Constraint
    Design Decision
    Implementation
    Artifact
    Validation
```

These types represent different roles within the software knowledge model. They do not define a mandatory development sequence.

# Element Types

## Intent

Intent represents the motivation, purpose, or desired outcome behind software knowledge.

Examples:

```text
Reduce payment failures.

Allow users to authenticate securely.

Provide immediate checkout confirmation.
```

Intent commonly provides the origin for requirements and decisions.

## Requirement

A Requirement describes a capability, behavior, or property that the software is expected to satisfy.

Requirements describe what is expected from the system without requiring a specific implementation.

Examples:

```text
Users must be able to reset their password.

Payments must support refunds.

The API must return a response within an accepted time.
```

## Constraint

A Constraint expresses a semantic restriction, limitation, or condition that restricts possible software states or decisions.

Whether KAT can mechanically verify a restriction depends on whether executable semantics are available.

Examples:

```text
Payment data must not be stored unencrypted.

Checkout must not wait for payment settlement.

The system must comply with a regulatory requirement.
```

A constraint may restrict different kinds of knowledge and is therefore not limited to design decisions.

## Design Decision

A Design Decision represents a chosen approach for addressing requirements or working within constraints.

A decision should preserve both the chosen approach and the reasoning behind it.

Examples:

```text
Use asynchronous payment processing.

Use PostgreSQL for persistence.

Use token-based authentication.
```

## Implementation

Implementation represents the concrete realization of intended software behavior or design.

Implementation is a semantic representation of how software knowledge is realized.

Examples may include:

```text
Payment processing component

Authentication mechanism

Persistence implementation

Refund workflow
```

Implementation is not equivalent to a source file.

One implementation may be represented by multiple artifacts.

## Artifact

An Artifact is a concrete representation, realization, or output associated with software knowledge.

Examples:

```text
Source file

OpenAPI document

Test

Configuration file

Deployment definition

Executable

Documentation
```

Artifacts do not independently define the intended state of the software.

## Validation

Validation represents evidence used to determine whether software knowledge or its realization satisfies expected requirements, constraints, or properties.

A Validation element records validation evidence or a validation result; KAT does not necessarily execute the validation mechanism.

Examples:

```text
Integration test result

Performance measurement

Security analysis

Manual verification
```

The mechanism that produces that evidence, such as a test file, may itself be represented as an Artifact.

# Relationship Types

Relationships are directed and typed.

A relationship has:

```text
Source Element
Relationship Type
Target Element
```

For example:

```text
Intent
    motivates
        Requirement
```

The ontology defines which source and target types are valid for each relationship.

## motivates

Indicates that one knowledge element provides a reason or motivation for another.

Initial valid relationships:

```text
Intent -> Requirement
Intent -> Design Decision
```

Example:

```text
Intent:
Reduce checkout abandonment

    motivates

Requirement:
Checkout must complete without waiting for payment settlement
```

## addresses

Indicates that a Design Decision responds to a Requirement.

Valid relationship:

```text
Design Decision -> Requirement
```

Example:

```text
Design Decision:
Use asynchronous payment processing

    addresses

Requirement:
Checkout must not wait for payment settlement
```

## restricts

Indicates that a Constraint limits the valid possibilities for another knowledge element.

Initial valid relationships:

```text
Constraint -> Requirement
Constraint -> Design Decision
Constraint -> Implementation
```

Example:

```text
Constraint:
Payment information must remain encrypted

    restricts

Implementation:
Payment persistence
```

## guides

Indicates that a Design Decision influences how an Implementation is realized.

Valid relationship:

```text
Design Decision -> Implementation
```

Example:

```text
Design Decision:
Use event-driven payment processing

    guides

Implementation:
Payment processing workflow
```

## realizes

Indicates that an Implementation provides a concrete realization of a Requirement.

Valid relationship:

```text
Implementation -> Requirement
```

Example:

```text
Implementation:
Refund workflow

    realizes

Requirement:
Payments must support refunds
```

`realizes` does not by itself prove that the requirement is correctly satisfied. That determination belongs to validation.

## contributes-to

Indicates that an Implementation delivers part of a Requirement.

Valid relationship:

```text
Implementation -> Requirement
```

Example:

```text
Implementation:
Refund validation step

    contributes-to

Requirement:
Payments must support refunds
```

`contributes-to` is partial progress, not realization. It does not satisfy the requirement's need for a `realizes` path: graph-quality diagnostics continue to report a requirement that has only `contributes-to` links as lacking a realization path.

## represents

Indicates that an Artifact provides a concrete representation of an implementation or validation concept.

Valid relationships:

```text
Artifact -> Implementation
Artifact -> Validation
```

Example:

```text
Artifact:
payment_service.rs

    represents

Implementation:
Payment processing component
```

`represents` asserts that the target `Implementation` or `Validation` concept is concretely materialized by the artifact. For example, a test file artifact can represent its `Validation`.

## derived-from

Indicates that an Artifact originated from, was produced by, or was constrained by software knowledge.

Initial valid relationships:

```text
Artifact -> Requirement
Artifact -> Constraint
Artifact -> Design Decision
Artifact -> Implementation
```

Example:

```text
Artifact:
openapi.yaml

    derived-from

Requirement:
Expose refund operation
```

Unlike `represents`, which links an artifact specifically to the implementation or validation concept it materializes, `derived-from` links an artifact to any knowledge element that informed, constrained, or produced it.

## validates

Indicates that Validation provides evidence about another knowledge element.

Initial valid relationships:

```text
Validation -> Requirement
Validation -> Constraint
Validation -> Implementation
```

Example:

```text
Validation:
Refund integration test result

    validates

Requirement:
Payments must support refunds
```

## depends-on

Indicates that one knowledge element requires another for its meaning or realization.

Initial valid relationship:

```text
Implementation -> Implementation
```

Example:

```text
Refund Processing
    depends-on
Payment Provider Integration
```

Additional valid source and target combinations may be introduced when justified by the domain model.

## supersedes

Indicates that one knowledge element replaces another while preserving historical traceability.

`supersedes` is an evolution relationship. It preserves explicit replacement history between knowledge elements and is not treated as a current-impact dependency.

Initial valid relationship:

```text
Design Decision -> Design Decision
```

Example:

```text
Design Decision:
Use gRPC

    supersedes

Design Decision:
Use REST
```

The relationship may later be generalized to additional knowledge element types if their lifecycle requires explicit supersession.

# Relationship Direction

Relationship direction follows the semantic meaning of the relationship.

For example:

```text
Intent
    motivates
        Requirement
```

and:

```text
Design Decision
    addresses
        Requirement
```

Relationship direction and query traversal direction are distinct concepts.

KAT queries may traverse a relationship in its canonical direction, the reverse direction, or exclude it entirely according to query-specific traversal policies defined by `operations.md`.

# Relationship Conformance

A relationship conforms to the core ontology when:

* Its relationship type is defined in the ontology.
* Its source element type is allowed for that relationship type.
* Its target element type is allowed for that relationship type.
* Any relationship-type-specific ontology constraints are satisfied.

For example:

```text
Intent -> motivates -> Requirement
```

conforms to the ontology, while:

```text
Artifact -> motivates -> Requirement
```

does not conform to the core ontology.

# Extensibility

The core ontology defines only concepts that are broadly applicable to software systems.

Architecture-specific or technology-specific concepts should be introduced through extensions rather than added directly to the core ontology.

An extension may introduce architecture-specific element types such as:

```text
app/service
app/controller
app/repository
app/adapter
```

Or for another architecture:

```text
app/process
app/actor
app/message-handler
```

Both can use the same core KAT semantics without requiring KAT itself to assume either architecture.

Extensions may add element and relationship types, but must not redefine the meaning or protocol identity of existing `kat.core/*` types.

# Evolution

The ontology describes the vocabulary used by the semantic model.

Changes to software knowledge operate on instances of ontology types and relationships.

For example:

```text
Create Requirement

Create Design Decision

Link:
Design Decision
    addresses
Requirement
```

The change model determines how those operations evolve the semantic state.

The ontology determines whether the resulting elements and relationships are semantically valid.

## Adopting a newer ontology version

An existing repository does not change ontology version implicitly. The `AdoptOntologyVersion` operation (see `operations.md`) moves the accepted state to another `OntologyVersion` of the same ontology identity, and is accepted only when every existing element and relationship conforms to the new version. `kat ontology upgrade` adopts the core ontology defined by the running KAT release.

# Initial Core Ontology Summary

The initial ontology can be summarized as:

```text
Intent
    motivates
        Requirement

Intent
    motivates
        Design Decision

Design Decision
    addresses
        Requirement

Constraint
    restricts
        Requirement

Constraint
    restricts
        Design Decision

Constraint
    restricts
        Implementation

Design Decision
    guides
        Implementation

Implementation
    realizes
        Requirement

Implementation
    contributes-to
        Requirement

Artifact
    represents
        Implementation
        Validation

Artifact
    derived-from
        Requirement
        Constraint
        Design Decision
        Implementation

Validation
    validates
        Requirement
        Constraint
        Implementation

Implementation
    depends-on
        Implementation

Design Decision
    supersedes
        Design Decision
```

This initial ontology is intentionally small.

New element types and relationships should be added only when they represent concepts that cannot be expressed clearly through the existing ontology.
