pub mod sqlite_cache;

use std::path::Path;

use crate::{error::LogViewError, types::LineIndex};

pub trait CacheBackend: Send + Sync {
    fn save(&self, index: &LineIndex) -> Result<(), LogViewError>;
    fn load(&self, path: &Path) -> Result<Option<LineIndex>, LogViewError>;
    fn invalidate(&self, path: &Path) -> Result<(), LogViewError>;
}
