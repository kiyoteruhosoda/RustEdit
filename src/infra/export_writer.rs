use std::borrow::Cow;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::{
    error::LogViewError,
    infra::{
        context_extractor::ContextExtractor,
        encoding::encode_text,
        reader::{FileReader, strip_newline_str},
    },
    types::{
        ContextConfig, ContextLine, ExportConfig, ExportEncoding, ExportFormat, ExtractionResult,
        LineIndex, QueryRow, SearchMatch,
    },
};

/// Adapts a UTF-8 producing `Write` to the user's chosen output encoding
/// (R-6). Exporters keep writing `&str`; the byte conversion happens here.
///
/// Every `write` receives a whole `&str` fragment from `write!` / `writeln!`,
/// but a caller could still split a multi-byte character across two calls,
/// so an incomplete trailing sequence is held back until the next write.
struct EncodedWriter<W: Write> {
    inner: W,
    encoding: ExportEncoding,
    pending: Vec<u8>,
    wrote_bom: bool,
}

impl<W: Write> EncodedWriter<W> {
    fn new(inner: W, encoding: ExportEncoding) -> Self {
        Self {
            inner,
            encoding,
            pending: Vec::new(),
            wrote_bom: false,
        }
    }

    fn write_bom_if_needed(&mut self) -> std::io::Result<()> {
        if self.wrote_bom {
            return Ok(());
        }
        self.wrote_bom = true;
        if self.encoding == ExportEncoding::Utf8Bom {
            self.inner.write_all(&[0xEF, 0xBB, 0xBF])?;
        }
        Ok(())
    }

    /// Emit every complete UTF-8 sequence currently buffered.
    fn drain(&mut self, flush_incomplete: bool) -> std::io::Result<()> {
        self.write_bom_if_needed()?;
        let complete = match std::str::from_utf8(&self.pending) {
            Ok(_) => self.pending.len(),
            Err(e) if flush_incomplete => {
                // Cannot happen for well-formed callers; salvage the valid
                // prefix rather than dropping the tail silently.
                e.valid_up_to()
            }
            Err(e) => e.valid_up_to(),
        };
        if complete == 0 {
            return Ok(());
        }
        let text = String::from_utf8_lossy(&self.pending[..complete]).into_owned();
        self.inner.write_all(&encode_text(&text, self.encoding))?;
        self.pending.drain(..complete);
        Ok(())
    }
}

impl<W: Write> Write for EncodedWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.pending.extend_from_slice(buf);
        self.drain(false)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.drain(true)?;
        self.inner.flush()
    }
}

pub struct ExportWriter;

/// Streaming exporter: lines are handed over one at a time so callers never
/// have to materialize the whole result set (S-10 / roadmap item 16).
/// `begin` writes any prologue (headers, JSON envelope opening), `line`
/// writes exactly one record, `end` writes the epilogue.
pub trait Exporter: Send + Sync {
    fn begin(
        &mut self,
        _writer: &mut dyn Write,
        _config: &ExportConfig,
    ) -> Result<(), LogViewError> {
        Ok(())
    }

    fn line(
        &mut self,
        writer: &mut dyn Write,
        line: &ContextLine,
        config: &ExportConfig,
    ) -> Result<(), LogViewError>;

    fn end(&mut self, _writer: &mut dyn Write, _config: &ExportConfig) -> Result<(), LogViewError> {
        Ok(())
    }
}

struct PlainTextExporter;
struct DelimitedExporter {
    delimiter: char,
}
struct JsonLinesExporter;
/// Project (`.rlvp`) exporter. Streams the `lines` array element by element
/// so the envelope stays valid JSON without buffering the rows.
struct ProjectExporter {
    wrote_any_line: bool,
    /// Identity of the log the rows came from, so the project can be
    /// re-opened against it later (R-8).
    source_file: Option<PathBuf>,
}

