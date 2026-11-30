use crate::{
    domain::{
        log_file::LogFile,
        row_handle::RowHandle,
        row_projection::{ProjectionToken, ProjectionTokenKind, RowProjection, RowProjectionPort},
    },
    error::LogViewError,
    infra::decoder::RowDecoder,
    render::{
        byte_renderer::render_line,
        render_span::{RenderConfig, RenderSpan},
    },
};

pub struct UnifiedRowProjector<'a> {
    log_file: &'a LogFile,
    decoder: &'a dyn RowDecoder,
    render_config: RenderConfig,
}

impl<'a> UnifiedRowProjector<'a> {
    pub fn new(
        log_file: &'a LogFile,
        decoder: &'a dyn RowDecoder,
        render_config: RenderConfig,
    ) -> Self {
        Self {
            log_file,
            decoder,
            render_config,
        }
    }
}

impl RowProjectionPort for UnifiedRowProjector<'_> {
    type Error = LogViewError;

    fn project(&self, handle: RowHandle) -> Result<RowProjection, Self::Error> {
        let raw = self.log_file.read_line_raw(handle.line_no)?;
        let decoded = self.decoder.decode_row(&raw)?;
        let visual_spans = render_line(&decoded.raw_text, &self.render_config);
        let visual = visual_spans
            .iter()
            .map(RenderSpan::text)
            .collect::<String>();

        let mut tokens = build_tokens_from_spans(&visual_spans);
        if decoded.render_metadata.has_invalid_bytes {
            tokens.push(ProjectionToken {
                kind: ProjectionTokenKind::InvalidByte,
                raw: "<invalid-bytes>".to_string(),
                display: "\\u{FFFD}".to_string(),
            });
        }

        Ok(RowProjection::new(handle, decoded.raw_text, visual, tokens))
    }
}

fn build_tokens_from_spans(spans: &[RenderSpan]) -> Vec<ProjectionToken> {
    spans
        .iter()
        .map(|span| match span {
            RenderSpan::Normal(s) => ProjectionToken {
                kind: ProjectionTokenKind::Text,
                raw: s.clone(),
                display: s.clone(),
            },
            RenderSpan::Replacement(s, _) => {
                let kind = classify_replacement_kind(s);
                ProjectionToken {
                    kind,
                    raw: s.clone(),
                    display: s.clone(),
                }
            }
            RenderSpan::NewlineSymbol(s) => ProjectionToken {
                kind: ProjectionTokenKind::Control,
                raw: s.clone(),
                display: s.clone(),
            },
            RenderSpan::Truncated { shown, total } => ProjectionToken {
                kind: ProjectionTokenKind::Control,
                raw: format!("truncated:{shown}/{total}"),
                display: "[truncated]".to_string(),
            },
        })
        .collect()
}

fn classify_replacement_kind(display: &str) -> ProjectionTokenKind {
    if display == "\\x00" {
        ProjectionTokenKind::Nul
    } else if display == "\\u{FFFD}" {
        ProjectionTokenKind::ReplacementChar
    } else if display.starts_with("\\x") {
        ProjectionTokenKind::Control
    } else {
        ProjectionTokenKind::Text
    }
}
