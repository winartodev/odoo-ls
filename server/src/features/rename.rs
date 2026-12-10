use std::{collections::HashMap, path::Path};

use lsp_types::{Location, MessageType, Position, PrepareRenameResponse, Range, TextEdit, Uri, WorkspaceEdit};
use ruff_python_ast::token::TokenKind;
use ruff_python_parser::{Mode, ParseOptions};
use ruff_text_size::Ranged;

use crate::{
    constants::{OYarn, SymType},
    core::{
        build_scheduler::BuildScheduler,
        file_mgr::{AstKind, FileInfo, FileInfoKey, FileMgr},
        odoo::SyncOdoo,
        symbols::{
            ModuleSymbol,
            storage::SymbolTable,
            symbol_keys::{ModelSymbolKey, ModuleKey, SourceFileKey, SymbolKey},
        },
    },
    features::{
        goto_utils::{GotoRequest, GotoSourceType, GotoUtils},
        references::ReferenceFeature,
    },
    threads::SessionInfo,
};

/// Python hard keywords: not usable as a field name
const PYTHON_KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif",
    "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda", "nonlocal", "not", "or",
    "pass", "raise", "return", "try", "while", "with", "yield",
];

enum TargetKind {
    /// An XML ID. The prefix of its `module.id` form is the module directory.
    XmlId { module_dir: OYarn, module: ModuleKey },
    /// A field of one model, declared by one or several classes of that model
    Field { model: OYarn, symbols: Vec<SymbolKey> },
    /// A model name
    Model,
}

/// What the cursor stands on, resolved to exactly one thing to rename.
struct Target {
    kind: TargetKind,
    /// Current name: the id without module prefix, the field name, or the model name
    name: OYarn,
    /// Files declaring it
    definition_paths: Vec<String>,
}

impl Target {
    fn label(&self) -> String {
        match &self.kind {
            TargetKind::XmlId { module_dir, .. } => format!("XML ID '{}.{}'", module_dir, self.name),
            TargetKind::Field { model, .. } => format!("field '{}' of model '{}'", self.name, model),
            TargetKind::Model => format!("model '{}'", self.name),
        }
    }
}

pub struct RenameFeature {}

impl RenameFeature {

    /// `textDocument/prepareRename`. `Ok(None)` when the position is not on something renamable.
    pub fn prepare_rename(session: &mut SessionInfo, file_symbol: SourceFileKey, file_info: FileInfoKey, line: u32, character: u32) -> Result<Option<PrepareRenameResponse>, String> {
        let Some(target) = Self::resolve_target(session, file_symbol, file_info, line, character)? else {
            return Ok(None);
        };
        Self::check_in_workspace(&*session, &target)?;
        let locations = Self::all_locations(session, &target, file_symbol, file_info, line, character);
        let Some((_, range)) = Self::locate_cursor(session, &target, &locations, file_info, line, character) else {
            return Ok(None);
        };
        let placeholder = Self::text_of(session, &FileMgr::uri2pathname(&Self::own_uri(session, file_info)), &range).unwrap_or_else(|| target.name.to_string());
        Ok(Some(PrepareRenameResponse::RangeWithPlaceholder { range, placeholder }))
    }