/// What a project export records about its origin. Formats other than
/// `.rlvp` ignore it.
///
/// Deliberately just the source path: the batch and streaming writers must
/// produce byte-identical output, and only the path is available to both.
/// Session detail (the query, bookmarks, highlights) belongs to the richer
/// document written by `infra::project_file`.
#[derive(Debug, Clone, Default)]
pub struct ExportEnvelope {
    pub source_file: Option<PathBuf>,
}

impl ExportWriter {
    /// Export an already-materialized `ExtractionResult` to `config.output_path`.
    pub fn write(result: &ExtractionResult, config: &ExportConfig) -> Result<(), LogViewError> {
        Self::to_file(config, |w| Self::write_to(w, result, config))
    }

    /// Write `config.output_path` ATOMICALLY: the payload goes to a sibling
    /// temp file that is renamed over the destination only on success. A
    /// mid-export failure (source read error, disk full) must not destroy a
    /// pre-existing export at the target path, nor leave a half-written
    /// file there (a partial Project export is invalid JSON).
    fn to_file<T>(
        config: &ExportConfig,
        write_payload: impl FnOnce(
            &mut EncodedWriter<std::io::BufWriter<std::fs::File>>,
        ) -> Result<T, LogViewError>,
    ) -> Result<T, LogViewError> {
        let tmp_path = temp_sibling(&config.output_path);
        let result = (|| {
            let file = std::fs::File::create(&tmp_path)?;
            let mut w = EncodedWriter::new(std::io::BufWriter::new(file), config.encoding);
            let value = write_payload(&mut w)?;
            w.flush()?;
            Ok(value)
        })();
        match result {
            Ok(value) => {
                std::fs::rename(&tmp_path, &config.output_path)?;
                Ok(value)
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp_path);
                Err(e)
            }
        }
    }

    /// Write an already-materialized result directly to any `Write` —
    /// useful for in-memory testing.
    pub fn write_to<W: Write>(
        w: &mut W,
        result: &ExtractionResult,
        config: &ExportConfig,
    ) -> Result<(), LogViewError> {
        let mut exporter = exporter_for(
            config.format,
            &ExportEnvelope {
                source_file: Some(result.source_file.clone()),
            },
        );
        exporter.begin(w, config)?;
        for line in result.blocks.iter().flat_map(|b| b.lines.iter()) {
            exporter.line(w, line, config)?;
        }
        exporter.end(w, config)
    }

    /// Stream matches (with before/after context) straight from the file to
    /// `config.output_path`, one line at a time. Peak memory is a single
    /// line regardless of result size — the export path for large hits
    /// (S-10 / roadmap item 16). Returns the number of lines written.
    pub fn write_streaming(
        index: &LineIndex,
        reader: &FileReader,
        matches: &[SearchMatch],
        context: &ContextConfig,
        config: &ExportConfig,
    ) -> Result<u64, LogViewError> {
        Self::to_file(config, |w| {
            Self::write_streaming_to(w, index, reader, matches, context, config)
        })
    }

    /// `write_streaming` against any `Write` (in-memory testing).
    #[expect(clippy::too_many_arguments, reason = "legacy")]
    pub fn write_streaming_to<W: Write>(
        w: &mut W,
        index: &LineIndex,
        reader: &FileReader,
        matches: &[SearchMatch],
        context: &ContextConfig,
        config: &ExportConfig,
    ) -> Result<u64, LogViewError> {
        let mut exporter = exporter_for(
            config.format,
            &ExportEnvelope {
                source_file: Some(index.file_path.clone()),
            },
        );
        exporter.begin(w, config)?;
        let written = ContextExtractor::stream(index, reader, matches, context, &mut |line| {
            exporter.line(w, line, config)
        })?;
        exporter.end(w, config)?;
        Ok(written)
    }
}

// ── DSL result export (R-2 `export` stage / R-4 Save) ────────────────────────

