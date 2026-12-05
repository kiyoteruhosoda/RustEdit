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
mod tests;