    /// `textDocument/rename`.
    pub fn rename(session: &mut SessionInfo, file_symbol: SourceFileKey, file_info: FileInfoKey, line: u32, character: u32, new_name: &str) -> Result<Option<WorkspaceEdit>, String> {
        let Some(target) = Self::resolve_target(session, file_symbol, file_info, line, character)? else {
            return Err("Rename is only supported on XML IDs, fields and models".to_string());
        };
        Self::check_in_workspace(&*session, &target)?;
        Self::validate_new_name(session, &target, new_name)?;
        let locations = Self::all_locations(session, &target, file_symbol, file_info, line, character);
        if Self::locate_cursor(session, &target, &locations, file_info, line, character).is_none() {
            return Err(format!("The cursor is not on a name of the {}", target.label()));
        }
        let mut changes: HashMap<Uri, Vec<TextEdit>> = HashMap::new();
        let mut skipped = 0;
        for location in locations.iter() {
            let in_workspace = session.file_mgr().is_in_workspace(&FileMgr::uri2pathname(location.uri.as_str()));
            let range = if in_workspace { Self::name_range(session, &target, location) } else { None };
            match range {
                Some(range) => changes.entry(location.uri.clone()).or_default().push(TextEdit { range, new_text: new_name.to_string() }),
                None => skipped += 1,
            }
        }
        if matches!(target.kind, TargetKind::Model) {
            // The `model_<name>` XML ID generated for the model follows it, only where it resolves to this very model
            let new_id = format!("model_{}", new_name.replace('.', "_"));
            for location in Self::model_id_locations(session, target.name.as_str()) {
                changes.entry(location.uri).or_default().push(TextEdit { range: location.range, new_text: new_id.clone() });
            }
        }
        for edits in changes.values_mut() {
            edits.sort_by_key(|e| (e.range.start.line, e.range.start.character));
            edits.dedup_by(|a, b| a.range == b.range);
        }
        if skipped > 0 {
            session.log_message(MessageType::WARNING, format!(
                "Rename of {}: {} usage(s) were left untouched (outside the workspace, or not a plain name)",
                target.label(), skipped));
        }
        Ok(Some(WorkspaceEdit { changes: Some(changes), document_changes: None, change_annotations: None }))
    }

    /// References, plus the usages of a field inside strings (domains, `related`, `depends`, ...) that
    /// `references` does not report.
    fn all_locations(session: &mut SessionInfo, target: &Target, file_symbol: SourceFileKey, file_info: FileInfoKey, line: u32, character: u32) -> Vec<Location> {
        let mut locations = ReferenceFeature::get_references(session, file_symbol, file_info, line, character).unwrap_or_default();
        if let TargetKind::Field { symbols, .. } = &target.kind {
            locations.extend(Self::field_string_locations(session, symbols, target.name.as_str()));
        }
        locations
    }

    fn own_uri(session: &SessionInfo, file_info: FileInfoKey) -> String {
        FileMgr::pathname2uri(&session.file_mgr()[file_info].uri).to_string()
    }