impl ExportWriter {
    /// Write DSL result rows to `path`, one record per row, using the
    /// columns the query's `select` produced.
    ///
    /// The format follows the file extension so both the DSL `export "…"`
    /// stage and the Save button land on the same writer.
    pub fn write_query_rows(
        columns: &[String],
        rows: &[QueryRow],
        path: &Path,
        encoding: ExportEncoding,
    ) -> Result<u64, LogViewError> {
        Self::write_query_rows_with_format(
            columns,
            rows,
            path,
            encoding,
            format_from_extension(path),
        )
    }

    /// [`write_query_rows`] with the format chosen explicitly (the Save
    /// dialog lets the user pick one independently of the file name).
    pub fn write_query_rows_with_format(
        columns: &[String],
        rows: &[QueryRow],
        path: &Path,
        encoding: ExportEncoding,
        format: ExportFormat,
    ) -> Result<u64, LogViewError> {
        let config = ExportConfig {
            format,
            output_path: path.to_owned(),
            include_byte_offset: false,
            include_line_number: false,
            encoding,
        };
        Self::to_file(&config, |w| {
            Self::write_query_rows_to(w, columns, rows, config.format)
        })
    }

    /// `write_query_rows` against any `Write` (in-memory testing).
    #[expect(clippy::excessive_nesting, reason = "legacy")]
    pub fn write_query_rows_to<W: Write>(
        w: &mut W,
        columns: &[String],
        rows: &[QueryRow],
        format: ExportFormat,
    ) -> Result<u64, LogViewError> {
        let delimiter = match format {
            ExportFormat::Tsv => Some('\t'),
            ExportFormat::Csv => Some(','),
            _ => None,
        };

        if let Some(d) = delimiter {
            let mut first = true;
            for c in columns {
                if !first {
                    write!(w, "{d}")?;
                }
                write!(w, "{}", escape_field(c, d))?;
                first = false;
            }
            writeln!(w)?;
        }

        let mut written = 0u64;
        for row in rows {
            match format {
                ExportFormat::JsonLines | ExportFormat::Project => {
                    let mut obj = serde_json::Map::new();
                    for (i, col) in columns.iter().enumerate() {
                        let cell = row.values.get(i).map(query_value_to_json);
                        obj.insert(col.clone(), cell.unwrap_or(serde_json::Value::Null));
                    }
                    writeln!(
                        w,
                        "{}",
                        serde_json::to_string(&serde_json::Value::Object(obj))
                            .map_err(|e| LogViewError::Encoding(e.to_string()))?
                    )?;
                }
                ExportFormat::Csv | ExportFormat::Tsv => {
                    let d = delimiter.unwrap_or(',');
                    let mut first = true;
                    for i in 0..columns.len() {
                        if !first {
                            write!(w, "{d}")?;
                        }
                        let text = row
                            .values
                            .get(i)
                            .and_then(|v| v.as_text())
                            .unwrap_or_default();
                        write!(w, "{}", escape_field(&text, d))?;
                        first = false;
                    }
                    writeln!(w)?;
                }
                ExportFormat::PlainText => {
                    let mut first = true;
                    for i in 0..columns.len() {
                        if !first {
                            write!(w, "  ")?;
                        }
                        let text = row
                            .values
                            .get(i)
                            .and_then(|v| v.as_text())
                            .unwrap_or_default();
                        write!(w, "{text}")?;
                        first = false;
                    }
                    writeln!(w)?;
                }
            }
            written += 1;
        }
        Ok(written)
    }
}

fn query_value_to_json(v: &crate::types::QueryValue) -> serde_json::Value {
    use crate::types::QueryValue;
    match v {
        QueryValue::Null => serde_json::Value::Null,
        QueryValue::Boolean(b) => serde_json::Value::Bool(*b),
        QueryValue::Integer(n) => serde_json::Value::from(*n),
        QueryValue::Decimal(d) => serde_json::Number::from_f64(*d)
            .map(serde_json::Value::Number)
            .unwrap_or(serde_json::Value::Null),
        other => other
            .as_text()
            .map(serde_json::Value::String)
            .unwrap_or(serde_json::Value::Null),
    }
}

