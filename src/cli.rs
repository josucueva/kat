use clap::{Parser, Subcommand};
use std::path::PathBuf;

pub mod context_presenter;
pub mod machine_presenter;
pub mod remote;

/// KAT (Knowledge Abstraction Tracker)
///
/// A specification-first semantic software repository for representing,
/// evolving, tracing, and validating software as knowledge.
#[derive(Parser, Debug)]
#[command(
    name = "kat",
    author,
    version,
    about = "Knowledge Abstraction Tracker",
    long_about = "A specification-first semantic software repository for representing, evolving, tracing, and validating authoritative software knowledge independently from source code files.",
    help_template = "\
{about-with-newline}
Usage: {usage}

Everyday workflow:
  status     Show accepted repository state and current draft status
  context    Retrieve bounded semantic development context around elements
  author     Stage a semantic Change from declarative JSON
  check      Check consistency, evidence, accountability, and graph quality
  commit     Publish the current draft Change
  record     Capture semantic and physical state as a repository revision
  abort      Discard the current draft Change

Inspection:
  list       List knowledge elements in the accepted state
  show       Inspect a resolved knowledge element
  history    Show accepted Change history
  trace      Trace an element to its semantic origin
  impact     Analyze consequences of changing an element
  artifacts  Inspect artifact accountability
  ontology   Discover semantic types and valid relationships
  validate   Run mechanical consistency validation

Advanced authoring:
  create     Create a knowledge element
  update     Update an active knowledge element
  deprecate  Deprecate an active knowledge element
  supersede  Replace an element while preserving semantic history
  link       Establish a semantic relationship
  unlink     Remove a semantic relationship
  account    Re-baseline artifact accountability
  change     Manage draft Change transactions explicitly

Repository:
  init       Initialize a KAT repository
  migrate    Migrate a v0.4 repository to v0.5
  remote     Configure authenticated Hub and workspace endpoints
  clone      Create a developer workspace from a configured remote reference
  fetch      Fetch and verify a remote's content
  push       Publish the current workspace revision to a remote reference
  sync       Fetch and report topology without moving workspace authority