    /// Validate the new name for the kind of target, and refuse names already taken.
    fn validate_new_name(session: &mut SessionInfo, target: &Target, new_name: &str) -> Result<(), String> {
        match &target.kind {
            TargetKind::XmlId { module_dir, module } => {
                if new_name.is_empty() || !new_name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    return Err(format!("'{new_name}' is not a valid XML ID name: use only letters, digits and underscores. The module prefix cannot be changed by a rename"));
                }
                if ModuleSymbol::get_xml_id(session.st(), *module, new_name).is_some_and(|ids| !ids.is_empty(session.st())) {
                    return Err(format!("An XML ID '{}.{}' already exists", module_dir, new_name));
                }
            },
            TargetKind::Field { model, .. } => {
                let mut chars = new_name.chars();
                let valid = chars.next().is_some_and(|c| c.is_alphabetic() || c == '_') && chars.all(|c| c.is_alphanumeric() || c == '_');
                if !valid || PYTHON_KEYWORDS.contains(&new_name) {
                    return Err(format!("'{new_name}' is not a valid field name: it must be a Python identifier and not a Python keyword"));
                }
                let classes: Vec<SymbolKey> = match session.model_mgr().get_model_key(model) {
                    Some(model_key) => session.model_mgr()[model_key].get_model_symbols(session.st(), None)
                        .filter_map(|key| match key { ModelSymbolKey::Class(class) => Some(SymbolKey::Class(class)), _ => None })
                        .collect(),
                    None => vec![],
                };
                for class in classes {
                    let (members, _) = SymbolTable::get_member_symbol(session, class, new_name, None, false, false, false, false, false);
                    if !members.is_empty() {
                        return Err(format!("The model '{model}' already has a member named '{new_name}'"));
                    }
                }
            },
            TargetKind::Model => {
                let valid = !new_name.is_empty() && new_name.split('.').all(|part| !part.is_empty() && part.chars().all(|c| matches!(c, 'a'..='z' | '0'..='9' | '_')));
                if !valid {
                    return Err(format!("'{new_name}' is not a valid model name: use lowercase letters, digits and underscores, separated by single dots"));
                }
                if session.model_mgr().get_model_key(new_name).is_some() {
                    return Err(format!("A model '{new_name}' already exists"));
                }
            },
        }
        Ok(())
    }

    /// Find the single thing to rename under the cursor. `Ok(None)` when the cursor is not on an XML ID, a field or a model,
    /// `Err` when it resolves to several targets (not renamed on purpose, as it would be a guess).
    fn resolve_target(session: &mut SessionInfo, file_symbol: SourceFileKey, file_info: FileInfoKey, line: u32, character: u32) -> Result<Option<Target>, String> {
        BuildScheduler::process_rebuilds(session, false);
        let sources = match session.file_mgr()[file_info].file_info_ast.ast.kind() {
            AstKind::PythonAst => GotoUtils::get_symbols(session, GotoRequest::Definition, file_symbol, file_info, line, character),
            AstKind::XmlAst => GotoUtils::get_symbols_xml(session, file_symbol, file_info, line, character),
            AstKind::CsvAst => GotoUtils::get_symbols_csv(session, file_symbol, file_info, line, character),
            AstKind::Pending | AstKind::JsAst => return Ok(None),
        };
        let mut keys: Vec<SymbolKey> = vec![];
        for source in sources.iter() {
            match &source.source {
                GotoSourceType::SymbolKey(key) => if !keys.contains(key) { keys.push(*key) },
                GotoSourceType::Location { .. } => return Ok(None),
            }
        }
        if keys.is_empty() {
            return Ok(None);
        }
        if keys.iter().all(|key| key.as_xml_data_key().is_some()) {
            return Self::resolve_xml_id(session, &keys);
        }
        if keys.iter().all(|key| matches!(key, SymbolKey::Variable(_))) {
            return Self::resolve_field(session, &keys);
        }
        if keys.iter().all(|key| matches!(key, SymbolKey::Class(_))) {
            return Self::resolve_model(session, &keys);
        }
        Ok(None)
    }

    fn resolve_xml_id(session: &mut SessionInfo, keys: &[SymbolKey]) -> Result<Option<Target>, String> {
        if keys.len() > 1 {
            return Err("This XML ID resolves to several declarations: rename refused, as it would be a guess".to_string());
        }
        let key = keys[0];
        let Some(xml_data_key) = key.as_xml_data_key() else { return Ok(None) };
        let Some(id) = session.st().get_xml_id(xml_data_key) else {
            return Ok(None);
        };
        let Some(file) = session.st().get_file(key) else {
            return Err("Unable to locate the file declaring this XML ID".to_string());
        };
        let Some(module) = session.st().find_module(file) else {
            return Err("Unable to find the module declaring this XML ID".to_string());
        };
        Ok(Some(Target {
            kind: TargetKind::XmlId { module_dir: session.st()[module].dir_name.clone(), module },
            name: id,
            definition_paths: vec![session.st().file_path(file).to_string()],
        }))
    }

    /// Model name of the class of `key` (or of `key` itself when it is a class)
    fn model_name_of(session: &SessionInfo, key: SymbolKey) -> Option<OYarn> {
        let class = match key {
            SymbolKey::Class(_) => key,
            _ => session.st().get_in_parents(key, &[SymType::CLASS], true)?,
        };
        let SymbolKey::Class(class) = class else { return None };
        session.st()[class]._model.as_ref().map(|model| model.name.clone())
    }

    fn definition_paths(session: &SessionInfo, keys: &[SymbolKey]) -> Vec<String> {
        keys.iter().filter_map(|&key| session.st().get_file(key)).map(|file| session.st().file_path(file).to_string()).collect()
    }

    fn resolve_field(session: &mut SessionInfo, keys: &[SymbolKey]) -> Result<Option<Target>, String> {
        let mut name: Option<OYarn> = None;
        let mut model: Option<OYarn> = None;
        for &key in keys {
            let SymbolKey::Variable(variable) = key else { return Ok(None) };
            if !SymbolTable::is_field(session, key) {
                return Ok(None);
            }
            let Some(key_model) = Self::model_name_of(session, key) else { return Ok(None) };
            let key_name = session.st()[variable].name.clone();
            if name.as_ref().is_some_and(|n| *n != key_name) || model.as_ref().is_some_and(|m| *m != key_model) {
                return Err("This field resolves to several different fields: rename refused, as it would be a guess".to_string());
            }
            name = Some(key_name);
            model = Some(key_model);
        }
        let (Some(name), Some(model)) = (name, model) else { return Ok(None) };
        Ok(Some(Target { kind: TargetKind::Field { model, symbols: keys.to_vec() }, name, definition_paths: Self::definition_paths(session, keys) }))
    }

    fn resolve_model(session: &mut SessionInfo, keys: &[SymbolKey]) -> Result<Option<Target>, String> {
        let mut name: Option<OYarn> = None;
        for &key in keys {
            let Some(key_name) = Self::model_name_of(session, key) else { return Ok(None) };
            if name.as_ref().is_some_and(|n| *n != key_name) {
                return Err("This name resolves to several different models: rename refused, as it would be a guess".to_string());
            }
            name = Some(key_name);
        }
        let Some(name) = name else { return Ok(None) };
        // every class of the model is declared somewhere: all of them must be renamable
        let mut paths = Self::definition_paths(session, keys);
        if let Some(model_key) = session.model_mgr().get_model_key(&name) {
            let all: Vec<SymbolKey> = session.model_mgr()[model_key].get_model_symbols(session.st(), None).map(SymbolKey::from).collect();
            paths.extend(Self::definition_paths(session, &all));
        }
        paths.sort();
        paths.dedup();
        Ok(Some(Target { kind: TargetKind::Model, name, definition_paths: paths }))
    }

    fn check_in_workspace(session: &SessionInfo, target: &Target) -> Result<(), String> {
        match target.definition_paths.iter().find(|path| !session.file_mgr().is_in_workspace(path)) {
            None => Ok(()),
            Some(path) => Err(format!("Cannot rename the {}: it is declared outside of the workspace folders ({})", target.label(), path)),
        }
    }

    fn range_contains(range: &Range, position: &Position) -> bool {
        (position.line, position.character) >= (range.start.line, range.start.character)
            && (position.line, position.character) <= (range.end.line, range.end.character)
    }

    /// The location, among `locations`, where the cursor is, with the range of the name to replace there.
    fn locate_cursor(session: &mut SessionInfo, target: &Target, locations: &[Location], file_info: FileInfoKey, line: u32, character: u32) -> Option<(Location, Range)> {
        let own_path = session.file_mgr()[file_info].uri.clone();
        let cursor = Position::new(line, character);
        for location in locations.iter() {
            if FileMgr::uri2pathname(location.uri.as_str()) != own_path || !Self::range_contains(&location.range, &cursor) {
                continue;
            }
            if let Some(range) = Self::name_range(session, target, location) {
                return Some((location.clone(), range));
            }
        }
        None
    }

    /// Text covered by a single-line LSP range of a file
    fn text_of(session: &mut SessionInfo, path: &str, range: &Range) -> Option<String> {
        let (text, start, end) = Self::offsets(session, path, range)?;
        text.get(start..end).map(str::to_string)
    }

    fn offsets(session: &mut SessionInfo, path: &str, range: &Range) -> Option<(String, usize, usize)> {
        let encoding = session.sync_odoo.encoding;
        let file_info = session.file_mgr().get_file_info(path)?;
        let file = &session.file_mgr()[file_info];
        let text = file.file_info_ast.text_document.as_ref()?.contents().to_string();
        let start = file.position_to_offset(range.start.line, range.start.character, encoding);
        let end = file.position_to_offset(range.end.line, range.end.character, encoding);
        Some((text, start, end))
    }

    /// Where, inside the text of a reference, is the name to replace: `(start, length)` relative to `raw`.
    /// `None` when the text is not exactly the name being renamed (a variable holding it, a whole class,
    /// a list of ids in one cell, an escaped XML value, ...): such a usage is left alone rather than guessed.
    fn narrow(target: &Target, raw: &str) -> Option<(usize, usize)> {
        let (offset, inner) = match raw.as_bytes() {
            [q @ (b'"' | b'\''), .., last] if raw.len() >= 2 && q == last => (1, &raw[1..raw.len() - 1]),
            _ => (0, raw),
        };
        let name = target.name.as_str();
        match &target.kind {
            TargetKind::XmlId { module_dir, .. } => {
                if inner == name && !inner.contains('.') {
                    Some((offset, name.len()))
                } else if inner.strip_prefix(module_dir.as_str()).and_then(|rest| rest.strip_prefix('.')) == Some(name) {
                    Some((offset + module_dir.len() + 1, name.len()))
                } else {
                    None
                }
            },
            TargetKind::Model => (inner == name).then_some((offset, name.len())),
            TargetKind::Field { .. } => {
                if inner == name {
                    Some((offset, name.len()))
                } else if inner.strip_suffix(name).is_some_and(|rest| rest.ends_with('.')) {
                    // `record.field`, last segment of a dotted path
                    Some((offset + inner.len() - name.len(), name.len()))
                } else if inner.strip_prefix(name).is_some_and(|rest| rest.starts_with(['/', ':'])) {
                    // CSV header `field/id`
                    Some((offset, name.len()))
                } else {
                    None
                }
            },
        }
    }

    /// Range of the name to replace inside a location given by `references`
    fn name_range(session: &mut SessionInfo, target: &Target, location: &Location) -> Option<Range> {
        let path = FileMgr::uri2pathname(location.uri.as_str());
        let (text, start, end) = Self::offsets(session, &path, &location.range)?;
        let raw = text.get(start..end)?;
        let (rel_start, len) = Self::narrow(target, raw)?;
        let encoding = session.sync_odoo.encoding;
        let file_info = session.file_mgr().get_file_info(&path)?;
        let file = &session.file_mgr()[file_info];
        let from = start + rel_start;
        Some(Range {
            start: file.offset_to_position(from as u32, encoding),
            end: file.offset_to_position((from + len) as u32, encoding),
        })
    }

    /// Usages of the generated `model_<name>` XML ID of a model, in Python strings, XML and CSV, with or without a module prefix.
    /// Each whole-word occurrence is resolved the same way go to definition does and kept only when it lands on a class of
    /// that model, so an id of another model (`base.model_res_partner`) or a lookalike is never touched.
    /// The returned ranges cover the `model_<name>` part only.
    fn model_id_locations(session: &mut SessionInfo, model_name: &str) -> Vec<Location> {
        let id = format!("model_{}", model_name.replace('.', "_"));
        let mut result = vec![];
        let encoding = session.sync_odoo.encoding;
        let paths: Vec<String> = session.file_mgr().iter_file_keys()
            .map(|key| session.file_mgr()[*key].uri.clone())
            .filter(|path| [".py", ".xml", ".csv"].iter().any(|ext| path.ends_with(ext)) && session.file_mgr().is_in_workspace(path))
            .collect();
        for path in paths {
            let Some(file_info) = session.file_mgr().get_file_info(&path) else { continue };
            let Some(text) = session.file_mgr()[file_info].file_info_ast.text_document.as_ref().map(|td| td.contents().to_string()) else { continue };
            if !text.contains(&id) {
                continue;
            }
            let Some(file_symbol) = SyncOdoo::get_symbol_of_opened_file(session, Path::new(&path)) else { continue };
            if !session.file_mgr()[file_info].file_info_ast.ast.is_built() {
                FileInfo::prepare_ast(session, file_info);
            }
            let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
            let bytes = text.as_bytes();
            for (offset, _) in text.match_indices(&id) {
                let after = offset + id.len();
                if (offset > 0 && is_word(bytes[offset - 1])) || (after < bytes.len() && is_word(bytes[after])) {
                    continue;
                }
                let middle = session.file_mgr()[file_info].offset_to_position((offset + id.len() / 2) as u32, encoding);
                let sources = match session.file_mgr()[file_info].file_info_ast.ast.kind() {
                    AstKind::PythonAst => GotoUtils::get_symbols(session, GotoRequest::Definition, file_symbol, file_info, middle.line, middle.character),
                    AstKind::XmlAst => GotoUtils::get_symbols_xml(session, file_symbol, file_info, middle.line, middle.character),
                    AstKind::CsvAst => GotoUtils::get_symbols_csv(session, file_symbol, file_info, middle.line, middle.character),
                    AstKind::Pending | AstKind::JsAst => continue,
                };
                let keys: Vec<SymbolKey> = sources.iter().filter_map(|source| match &source.source {
                    GotoSourceType::SymbolKey(key) => Some(*key),
                    GotoSourceType::Location { .. } => None,
                }).collect();
                let hit = !keys.is_empty() && keys.len() == sources.len()
                    && keys.iter().all(|key| matches!(key, SymbolKey::Class(_)) && Self::model_name_of(session, *key).is_some_and(|name| name == model_name));
                if hit {
                    let file = &session.file_mgr()[file_info];
                    result.push(Location {
                        uri: FileMgr::pathname2uri(&path),
                        range: Range {
                            start: file.offset_to_position(offset as u32, encoding),
                            end: file.offset_to_position(after as u32, encoding),
                        },
                    });
                }
            }
        }
        result
    }

    /// Usages of a field inside Python strings (domains, `related`, `depends`, `mapped`, ...). `references` follows
    /// symbols and does not report them. Each whole-word occurrence of the name inside a string literal is resolved the same way
    /// go to definition does, and kept when it lands on the field.
    fn field_string_locations(session: &mut SessionInfo, field_symbols: &[SymbolKey], name: &str) -> Vec<Location> {
        let mut result = vec![];
        let encoding = session.sync_odoo.encoding;
        let paths: Vec<String> = session.file_mgr().iter_file_keys()
            .map(|key| session.file_mgr()[*key].uri.clone())
            .filter(|path| path.ends_with(".py") && session.file_mgr().is_in_workspace(path))
            .collect();
        for path in paths {
            let Some(file_info) = session.file_mgr().get_file_info(&path) else { continue };
            let Some(text) = session.file_mgr()[file_info].file_info_ast.text_document.as_ref().map(|td| td.contents().to_string()) else { continue };
            if !text.contains(name) {
                continue;
            }
            let Some(file_symbol) = SyncOdoo::get_symbol_of_opened_file(session, Path::new(&path)) else { continue };
            if !session.file_mgr()[file_info].file_info_ast.ast.is_built() {
                FileInfo::prepare_ast(session, file_info);
            }
            let parsed = ruff_python_parser::parse_unchecked(&text, ParseOptions::from(Mode::Module));
            let strings: Vec<(usize, usize)> = parsed.tokens().iter()
                .filter(|token| token.kind() == TokenKind::String)
                .map(|token| (token.range().start().to_usize(), token.range().end().to_usize()))
                .collect();
            for (start, end) in strings {
                let Some(literal) = text.get(start..end) else { continue };
                for (idx, _) in literal.match_indices(name) {
                    let bytes = literal.as_bytes();
                    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
                    let after = idx + name.len();
                    if (idx > 0 && is_word(bytes[idx - 1])) || (after < bytes.len() && is_word(bytes[after])) {
                        continue;
                    }
                    let offset = start + idx;
                    let middle = session.file_mgr()[file_info].offset_to_position((offset + name.len() / 2) as u32, encoding);
                    let sources = GotoUtils::get_symbols(session, GotoRequest::Definition, file_symbol, file_info, middle.line, middle.character);
                    let hit = sources.iter().any(|source| matches!(&source.source, GotoSourceType::SymbolKey(key) if field_symbols.contains(key)));
                    if hit {
                        let file = &session.file_mgr()[file_info];
                        result.push(Location {
                            uri: FileMgr::pathname2uri(&path),
                            range: Range {
                                start: file.offset_to_position(offset as u32, encoding),
                                end: file.offset_to_position((offset + name.len()) as u32, encoding),
                            },
                        });
                    }
                }
            }
        }
        result
    }
}