/// Pick the export format from a path's extension. Unknown extensions get
/// plain text, which is always readable.
pub fn format_from_extension(path: &Path) -> ExportFormat {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("csv") => ExportFormat::Csv,
        Some("tsv") => ExportFormat::Tsv,
        Some("jsonl") | Some("ndjson") | Some("json") => ExportFormat::JsonLines,
        Some("rlvp") => ExportFormat::Project,
        _ => ExportFormat::PlainText,
    }
}

fn exporter_for(format: ExportFormat, envelope: &ExportEnvelope) -> Box<dyn Exporter> {
    match format {
        ExportFormat::PlainText => Box::new(PlainTextExporter),
        ExportFormat::Csv => Box::new(DelimitedExporter { delimiter: ',' }),
        ExportFormat::Tsv => Box::new(DelimitedExporter { delimiter: '\t' }),
        ExportFormat::JsonLines => Box::new(JsonLinesExporter),
        ExportFormat::Project => Box::new(ProjectExporter {
            wrote_any_line: false,
            source_file: envelope.source_file.clone(),
        }),
    }
}

impl Exporter for PlainTextExporter {
    fn line(
        &mut self,
        w: &mut dyn Write,
        line: &ContextLine,
        config: &ExportConfig,
    ) -> Result<(), LogViewError> {
        let content = strip_newline_str(&line.content);
        if config.include_line_number && config.include_byte_offset {
            writeln!(
                w,
                "{:>8}  {:>12}  {}",
                line.line_number(),
                line.byte_offset(),
                content
            )?;
        } else if config.include_line_number {
            writeln!(w, "{:>8}  {}", line.line_number(), content)?;
        } else {
            writeln!(w, "{}", content)?;
        }
        Ok(())
    }
}

impl Exporter for DelimitedExporter {
    fn begin(&mut self, w: &mut dyn Write, config: &ExportConfig) -> Result<(), LogViewError> {
        let d = self.delimiter;
        if config.include_line_number {
            write!(w, "line_number{d}")?;
        }
        if config.include_byte_offset {
            write!(w, "byte_offset{d}")?;
        }
        writeln!(w, "is_match{d}content")?;
        Ok(())
    }

    // Fields are written straight to the (buffered) writer — building a
    // Vec<String> and joining it allocated ~5 Strings per row, millions on
    // the streaming exports this path exists for.
    fn line(
        &mut self,
        w: &mut dyn Write,
        line: &ContextLine,
        config: &ExportConfig,
    ) -> Result<(), LogViewError> {
        let d = self.delimiter;
        if config.include_line_number {
            write!(w, "{}{d}", line.line_number())?;
        }
        if config.include_byte_offset {
            write!(w, "{}{d}", line.byte_offset())?;
        }
        write!(w, "{}{d}", if line.is_match { '1' } else { '0' })?;
        writeln!(w, "{}", escape_field(strip_newline_str(&line.content), d))?;
        Ok(())
    }
}

impl Exporter for JsonLinesExporter {
    fn line(
        &mut self,
        w: &mut dyn Write,
        line: &ContextLine,
        config: &ExportConfig,
    ) -> Result<(), LogViewError> {
        let content = strip_newline_str(&line.content);
        let mut obj = serde_json::json!({
            "content": content,
            "is_match": line.is_match,
        });
        if config.include_line_number {
            obj["line_number"] = serde_json::json!(line.line_number());
        }
        if config.include_byte_offset {
            obj["byte_offset"] = serde_json::json!(line.byte_offset());
        }
        writeln!(
            w,
            "{}",
            serde_json::to_string(&obj).map_err(|e| LogViewError::Encoding(e.to_string()))?
        )?;
        Ok(())
    }
}

