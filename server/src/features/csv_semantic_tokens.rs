//! Semantic tokens of the CSV data files. Only `ir.access.csv` has any: its `domain` column is a
//! domain about the model of the `model_id` column of the same row. `ir.access` exists from
//! Odoo 20, `ir.model.access.csv` has no such column and is left alone.

use std::ops::Range;
use std::path::Path;

use lsp_types::Range as LspRange;

use crate::core::file_mgr::FileInfoKey;
use crate::core::odoo::SyncOdoo;
use crate::core::symbols::symbol_keys::{SourceFileKey, XmlId};
use crate::features::features_utils::FeaturesUtils;
use crate::features::semantic_tokens::TokType;
use crate::features::xml_ast_utils::XmlAstUtils;
use crate::threads::SessionInfo;

pub struct CsvSemanticTokens {}

impl CsvSemanticTokens {

    /// Raw tokens of the CSV file, empty when it is not an `ir.access.csv` of a workspace of Odoo 20
    /// or later, or has no module.
    pub fn tokens(session: &mut SessionInfo, file_symbol: SourceFileKey, file_info: FileInfoKey) -> Vec<(LspRange, u32, u32)> {
        let is_ir_access = Path::new(session.st().path(file_symbol)).file_name().is_some_and(|name| name == "ir.access.csv");
        if !is_ir_access || session.sync_odoo.version < (20, 0) {
            return vec![];
        }
        let Some(module) = session.st().find_module(file_symbol) else {
            return vec![];
        };
        // The text is missing when the file is not valid UTF-8
        let Some(text) = session.file_mgr()[file_info].file_info_ast.text_document.as_ref().map(|td| td.contents().to_string()) else {
            return vec![];
        };
        let mut reader = csv::ReaderBuilder::new().quoting(true).flexible(true).from_reader(text.as_bytes());
        let Ok(headers) = reader.headers().cloned() else {
            return vec![];
        };
        let Some(domain_column) = headers.iter().position(|header| header == "domain") else {
            return vec![];
        };
        let Some((model_column, model_is_xml_id)) = headers.iter().enumerate().find_map(|(index, header)| match header {
            "model_id" => Some((index, false)),
            "model_id/id" | "model_id:id" => Some((index, true)),
            _ => None,
        }) else {
            return vec![];
        };

        let mut found: Vec<Range<usize>> = vec![];
        // A row that cannot be read (broken quoting) is skipped, the other rows keep their tokens
        for record in reader.records().filter_map(Result::ok) {
            let Some(start) = record.position().map(|position| position.byte() as usize) else { continue };
            let spans = Self::field_spans(&text, start);
            let (Some(domain_span), Some(model_span)) = (spans.get(domain_column), spans.get(model_column)) else { continue };
            let Some((domain, offsets)) = Self::decode_cell(&text, domain_span, record.get(domain_column)) else { continue };
            let Some((model_name, _)) = Self::decode_cell(&text, model_span, record.get(model_column)) else { continue };
            let model_name = model_name.trim();
            let model_name = if model_is_xml_id {
                match Self::model_of_xml_id(session, file_symbol, model_name, model_span.clone()) {
                    Some(name) => name,
                    None => continue,
                }
            } else {
                model_name.to_string()
            };
            if model_name.is_empty() {
                continue;
            }
            let Some(base) = FeaturesUtils::model_main_symbol(session, &model_name, Some(module)) else { continue };
            let spans = FeaturesUtils::domain_field_spans(&domain);
            for (range, _) in XmlAstUtils::field_path_segments(session, &domain, &offsets, 0, spans, base, Some(module)) {
                found.push(range);
            }
        }

        let encoding = session.sync_odoo.encoding;
        let file = &session.file_mgr()[file_info];
        found.into_iter().map(|range| (file.std_range_to_range(&range, encoding), TokType::OdooField as u32, 0)).collect()
    }

    /// The model of the `ir.model` an xml id (`model_res_partner`) names.
    fn model_of_xml_id(session: &mut SessionInfo, file_symbol: SourceFileKey, xml_id: &str, range: Range<usize>) -> Option<String> {
        let ids = SyncOdoo::get_xml_ids(session, file_symbol, xml_id, &range, &mut vec![]);
        for id in ids.iter_valid(session.st()) {
            if let XmlId::PythonClass(class) = id
                && let Some(model) = session.st()[class]._model.as_ref()
            {
                return Some(model.name.to_string());
            }
        }
        None
    }

    /// The byte range of each cell of the row starting at `start` (quotes included). The `csv`
    /// crate gives the position of a row, not of its cells.
    fn field_spans(text: &str, start: usize) -> Vec<Range<usize>> {
        let bytes = text.as_bytes();
        let mut index = start;
        // The position of a row can be the line ending of the previous one
        while matches!(bytes.get(index), Some(b'\r' | b'\n')) {
            index += 1;
        }
        let mut spans = vec![];
        loop {
            let cell_start = index;
            if bytes.get(index) == Some(&b'"') {
                index += 1;
                while let Some(&byte) = bytes.get(index) {
                    index += 1;
                    if byte == b'"' {
                        if bytes.get(index) == Some(&b'"') {
                            index += 1;
                        } else {
                            break;
                        }
                    }
                }
            }
            let cell_end = index;
            // What follows a closing quote is not part of the value; an unquoted cell runs to its delimiter
            while let Some(&byte) = bytes.get(index) {
                if matches!(byte, b',' | b'\r' | b'\n') {
                    break;
                }
                index += 1;
            }
            spans.push(cell_start..if bytes.get(cell_start) == Some(&b'"') { cell_end } else { index });
            if bytes.get(index) == Some(&b',') {
                index += 1;
            } else {
                return spans;
            }
        }
    }

    /// The value of the cell at `span` and, for each byte of it plus the end, its byte offset in
    /// `text`. `None` when the value is not the one `csv` read, so no offset can be trusted.
    fn decode_cell(text: &str, span: &Range<usize>, expected: Option<&str>) -> Option<(String, Vec<usize>)> {
        let raw = text.get(span.clone())?;
        let (inner, base) = match raw.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')) {
            Some(inner) if raw.len() >= 2 => (inner, span.start + 1),
            _ => (raw, span.start),
        };
        let quoted = base != span.start;
        let mut decoded = String::with_capacity(inner.len());
        let mut offsets = Vec::with_capacity(inner.len() + 1);
        let mut chars = inner.char_indices().peekable();
        while let Some((index, c)) = chars.next() {
            // `""` in a quoted cell is one quote
            let is_escape = quoted && c == '"' && chars.peek().is_some_and(|&(_, next)| next == '"');
            if is_escape {
                chars.next();
            }
            decoded.push(c);
            offsets.extend((0..c.len_utf8()).map(|byte| if is_escape { base + index } else { base + index + byte }));
        }
        offsets.push(base + inner.len());
        (expected == Some(decoded.as_str())).then_some((decoded, offsets))
    }
}
