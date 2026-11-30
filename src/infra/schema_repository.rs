use std::path::{Path, PathBuf};

use xxhash_rust::xxh3::xxh3_64;

use crate::{
    domain::schema::{LogSchema, SchemaRepository},
    error::LogViewError,
};

/// Metadata key under which the schema records the log path it was bound to.
///
/// N-14: the binding used to be nothing but a hash of the path STRING, so
/// `./app.log` and `/srv/app.log` landed in different slots (auto-load
/// silently failed) and a hash collision applied a stranger's schema with no
/// way to notice. Storing the resolved path lets us verify the match.
pub const SOURCE_PATH_KEY: &str = "sourcePath";

pub struct JsonSchemaRepository {
    root_dir: PathBuf,
}

impl JsonSchemaRepository {
    pub fn new(root_dir: PathBuf) -> Result<Self, LogViewError> {
        std::fs::create_dir_all(&root_dir)?;
        Ok(Self { root_dir })
    }

    fn schema_path_for(&self, file_path: &Path) -> PathBuf {
        let key = normalize_path(file_path);
        let hash = xxh3_64(key.as_bytes());
        self.root_dir.join(format!("{hash:016x}.schema.json"))
    }
}

/// Canonical, comparable form of a log path.
///
/// `canonicalize` resolves `.`, `..` and symlinks, which is what makes the
/// relative/absolute spellings of the same file agree. It needs the file to
/// exist; when it does not (a deleted log, a path typed into a dialog) we
/// fall back to an absolute-but-unresolved form so behaviour degrades to the
/// old string keying rather than failing.
pub fn normalize_path(file_path: &Path) -> String {
    let resolved = std::fs::canonicalize(file_path).unwrap_or_else(|_| {
        std::env::current_dir()
            .map(|cwd| cwd.join(file_path))
            .unwrap_or_else(|_| file_path.to_path_buf())
    });
    let text = resolved.to_string_lossy().into_owned();
    // Windows paths are case-insensitive and may carry the `\\?\` prefix
    // that `canonicalize` adds; fold both so the key is stable.
    #[cfg(windows)]
    let text = text.trim_start_matches(r"\\?\").to_lowercase();
    text
}

impl SchemaRepository for JsonSchemaRepository {
    fn save_for_file(&self, file_path: &Path, schema: &LogSchema) -> Result<(), LogViewError> {
        schema.validate()?;
        let path = self.schema_path_for(file_path);
        // Record the source path inside the document so `load_for_file` can
        // reject a hash collision instead of applying the wrong schema.
        let mut stored = schema.clone();
        stored
            .metadata
            .insert(SOURCE_PATH_KEY.to_string(), normalize_path(file_path));
        let bytes = serde_json::to_vec_pretty(&stored)
            .map_err(|e| LogViewError::Schema(format!("schema serialize error: {e}")))?;
        std::fs::write(path, bytes)?;
        Ok(())
    }

    fn load_for_file(&self, file_path: &Path) -> Result<Option<LogSchema>, LogViewError> {
        let path = self.schema_path_for(file_path);
        if !path.exists() {
            return Ok(None);
        }
        let bytes = std::fs::read(path)?;
        let schema: LogSchema = serde_json::from_slice(&bytes)
            .map_err(|e| LogViewError::Schema(format!("schema parse error: {e}")))?;
        schema.validate()?;
        // A stored path that disagrees means the 64-bit hash collided:
        // treat it as "no schema" rather than mis-decoding someone's log.
        if let Some(stored) = schema.metadata.get(SOURCE_PATH_KEY)
            && stored != &normalize_path(file_path)
        {
            return Ok(None);
        }
        Ok(Some(schema))
    }

    fn delete_for_file(&self, file_path: &Path) -> Result<(), LogViewError> {
        let path = self.schema_path_for(file_path);
        if path.exists() {
            std::fs::remove_file(path)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::schema::{FieldType, SchemaField};
    use std::io::Write;

    fn schema(name: &str) -> LogSchema {
        LogSchema {
            name: name.into(),
            format: "delimited".into(),
            encoding: None,
            delimiter: Some(','),
            columns: vec![SchemaField {
                name: "col0".into(),
                field_type: FieldType::String,
            }],
            metadata: Default::default(),
        }
    }

    #[test]
    fn relative_and_absolute_paths_share_one_slot() {
        let dir = tempfile::TempDir::new().unwrap();
        let logs = tempfile::TempDir::new().unwrap();
        let log_path = logs.path().join("app.log");
        let mut f = std::fs::File::create(&log_path).unwrap();
        f.write_all(b"a,b\n").unwrap();

        let repo = JsonSchemaRepository::new(dir.path().to_path_buf()).unwrap();
        repo.save_for_file(&log_path, &schema("abs")).unwrap();

        // The same file reached through a `.`-laden relative-ish spelling.
        let indirect = logs.path().join(".").join("app.log");
        let loaded = repo.load_for_file(&indirect).unwrap();
        assert_eq!(
            loaded.map(|s| s.name),
            Some("abs".to_string()),
            "N-14: the same file must resolve to the same schema slot"
        );
    }

    #[test]
    fn stored_source_path_is_recorded() {
        let dir = tempfile::TempDir::new().unwrap();
        let logs = tempfile::TempDir::new().unwrap();
        let log_path = logs.path().join("app.log");
        std::fs::write(&log_path, b"x\n").unwrap();

        let repo = JsonSchemaRepository::new(dir.path().to_path_buf()).unwrap();
        repo.save_for_file(&log_path, &schema("s")).unwrap();
        let loaded = repo.load_for_file(&log_path).unwrap().unwrap();
        assert_eq!(
            loaded.metadata.get(SOURCE_PATH_KEY),
            Some(&normalize_path(&log_path))
        );
    }

    #[test]
    fn colliding_slot_with_a_different_source_path_is_ignored() {
        let dir = tempfile::TempDir::new().unwrap();
        let logs = tempfile::TempDir::new().unwrap();
        let a = logs.path().join("a.log");
        let b = logs.path().join("b.log");
        std::fs::write(&a, b"x\n").unwrap();
        std::fs::write(&b, b"y\n").unwrap();

        let repo = JsonSchemaRepository::new(dir.path().to_path_buf()).unwrap();
        repo.save_for_file(&a, &schema("for-a")).unwrap();
        // Simulate a hash collision by copying a's document into b's slot.
        let a_slot = repo.schema_path_for(&a);
        let b_slot = repo.schema_path_for(&b);
        std::fs::copy(&a_slot, &b_slot).unwrap();

        assert!(
            repo.load_for_file(&b).unwrap().is_none(),
            "a colliding slot must not apply another file's schema"
        );
        assert!(repo.load_for_file(&a).unwrap().is_some());
    }

    #[test]
    fn missing_file_falls_back_to_an_absolute_key() {
        let dir = tempfile::TempDir::new().unwrap();
        let repo = JsonSchemaRepository::new(dir.path().to_path_buf()).unwrap();
        let ghost = dir.path().join("never-existed.log");
        repo.save_for_file(&ghost, &schema("ghost")).unwrap();
        assert_eq!(
            repo.load_for_file(&ghost).unwrap().map(|s| s.name),
            Some("ghost".to_string())
        );
    }
}