impl Exporter for ProjectExporter {
    fn begin(&mut self, w: &mut dyn Write, config: &ExportConfig) -> Result<(), LogViewError> {
        writeln!(w, "{{")?;
        writeln!(w, "  \"version\": 1,")?;
        writeln!(w, "  \"format\": \"rustlogview.project\",")?;
        // Recording the source lets the project be re-opened against its
        // log rather than being a dead list of lines (R-8).
        if let Some(path) = &self.source_file {
            writeln!(
                w,
                "  \"source_file\": {},",
                serde_json::to_string(&path.to_string_lossy())
                    .map_err(|e| LogViewError::Encoding(e.to_string()))?
            )?;
        }
        writeln!(
            w,
            "  \"include_line_number\": {},",
            config.include_line_number
        )?;
        writeln!(
            w,
            "  \"include_byte_offset\": {},",
            config.include_byte_offset
        )?;
        write!(w, "  \"lines\": [")?;
        Ok(())
    }

    fn line(
        &mut self,
        w: &mut dyn Write,
        line: &ContextLine,
        _config: &ExportConfig,
    ) -> Result<(), LogViewError> {
        let item = serde_json::json!({
            "line_number": line.line_number(),
            "byte_offset": line.byte_offset(),
            "byte_len": line.byte_len,
            "content": strip_newline_str(&line.content),
            "is_match": line.is_match,
            "match_spans": line.match_spans,
        });
        if self.wrote_any_line {
            write!(w, ",")?;
        }
        self.wrote_any_line = true;
        write!(
            w,
            "\n    {}",
            serde_json::to_string(&item).map_err(|e| LogViewError::Encoding(e.to_string()))?
        )?;
        Ok(())
    }

    fn end(&mut self, w: &mut dyn Write, _config: &ExportConfig) -> Result<(), LogViewError> {
        if self.wrote_any_line {
            writeln!(w, "\n  ]")?;
        } else {
            writeln!(w, "]")?;
        }
        writeln!(w, "}}")?;
        Ok(())
    }
}

/// Escape a field for CSV/TSV output: wrap in quotes if it contains the
/// delimiter, quote, or newline. Borrows the input when no escaping is
/// needed (the common case on the per-line export path).
fn escape_field(s: &str, delimiter: char) -> Cow<'_, str> {
    if s.contains(delimiter) || s.contains('"') || s.contains('\n') || s.contains('\r') {
        let escaped = s.replace('"', "\"\"");
        Cow::Owned(format!("\"{escaped}\""))
    } else {
        Cow::Borrowed(s)
    }
}

