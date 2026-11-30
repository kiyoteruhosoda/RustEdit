use crate::domain::row_handle::RowHandle;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectionTokenKind {
    Text,
    Control,
    Nul,
    InvalidByte,
    ReplacementChar,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionToken {
    pub kind: ProjectionTokenKind,
    pub raw: String,
    pub display: String,
}

/// Domain projection keyed by a stable row identity shared by all views.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowProjection {
    pub handle: RowHandle,
    pub raw: String,
    pub visual: String,
    pub tokens: Vec<ProjectionToken>,
}

impl RowProjection {
    pub fn new(
        handle: RowHandle,
        raw: impl Into<String>,
        visual: impl Into<String>,
        tokens: Vec<ProjectionToken>,
    ) -> Self {
        Self {
            handle,
            raw: raw.into(),
            visual: visual.into(),
            tokens,
        }
    }
}

/// Polymorphic port that maps a row identity to a projection model.
///
/// Application/UI layers should depend on this abstraction rather than
/// directly binding to specific Log/Table/Binary view implementations.
pub trait RowProjectionPort {
    type Error;

    fn project(&self, handle: RowHandle) -> Result<RowProjection, Self::Error>;
}
