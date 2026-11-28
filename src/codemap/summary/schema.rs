//! Repository summary shape that `architecture::pipeline` assembles and `presentation` renders. Share fields are fractions of 1.

#[derive(Debug, Clone, PartialEq)]
pub struct ReadmeSection {
    /// The heading level, or 0 for the introduction before the first heading, which the README outline leaves out.
    pub level: usize,
    pub title: String,
    pub content: Vec<String>,
}

/// A module a public surface exposes directly; `exports` lists its names only when they clearly belong to that module.
#[derive(Debug, Clone, PartialEq)]
pub struct ExposedModule {
    pub label: String,
    pub exports: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PublicSurface {
    pub file: String,
    pub description: Option<String>,
    pub modules: Vec<ExposedModule>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LanguageSummary {
    pub name: String,
    pub share: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MostCalledSymbol {
    pub name: String,
    pub file: Option<String>,
    pub description: Option<String>,
    pub call_share: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClusterSummary {
    pub label: String,
    pub description: Option<String>,
    pub symbol_share: Option<f64>,
    pub internal_call_share: Option<f64>,
    pub top_nodes: Vec<String>,
}

/// A boundary or path a structure line names: one path, or a counted group of siblings standing in for paths too many to list.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum StructuralReference {
    Explicit {
        label: String,
    },
    /// `label` is the group's pattern, such as `packages/*` or `*/`, rather than a path; `examples` are the first, middle, and last of the sorted members, or all of them when there are three or fewer.
    Group {
        label: String,
        count: usize,
        examples: Vec<String>,
    },
}

impl StructuralReference {
    pub fn label(&self) -> &str {
        match self {
            Self::Explicit { label } | Self::Group { label, .. } => label,
        }
    }

    pub fn is_group(&self) -> bool {
        match self {
            Self::Explicit { .. } => false,
            Self::Group { .. } => true,
        }
    }
}

/// `share` is the fraction of the other connected boundaries importing this one; `None` when no other boundary is connected.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StructuralRoleKind {
    Entry,
    Coordination,
    Core { share: Option<f64> },
    Foundation { share: Option<f64> },
}

/// `related` holds what the boundary imports for `Entry` and `Coordination`, its importers for `Foundation`, and both for `Core`.
#[derive(Debug, Clone, PartialEq)]
pub struct StructuralRole {
    pub kind: StructuralRoleKind,
    pub boundary: String,
    pub related: Vec<StructuralReference>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StructuralOutline {
    pub boundary: String,
    pub items: Vec<StructuralReference>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RepositorySummary {
    pub project: String,
    pub readme: Vec<ReadmeSection>,
    pub languages: Vec<LanguageSummary>,
    /// Languages present only through Codebase Memory, whose public API and import structure are therefore absent.
    pub backend_only_languages: Vec<String>,
    pub public_surfaces: Vec<PublicSurface>,
    pub structural_roles: Vec<StructuralRole>,
    pub structural_outlines: Vec<StructuralOutline>,
    pub most_called: Vec<MostCalledSymbol>,
    pub clusters: Vec<ClusterSummary>,
    /// Set when Codebase Memory supplied no relationship evidence, which leaves `most_called` and `clusters` empty.
    pub backend_outage: Option<BackendOutage>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BackendOutage {
    /// Why the backend was not reached, when this process recorded a reason.
    pub reason: Option<String>,
}