/// Sibling temp path for the atomic write in `ExportWriter::to_file`.
fn temp_sibling(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| "export".into());
    name.push(".tmp");
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::row_handle::RowHandle;
    use crate::infra::index_builder::IndexBuilder;
    use crate::types::{ContextBlock, ContextConfig, ExportFormat, FileEncoding};
    use std::path::PathBuf;
    use tempfile::NamedTempFile;

    fn make_result(lines_data: &[(&str, bool)]) -> ExtractionResult {
        let lines: Vec<ContextLine> = lines_data
            .iter()
            .enumerate()
            .map(|(i, (content, is_match))| ContextLine {
                row: RowHandle::new(0, (i + 1) as u64, (i * 20) as u64, 0),
                byte_len: content.len() as u32,
                content: content.to_string(),
                is_match: *is_match,
                match_spans: vec![],
            })
            .collect();

        ExtractionResult {
            source_file: PathBuf::from("test.log"),
            query_description: "test".to_string(),
            context: ContextConfig {
                before: 0,
                after: 0,
            },
            total_matches: lines_data.iter().filter(|(_, m)| *m).count() as u64,
            blocks: vec![ContextBlock {
                start_line: 1,
                end_line: lines_data.len() as u64,
                lines,
            }],
        }
    }

    fn default_config(format: ExportFormat) -> ExportConfig {
        ExportConfig {
            format,
            output_path: PathBuf::from("/tmp/unused"),
            include_byte_offset: false,
            include_line_number: true,
            encoding: ExportEncoding::Utf8,
        }
    }

    fn export_to_string(result: &ExtractionResult, format: ExportFormat) -> String {
        let config = default_config(format);
        let mut buf = Vec::new();
        ExportWriter::write_to(&mut buf, result, &config).unwrap();
        String::from_utf8(buf).unwrap()
    }

    #[test]
    fn plain_text_line_numbers() {
        let result = make_result(&[("ERROR: timeout\n", true), ("INFO: ok\n", false)]);
        let out = export_to_string(&result, ExportFormat::PlainText);
        assert!(out.contains("ERROR: timeout"), "content present");
        assert!(out.contains("1"), "line number present");
        assert!(out.contains("2"), "line 2 present");
    }

    #[test]
    fn csv_header_and_rows() {
        let result = make_result(&[("hello, world\n", true)]);
        let out = export_to_string(&result, ExportFormat::Csv);
        let mut lines = out.lines();
        let header = lines.next().unwrap();
        assert!(header.contains("line_number"));
        assert!(header.contains("content"));
        let row = lines.next().unwrap();
        // Content with comma should be quoted
        assert!(
            row.contains("\"hello, world\""),
            "comma must be quoted, got: {row}"
        );
    }

    #[test]
    fn csv_double_quote_escaped() {
        let result = make_result(&[("say \"hello\"\n", false)]);
        let out = export_to_string(&result, ExportFormat::Csv);
        // The field should be wrapped in quotes, inner quotes doubled
        assert!(
            out.contains("\"say \"\"hello\"\"\""),
            "inner quote must be doubled, got: {out}"
        );
    }

    #[test]
    fn tsv_uses_tab_delimiter() {
        let result = make_result(&[("no tabs here\n", false)]);
        let out = export_to_string(&result, ExportFormat::Tsv);
        let header = out.lines().next().unwrap();
        assert!(header.contains('\t'), "TSV header must use tab");
    }

    #[test]
    fn jsonl_valid_json_per_line() {
        let result = make_result(&[("ERROR msg\n", true), ("INFO msg\n", false)]);
        let out = export_to_string(&result, ExportFormat::JsonLines);
        for line in out.lines() {
            let v: serde_json::Value = serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("invalid JSON on line {line:?}: {e}"));
            assert!(v.get("content").is_some());
            assert!(v.get("is_match").is_some());
            assert!(v.get("line_number").is_some());
        }
    }

    #[test]
    fn jsonl_is_match_field_correct() {
        let result = make_result(&[("match\n", true), ("context\n", false)]);
        let out = export_to_string(&result, ExportFormat::JsonLines);
        let rows: Vec<serde_json::Value> = out
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(rows[0]["is_match"], true);
        assert_eq!(rows[1]["is_match"], false);
    }

    #[test]
    fn no_trailing_newline_in_content() {
        // Ensure `\n` is stripped from stored line content in output
        let result = make_result(&[("line with newline\n", false)]);
        let out = export_to_string(&result, ExportFormat::PlainText);
        // Each output line ends with exactly one newline (from writeln!), not two
        for line in out.split('\n').filter(|l| !l.is_empty()) {
            assert!(!line.ends_with('\n'), "double newline: {line:?}");
        }
    }

    #[test]
    fn project_envelope_is_valid_json() {
        let result = make_result(&[("a\n", true), ("b\n", false)]);
        let out = export_to_string(&result, ExportFormat::Project);
        let v: serde_json::Value =
            serde_json::from_str(&out).unwrap_or_else(|e| panic!("invalid JSON: {e}\n{out}"));
        assert_eq!(v["version"], 1);
        assert_eq!(v["format"], "rustlogview.project");
        assert_eq!(v["lines"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn project_envelope_valid_with_zero_lines() {
        let result = ExtractionResult {
            source_file: PathBuf::from("test.log"),
            query_description: "q".into(),
            context: ContextConfig {
                before: 0,
                after: 0,
            },
            total_matches: 0,
            blocks: vec![],
        };
        let out = export_to_string(&result, ExportFormat::Project);
        let v: serde_json::Value =
            serde_json::from_str(&out).unwrap_or_else(|e| panic!("invalid JSON: {e}\n{out}"));
        assert_eq!(v["lines"].as_array().unwrap().len(), 0);
    }

    // ── Streaming path ───────────────────────────────────────────────────

    fn setup_file(content: &[u8]) -> (NamedTempFile, LineIndex, FileReader) {
        let mut f = NamedTempFile::new().unwrap();
        f.write_all(content).unwrap();
        f.flush().unwrap();
        let index = IndexBuilder::build(f.path(), Some(FileEncoding::Utf8), |_| {}).unwrap();
        let reader = FileReader::open(f.path(), FileEncoding::Utf8).unwrap();
        (f, index, reader)
    }

    fn make_match(line_number: u64, index: &LineIndex, content: &str) -> SearchMatch {
        let entry = index.get(line_number).unwrap();
        SearchMatch {
            line_number,
            byte_offset: entry.byte_offset(),
            row: entry.row,
            byte_len: entry.byte_len,
            line_content: content.to_string(),
            match_spans: vec![(0, 4)],
        }
    }

    /// The streaming path must produce byte-identical output to the
    /// materialize-then-write path for every format.
    #[test]
    fn streaming_output_matches_batch_output() {
        let content = b"line1\nline2\nline3\nline4\nline5\n";
        let (_f, index, reader) = setup_file(content);
        let matches = vec![
            make_match(2, &index, "line2\n"),
            make_match(4, &index, "line4\n"),
        ];
        let context = ContextConfig {
            before: 1,
            after: 1,
        };
        let extraction =
            ContextExtractor::extract(&index, &reader, &matches, &context, "q".into()).unwrap();

        for format in [
            ExportFormat::PlainText,
            ExportFormat::Csv,
            ExportFormat::Tsv,
            ExportFormat::JsonLines,
            ExportFormat::Project,
        ] {
            let config = default_config(format);

            let mut batch = Vec::new();
            ExportWriter::write_to(&mut batch, &extraction, &config).unwrap();

            let mut streamed = Vec::new();
            let written = ExportWriter::write_streaming_to(
                &mut streamed,
                &index,
                &reader,
                &matches,
                &context,
                &config,
            )
            .unwrap();

            assert_eq!(
                String::from_utf8(streamed).unwrap(),
                String::from_utf8(batch).unwrap(),
                "streaming and batch output diverged for {format:?}"
            );
            // Windows [1,3] and [3,5] merge into [1,5] → 5 lines.
            assert_eq!(written, 5);
        }
    }

    #[test]
    fn write_streaming_replaces_existing_file_and_cleans_temp() {
        let (_f, index, reader) = setup_file(b"a\nb\n");
        let dir = tempfile::TempDir::new().unwrap();
        let out = dir.path().join("out.csv");
        std::fs::write(&out, "previous export").unwrap();

        let matches = vec![make_match(1, &index, "a\n")];
        let config = ExportConfig {
            format: ExportFormat::Csv,
            output_path: out.clone(),
            include_byte_offset: false,
            include_line_number: true,
            encoding: ExportEncoding::Utf8,
        };
        let written = ExportWriter::write_streaming(
            &index,
            &reader,
            &matches,
            &ContextConfig {
                before: 0,
                after: 0,
            },
            &config,
        )
        .unwrap();
        assert_eq!(written, 1);
        let text = std::fs::read_to_string(&out).unwrap();
        assert!(text.starts_with("line_number"), "new content: {text}");
        assert!(
            !dir.path().join("out.csv.tmp").exists(),
            "temp file must be renamed away"
        );
    }

    // ── R-6: output encoding ─────────────────────────────────────────────

    fn export_bytes(result: &ExtractionResult, encoding: ExportEncoding) -> Vec<u8> {
        let config = ExportConfig {
            format: ExportFormat::PlainText,
            output_path: PathBuf::from("/tmp/unused"),
            include_byte_offset: false,
            include_line_number: false,
            encoding,
        };
        let mut buf = Vec::new();
        {
            let mut w = EncodedWriter::new(&mut buf, encoding);
            ExportWriter::write_to(&mut w, result, &config).unwrap();
            w.flush().unwrap();
        }
        buf
    }

    #[test]
    fn export_encoding_utf8_bom_prefixes_the_bom() {
        let result = make_result(&[("hello\n", true)]);
        let bytes = export_bytes(&result, ExportEncoding::Utf8Bom);
        assert_eq!(&bytes[..3], &[0xEF, 0xBB, 0xBF]);
        assert_eq!(&bytes[3..], b"hello\n");
    }

    #[test]
    fn export_encoding_cp932_converts_japanese_text() {
        let result = make_result(&[("日本語\n", true)]);
        let bytes = export_bytes(&result, ExportEncoding::Cp932);
        assert_eq!(
            bytes,
            vec![0x93, 0xFA, 0x96, 0x7B, 0x8C, 0xEA, b'\n'],
            "CP932 bytes, not UTF-8"
        );
    }

    #[test]
    fn export_encoding_utf8_is_unchanged() {
        let result = make_result(&[("日本語\n", true)]);
        assert_eq!(
            export_bytes(&result, ExportEncoding::Utf8),
            "日本語\n".as_bytes()
        );
    }

    // ── DSL row export (R-2 / R-4) ───────────────────────────────────────

    fn query_row(line_no: u64, values: Vec<crate::types::QueryValue>) -> QueryRow {
        QueryRow {
            line_number: line_no,
            byte_offset: 0,
            row: RowHandle::new(0, line_no, 0, 0),
            byte_len: 0,
            render_metadata: Default::default(),
            columns: vec!["lineNo".into(), "raw".into()],
            values,
        }
    }

    #[test]
    fn query_rows_export_as_csv_with_header() {
        use crate::types::QueryValue;
        let rows = vec![
            query_row(
                1,
                vec![QueryValue::Integer(1), QueryValue::String("a,b".into())],
            ),
            query_row(2, vec![QueryValue::Integer(2), QueryValue::Null]),
        ];
        let mut out = Vec::new();
        let n = ExportWriter::write_query_rows_to(
            &mut out,
            &["lineNo".to_string(), "raw".to_string()],
            &rows,
            ExportFormat::Csv,
        )
        .unwrap();
        assert_eq!(n, 2);
        let text = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "lineNo,raw");
        assert_eq!(lines[1], "1,\"a,b\"");
        assert_eq!(lines[2], "2,");
    }

    #[test]
    fn query_rows_export_as_jsonl() {
        use crate::types::QueryValue;
        let rows = vec![query_row(
            7,
            vec![QueryValue::Integer(7), QueryValue::String("hi".into())],
        )];
        let mut out = Vec::new();
        ExportWriter::write_query_rows_to(
            &mut out,
            &["lineNo".to_string(), "raw".to_string()],
            &rows,
            ExportFormat::JsonLines,
        )
        .unwrap();
        let v: serde_json::Value = serde_json::from_str(String::from_utf8(out).unwrap().trim())
            .expect("valid JSON per line");
        assert_eq!(v["lineNo"], 7);
        assert_eq!(v["raw"], "hi");
    }

    #[test]
    fn format_from_extension_maps_known_suffixes() {
        assert_eq!(format_from_extension(Path::new("a.CSV")), ExportFormat::Csv);
        assert_eq!(
            format_from_extension(Path::new("a.jsonl")),
            ExportFormat::JsonLines
        );
        assert_eq!(
            format_from_extension(Path::new("a.unknown")),
            ExportFormat::PlainText
        );
    }

    #[test]
    fn streaming_no_matches_writes_envelope_only() {
        let (_f, index, reader) = setup_file(b"a\nb\n");
        let context = ContextConfig {
            before: 0,
            after: 0,
        };
        let config = default_config(ExportFormat::Csv);
        let mut out = Vec::new();
        let written =
            ExportWriter::write_streaming_to(&mut out, &index, &reader, &[], &context, &config)
                .unwrap();
        assert_eq!(written, 0);
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text.lines().count(), 1, "header only: {text}");
    }
}
