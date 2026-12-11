use lsp_types::{CodeLens, Command, Location, Range};
use ruff_text_size::TextRange;
use serde_json::json;

use crate::{
    constants::OYarn,
    core::{
        file_mgr::{FileInfoKey, FileMgr},
        symbols::symbol_keys::{ClassKey, FunctionKey, ModelSymbolKey, SourceFileKey, SymbolKey},
    },
    features::goto_utils::GotoUtils,
    threads::SessionInfo,
};

/// Command run by the client when a lens is clicked: show the targets in a peek view.
/// Understood by VS Code, other clients simply show the title.
const SHOW_LOCATIONS_COMMAND: &str = "editor.action.goToLocations";
/// Max number of targets attached to one lens, so a lens never reads many files.
const MAX_TARGETS: usize = 20;

pub struct CodeLensFeature;

impl CodeLensFeature {

    /// Lenses of the methods of the model classes of a Python file: "Overrides X in Y" (the method
    /// of the closest ancestor in the model MRO) and "N override(s)" (the same method in classes of
    /// the same model, in the modules that depend on this one). Only symbols already in memory are
    /// browsed, no other request is made. Empty unless the `code_lens` setting is on.
    pub fn get_lenses(session: &mut SessionInfo, file_symbol: SourceFileKey, file_info: FileInfoKey) -> Vec<CodeLens> {
        if !session.sync_odoo.config.is_code_lens_enabled() {
            return vec![];
        }
        let SourceFileKey::File(_) = file_symbol else {
            return vec![];
        };
        let path = session.file_mgr()[file_info].uri.clone();
        let mut lenses = vec![];
        let classes = session.st().iter_classes(file_symbol.into());
        for class in classes {
            if session.st()[class]._model.is_none() {
                continue;
            }
            for function in CodeLensFeature::own_functions(session, class) {
                let function = SymbolKey::Function(function);
                if !session.st().has_range(function) {
                    continue;
                }
                let start = session.st().range(function).start();
                let range = session.file_mgr()[file_info].text_range_to_range(TextRange::empty(start), session.sync_odoo.encoding);
                let mut overridden = GotoUtils::overridden_methods(session, function);
                overridden.retain(|sym| session.st().has_range(*sym));
                overridden.truncate(MAX_TARGETS);
                if let Some(first) = overridden.first() {
                    let name = session.st().name(function).to_string();
                    let place = CodeLensFeature::place_name(session, *first);
                    let locations = CodeLensFeature::locations(session, &overridden);
                    lenses.push(CodeLensFeature::lens(range, format!("Overrides {name} in {place}"), &path, locations));
                }
                let overriders = CodeLensFeature::overriders(session, class, function);
                if !overriders.is_empty() {
                    let title = match overriders.len() {
                        1 => "1 override".to_string(),
                        n => format!("{n} overrides"),
                    };
                    let locations = CodeLensFeature::locations(session, &overriders);
                    lenses.push(CodeLensFeature::lens(range, title, &path, locations));
                }
            }
        }
        lenses
    }

    fn own_functions(session: &SessionInfo, class: ClassKey) -> Vec<FunctionKey> {
        session.st().iter_symbols(class.into()).flat_map(|(_, sections)| sections.values())
            .flatten()
            .filter_map(|sym| match sym {
                SymbolKey::Function(f) => Some(*f),
                _ => None,
            })
            .collect()
    }

    /// Methods named like `function`, defined by the classes of the same model that live in a
    /// module depending on the module of `class` (the ones that override it).
    fn overriders(session: &SessionInfo, class: ClassKey, function: SymbolKey) -> Vec<SymbolKey> {
        let st = session.st();
        let Some(model_name) = st[class]._model.as_ref().map(|m| m.name.clone()) else {
            return vec![];
        };
        let Some(module) = st.find_module(class) else {
            return vec![];
        };
        let module_name: OYarn = st[module].dir_name.clone();
        let name = st.name(function).clone();
        let Some(model) = session.model_mgr().get_model(&model_name) else {
            return vec![];
        };
        let mut res = vec![];
        for symbol in model.get_model_symbols(st, None) {
            let ModelSymbolKey::Class(other) = symbol else {
                continue;
            };
            if other == class {
                continue;
            }
            let Some(other_module) = st.find_module(other) else {
                continue;
            };
            if other_module == module || !st[other_module].get_all_depends().contains(&module_name) {
                continue;
            }
            let Some(sections) = st.iter_symbols(other.into()).find(|(n, _)| **n == name).map(|(_, s)| s) else {
                continue;
            };
            if let Some(found) = sections.values().flatten().find(|sym| matches!(sym, SymbolKey::Function(_))) {
                res.push(*found);
            }
        }
        res.truncate(MAX_TARGETS);
        res
    }

    /// Name of the module of a symbol, or of its class when it is outside any module (Odoo core).
    fn place_name(session: &SessionInfo, symbol: SymbolKey) -> String {
        let st = session.st();
        match st.find_module(symbol) {
            Some(module) => st[module].dir_name.to_string(),
            None => match st.parent(symbol) {
                Some(parent @ SymbolKey::Class(_)) => st.name(parent).to_string(),
                _ => st.name(symbol).to_string(),
            },
        }
    }

    fn locations(session: &mut SessionInfo, symbols: &[SymbolKey]) -> Vec<Location> {
        let mut res = vec![];
        for symbol in symbols {
            let Some(file) = session.st().get_file(*symbol) else {
                continue;
            };
            let path = session.st().file_path(file).to_string();
            let start = session.st().range(*symbol).start();
            let range = FileMgr::text_range_to_range(session, &path, TextRange::empty(start));
            res.push(Location { uri: FileMgr::pathname2uri(&path), range });
        }
        res
    }

    fn lens(range: Range, title: String, path: &str, locations: Vec<Location>) -> CodeLens {
        let uri = FileMgr::pathname2uri(path);
        let position = range.start;
        CodeLens {
            range,
            command: Some(Command {
                title,
                command: SHOW_LOCATIONS_COMMAND.to_string(),
                arguments: Some(vec![json!(uri), json!(position), json!(locations), json!("peek")]),
            }),
            data: None,
        }
    }
}