Options:
{options}
"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    // -----------------------------------------------------------------------
    // Everyday Workflow
    // -----------------------------------------------------------------------
    /// Show accepted repository state and current draft status
    ///
    /// Displays where the repository is right now: current accepted state summary
    /// plus active draft transaction status. Counts and elements come from the
    /// accepted state, not the open draft.
    ///
    /// Machine JSON supported: --json flag.
    #[command(next_help_heading = "Everyday Workflow")]
    Status {
        /// Display compact single-line dashboard
        #[arg(long)]
        compact: bool,

        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },

    // -----------------------------------------------------------------------
    // Collaboration
    // -----------------------------------------------------------------------
    /// Create a same-repository developer workspace from a remote named reference
    #[command(next_help_heading = "Collaboration")]
    Clone {
        /// Configured remote name in the source repository
        remote: String,

        /// Remote named reference to clone (for example, main)
        reference: String,

        /// New destination directory
        destination: PathBuf,

        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },

    /// Fetch and verify remote content, updating remote-tracking refs only
    #[command(next_help_heading = "Collaboration")]
    Fetch {
        /// Configured remote name
        remote: String,

        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },

    /// Publish the current clean workspace revision using named-reference CAS
    #[command(next_help_heading = "Collaboration")]
    Push {
        /// Configured remote name
        remote: String,

        /// Remote named reference to update (for example, main)
        reference: String,

        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },

    /// Fetch a remote and report its topology relative to the workspace base
    #[command(next_help_heading = "Collaboration")]
    Sync {
        /// Configured remote name
        remote: String,

        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },

    /// Prepare semantic and physical histories for collaboration
    ///
    /// Reconcile computes a 3-way merge between the workspace's local base
    /// and a target revision. This does not change the workspace's base
    /// automatically.
    #[command(next_help_heading = "Collaboration")]
    Reconcile {
        /// Target revision (can be an object ID or reference like @main)
        target: String,

        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },

    /// List active conflicts in the current reconciliation session
    ///
    /// Outputs semantic and physical conflicts that block finalization.
    #[command(next_help_heading = "Collaboration")]
    Conflicts {
        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },

    /// Exposes provisional physical state for human resolution
    ///
    /// Materializes conflict markers into the working tree and transitions the session state.
    #[command(next_help_heading = "Collaboration")]
    Materialize {
        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },

    /// Resolve a specific semantic or physical conflict
    #[command(next_help_heading = "Collaboration")]
    Resolve {
        #[command(subcommand)]
        domain: ResolveDomain,

        /// Output structured machine JSON envelope
        #[arg(long, global = true)]
        json: bool,
    },

    /// Finalize an active reconciliation session by adopting the prepared revision
    #[command(next_help_heading = "Collaboration")]
    Finalize {
        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },

    /// Move current workspace forward to a strict descendant
    #[command(next_help_heading = "Collaboration")]
    Advance {
        /// The target revision ref to advance to
        target: String,

        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },

    /// Move current workspace to an arbitrary revision/ref
    #[command(next_help_heading = "Collaboration")]
    Switch {
        /// The target revision ref to switch to
        target: String,

        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },

    /// Retrieve bounded semantic development context around elements
    ///
    /// Context is a deterministic, categorized semantic projection over accepted state
    /// including provenance and modeled physical routing anchors.
    ///
    /// It does not claim to return every physical file involved in a change.
    ///
    /// Machine JSON supported: --json flag.
    #[command(next_help_heading = "Everyday Workflow")]
    Context {
        /// Root element references (UUIDs, 8-hex prefixes, or @handles)
        roots: Vec<String>,

        /// Traversal direction (upstream, downstream, both)
        #[arg(long, default_value = "upstream")]
        direction: String,

        /// Maximum depth of relationship hops
        #[arg(long)]
        depth: Option<usize>,

        /// Group context elements by ontology category
        #[arg(long)]
        categorize: bool,

        /// Display compact single-line per element layout
        #[arg(long)]
        compact: bool,

        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },

    /// Stage a semantic Change from declarative JSON
    ///
    /// Accepts a JSON array of AuthorClaim objects via CLAIMS_FILE or stdin (-).
    ///
    /// AUTHORING CLAIMS:
    ///   create_element     Create a new knowledge element
    ///   update_element     Update title/description of an existing active element
    ///   deprecate_element  Deprecate an active knowledge element
    ///   supersede_element  Supersede an existing element with a replacement element
    ///   link_element       Establish a semantic relationship between elements
    ///   unlink_element     Remove a relationship from draft state
    ///   account_artifact   Re-baseline artifact accountability
    ///
    /// ARTIFACTS:
    ///   Give file artifacts a "locator" (workspace-relative path). Unknown claim
    ///   fields are rejected. After committing, run `kat account <ARTIFACT_ID>` so KAT
    ///   records the file's content hash and can detect later edits.
    ///
    /// WORKFLOW REFERENCES:
    ///   A create_element claim may declare a temporary handle such as "@req-auth".
    ///   Later claims in the same draft Change may use that handle instead of a UUID.
    ///
    ///   WORKFLOW REFERENCES ARE DRAFT-LOCAL. They exist only during the active draft
    ///   Change and EXPIRE when the Change is committed or aborted.
    ///
    /// CROSS-CHANGE REFERENCES:
    ///   To reference an element from a previously accepted Change, use its stable
    ///   UUID or unambiguous UUID prefix. Handles do not persist across Changes.
    ///
    /// MULTI-CHANGE AUTHORING:
    ///   Change 1:
    ///     kat author requirements.json
    ///     kat check
    ///     kat commit
    ///
    ///   Change 2:
    ///     kat author architecture.json
    ///     kat check
    ///     kat commit
    ///
    ///   References declared with @handles in requirements.json expire after the
    ///   first commit. Later Changes reference accepted elements using stable UUIDs.
    ///
    /// ONTOLOGY GUIDANCE:
    ///   If a relationship claim violates endpoint constraints, KAT reports the
    ///   provided source/target types together with allowed source and target types.
    ///
    /// BEHAVIOR:
    ///   - Valid input is staged atomically into open draft transaction.
    ///   - Invalid non-empty input stages 0 operations and leaves draft unchanged.
    ///   - Empty/whitespace input is a successful no-op (0 claims processed).
    ///   - If no draft Change exists, one is created automatically.
    ///
    /// MACHINE JSON SUPPORT:
    ///   Supported via --json flag (code AUTHOR_PARSE_ERROR / AUTHOR_COMPILATION_FAILED).
    ///
    /// SEE ALSO:
    ///   kat author --example, kat status, kat check, kat commit, kat abort, kat ontology
    #[command(next_help_heading = "Everyday Workflow")]
    Author {
        /// Path to JSON file containing declarative claims (reads stdin if omitted or '-')
        claims_file: Option<String>,

        /// Print a complete working JSON example and exit
        #[arg(short = 'e', long)]
        example: bool,

        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },

    /// Check consistency, evidence, accountability, and graph quality
    ///
    /// Evaluates whether the repository is healthy: mechanical consistency,
    /// evidence coverage, artifact accountability baselines, and graph quality advisories.
    /// Unlike the read commands, an open draft is checked in place of the accepted
    /// state: this is the candidate that `kat commit` would publish.
    ///
    /// Machine JSON supported: --json flag.
    #[command(next_help_heading = "Everyday Workflow")]
    Check {
        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,

        /// Display compact single-line summary
        #[arg(long)]
        compact: bool,
    },

    /// Publish the current draft Change
    ///
    /// Commits all staged operations in open draft transaction into a single
    /// ChangeRevision and publishes to accepted state.
    ///
    /// Machine JSON supported: --json flag.
    #[command(next_help_heading = "Everyday Workflow")]
    Commit {
        /// Also record the result as a complete revision, exactly like `kat record`
        #[arg(long, conflicts_with = "json")]
        record: bool,

        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },

    /// Record accepted semantic and tracked physical changes as a complete revision
    #[command(next_help_heading = "Everyday Workflow")]
    Record {
        /// New workspace-relative files or symlinks to include
        #[arg(value_name = "PATH")]
        paths: Vec<PathBuf>,

        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },

    /// Discard the current draft Change
    ///
    /// Aborts open transaction and discards all staged operations.
    ///
    /// Machine JSON supported: --json flag.
    #[command(next_help_heading = "Everyday Workflow")]
    Abort {
        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },

    // -----------------------------------------------------------------------
    // Inspection
    // -----------------------------------------------------------------------
    /// List knowledge elements in the current accepted state
    ///
    /// Reads the accepted state; an open draft is not included.
    #[command(next_help_heading = "Inspection")]
    List {
        /// Optional element type positional shorthand (e.g. requirement, design-decision)
        element_type: Option<String>,

        /// Filter by element type (e.g. requirement, design-decision)
        #[arg(long = "type")]
        type_flag: Option<String>,

        /// Filter by lifecycle state (active, deprecated, superseded)
        #[arg(long)]
        lifecycle: Option<String>,

        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },

    /// Inspect a resolved knowledge element
    ///
    /// Reads the accepted state; an open draft is not included.
    #[command(next_help_heading = "Inspection")]
    Show {
        /// Element ID (UUID or prefix) to display
        element_id: String,

        /// Display compact single-line element summary
        #[arg(long)]
        compact: bool,

        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },

    /// Show accepted Change history
    #[command(next_help_heading = "Inspection")]
    History {
        /// Format each history entry as a single line
        #[arg(long)]
        oneline: bool,

        /// Limit output to the N most recent revisions
        #[arg(long)]
        limit: Option<usize>,

        /// Filter history to revisions touching a specific element ID or prefix
        #[arg(long)]
        element: Option<String>,

        /// Display compact output
        #[arg(long)]
        compact: bool,

        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },

    /// Trace an element to its semantic origin
    #[command(next_help_heading = "Inspection")]
    Trace {
        /// Target element ID (UUID or prefix) to trace
        element_id: String,

        /// Display explicit exhaustive path list instead of collapsed tree hierarchy
        #[arg(long)]
        paths: bool,

        /// Limit traversal depth to N relationship hops
        #[arg(long)]
        max_depth: Option<usize>,

        /// Display compact arrow-joined path rendering
        #[arg(long)]
        compact: bool,

        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },

    /// Analyze consequences of changing an element
    #[command(next_help_heading = "Inspection")]
    Impact {
        /// Target element ID (UUID or prefix) to analyze
        element_id: String,

        /// Limit impact propagation depth to N relationship hops
        #[arg(long)]
        max_depth: Option<usize>,

        /// Display compact flat table layout
        #[arg(long)]
        compact: bool,

        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },

    /// Evaluate artifact accountability baselines
    #[command(next_help_heading = "Inspection")]
    Artifacts {
        /// Filter accountability report to display only STALE artifacts
        #[arg(long)]
        stale: bool,

        /// Optional artifact element ID (UUID or prefix) for detailed inspection
        artifact_id: Option<String>,

        /// Display compact status table layout
        #[arg(long)]
        compact: bool,

        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },

    /// Discover semantic types and valid relationships
    #[command(next_help_heading = "Inspection")]
    Ontology {
        /// Display compact shortened type IDs without human-readable names
        #[arg(long, global = true)]
        compact: bool,

        /// Output structured machine JSON envelope
        #[arg(long, global = true)]
        json: bool,

        #[command(subcommand)]
        command: Option<OntologyCommands>,
    },

    /// Run mechanical consistency validation
    ///
    /// Runs lower-level mechanical validation checks directly against the accepted
    /// state; an open draft is not included (use kat check for the draft).
    /// For comprehensive quality and evidence checking, use kat check.
    #[command(next_help_heading = "Inspection")]
    Validate {
        /// Focus on validation evidence coverage reporting across knowledge categories
        #[arg(long)]
        coverage: bool,

        /// Display compact single-line counts summary
        #[arg(long)]
        compact: bool,

        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },

    // -----------------------------------------------------------------------
    // Advanced Authoring
    // -----------------------------------------------------------------------
    /// Create a knowledge element (prefer kat author for normal authoring)
    #[command(next_help_heading = "Advanced Authoring")]
    Create {
        /// Type of element to create (e.g. requirement, constraint, design-decision, implementation, artifact)
        element_type: String,

        /// Title of the knowledge element
        #[arg(long)]
        title: String,

        /// Optional detailed description
        #[arg(long)]
        description: Option<String>,

        /// Optional physical locator path
        #[arg(long)]
        locator: Option<String>,
    },

    /// Update an active knowledge element (prefer kat author for normal authoring)
    #[command(next_help_heading = "Advanced Authoring")]
    Update {
        /// Element ID (UUID) to update
        element_id: String,

        /// New title for the element
        #[arg(long)]
        title: Option<String>,

        /// New description for the element
        #[arg(long)]
        description: Option<String>,

        /// New physical locator path
        #[arg(long)]
        locator: Option<String>,

        /// Clear the physical locator path
        #[arg(long)]
        clear_locator: bool,
    },

    /// Deprecate an active knowledge element (prefer kat author for normal authoring)
    #[command(next_help_heading = "Advanced Authoring")]
    Deprecate {
        /// Element ID (UUID) to deprecate
        element_id: String,
    },

    /// Replace an element while preserving semantic history (prefer kat author for normal authoring)
    #[command(next_help_heading = "Advanced Authoring")]
    Supersede {
        /// Existing element ID (UUID) to supersede
        existing_element_id: String,

        /// Replacement element type (e.g. requirement, design-decision)
        replacement_type: String,

        /// Title for the replacement element
        #[arg(long)]
        title: String,

        /// Optional detailed description for the replacement element
        #[arg(long)]
        description: Option<String>,
    },

    /// Establish a semantic relationship (prefer kat author for normal authoring)
    ///
    /// If a relationship violates ontology endpoint constraints, KAT reports the
    /// provided source/target types together with allowed source and target types.
    #[command(next_help_heading = "Advanced Authoring")]
    Link {
        /// Relationship type (e.g. addresses, depends-on, derived-from, guides, motivates, realizes, represents, restricts, validates)
        relationship_type: String,

        /// Source element ID (UUID)
        source_element_id: String,

        /// Target element ID (UUID)
        target_element_id: String,

        /// Optional detailed description
        #[arg(long)]
        description: Option<String>,
    },

    /// Remove a semantic relationship (prefer kat author for normal authoring)
    #[command(next_help_heading = "Advanced Authoring")]
    Unlink {
        /// Relationship ID (UUID) to remove
        relationship_id: String,

        /// Optional detailed description
        #[arg(long)]
        description: Option<String>,
    },

    /// Re-baseline artifact accountability (prefer kat author for normal authoring)
    ///
    /// Records the artifact's current upstream versions and, when it has a locator,
    /// the content hash of that file. Until an artifact is accounted, `kat artifacts`
    /// reports its physical status as "unresolved"; afterwards edits show as "modified".
    /// Commits immediately (no separate `kat commit`); run `kat record` afterwards.
    #[command(next_help_heading = "Advanced Authoring")]
    Account {
        /// Artifact element ID or unique hex prefix
        artifact_id: String,

        /// Optional detailed description
        #[arg(long)]
        description: Option<String>,
    },

    /// Manage draft Change transactions explicitly
    ///
    /// For normal authoring, kat-author(1) automatically opens a draft Change
    /// when needed. Use kat change when explicit transaction control is required.
    #[command(next_help_heading = "Advanced Authoring")]
    Change {
        #[command(subcommand)]
        command: ChangeCommands,
    },

    // -----------------------------------------------------------------------
    // Repository
    // -----------------------------------------------------------------------
    /// Initialize a KAT repository
    #[command(next_help_heading = "Repository")]
    Init,

    /// Migrate a v0.4 repository to the current format
    #[command(next_help_heading = "Repository")]
    Migrate,

    /// Manage credential-free remote endpoint configuration
    #[command(next_help_heading = "Repository")]
    Remote {
        #[command(subcommand)]
        command: RemoteCommands,
    },
}

#[derive(Subcommand, Debug)]
pub enum RemoteCommands {
    /// Add one immutable remote endpoint binding
    Add {
        /// Local remote name
        name: String,

        /// HTTPS base URL of the KAT Hub API
        #[arg(long)]
        hub_url: String,

        /// HTTPS Git smart HTTP URL for the bound workspace backend
        #[arg(long)]
        git_url: String,

        /// WorkspaceBackendId configured by the Hub
        #[arg(long)]
        workspace_backend_id: String,

        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },

    /// List configured remotes
    List {
        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },
}

#[derive(clap::Subcommand, Debug, Clone)]
pub enum ResolveDomain {
    /// Resolve a semantic conflict
    Semantic {
        /// Conflict ID
        conflict_id: String,
        /// Side to accept (base, local, other)
        #[arg(long)]
        accept: String,
    },
    /// Resolve a physical materialization conflict
    Physical {
        /// Conflict ID
        conflict_id: String,
        /// Side to accept (base, local, other, working)
        #[arg(long)]
        accept: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum OntologyCommands {
    /// Inspect detailed capabilities and endpoint admissibility for a type
    Show {
        /// Type ID (e.g. `kat.core/requirement` or `requirement`)
        type_id: String,
    },
    /// Move the repository to this binary's core ontology version
    ///
    /// Stores the core ontology this binary defines (keeping the repository's
    /// ontology identity) and publishes a single AdoptOntologyVersion change.
    /// Refuses while a draft change transaction is open, and when existing
    /// elements or relationships do not conform to the new version. Prints
    /// "already current" and exits 0 when no upgrade is needed. Run kat record
    /// afterwards to publish the change.
    Upgrade,
}

#[derive(Subcommand, Debug)]
pub enum ChangeCommands {
    /// Open a new multi-operation change transaction
    Begin {
        /// Optional change description
        #[arg(long)]
        description: Option<String>,

        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },
    /// Inspect status and staged operations of the open change transaction
    Status {
        /// Display compact summary
        #[arg(long)]
        compact: bool,

        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },
    /// Commit all staged operations into a single ChangeRevision and publish
    Commit {
        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },
    /// Abort the open change transaction and discard all staged operations
    Abort {
        /// Output structured machine JSON envelope
        #[arg(long)]
        json: bool,
    },
}
