use lsp_types::{Location, LocationLink};

use crate::constants::{OYarn, SymType};
use crate::core::file_mgr::{AstKind, FileInfoKey};
use crate::core::model::ModelKey;
use crate::core::module_load_order::sort_by_load_order;
use crate::core::symbols::symbol_keys::{ClassKey, ModuleKey, SourceFileKey, SymbolKey};
use crate::features::goto_utils::{GotoRequest, GotoSource, GotoSourceType, GotoUtils};
use crate::core::model::Model;
use crate::threads::SessionInfo;
use crate::utils::{HashMap, HashSet};

/// One implementation found: where it is, and the module it lives in
pub struct ImplementationItem {
    pub module: OYarn,
    pub location: Location,
}

pub struct ImplementationFeature {}

impl ImplementationFeature {

    /// Go to implementation: from a model (its `_name`, a model string, its class) to the classes
    /// deriving from it through `_inherit`, or from a method of a model to the overrides of that
    /// method in those classes. Results follow the module load order.
    pub fn get_implementations(session: &mut SessionInfo,
        file_symbol: SourceFileKey,
        file_info: FileInfoKey,
        line: u32,
        character: u32
    ) -> Option<Vec<ImplementationItem>> {
        if session.file_mgr()[file_info].file_info_ast.ast.kind() != AstKind::PythonAst {
            return None;
        }
        let offset = session.file_mgr()[file_info].position_to_offset(line, character, session.sync_odoo.encoding) as u32;
        let file_module = session.st().find_module(file_symbol);
        // `References`, not `Definition`: on the name of a `def`, Definition goes to the overridden method
        let sources = GotoUtils::get_symbols(session, GotoRequest::References, file_symbol, file_info, line, character);
        let st = session.st();
        let mut targets: Vec<SymbolKey> = vec![];
        let mut method_name: Option<OYarn> = None;
        // (model, origin class, origin module): the origin class is excluded from the results.
        // On a model name the origin class is the one holding the cursor, removed below.
        let mut origins: Vec<(ModelKey, Option<ClassKey>, ModuleKey)> = vec![];
        let method_sources = sources.iter().filter_map(|source| match source.source {
            GotoSourceType::SymbolKey(symbol @ SymbolKey::Function(function_key)) => Some((symbol, function_key)),
            _ => None,
        });
        for (symbol, function_key) in method_sources {
            let Some(SymbolKey::Class(class_key)) = st.parent(symbol) else { continue };
            let Some(model_data) = &st[class_key]._model else { continue };
            let (Some(model_key), Some(module)) = (session.model_mgr().get_model_key(&model_data.name), st.find_module(class_key)) else { continue };
            method_name = Some(st[function_key].name.clone());
            origins.push((model_key, Some(class_key), module));
        }
        if method_name.is_none() {
            // A model: the class under the cursor is the origin, when there is one
            let module = file_module?;
            for source in sources.iter() {
                let GotoSourceType::SymbolKey(SymbolKey::Class(class_key)) = source.source else { continue };
                let Some(model_data) = &st[class_key]._model else { continue };
                let Some(model_key) = session.model_mgr().get_model_key(&model_data.name) else { continue };
                origins.push((model_key, None, module));
            }
        }
        if origins.is_empty() {
            return Some(vec![]);
        }
        let mut found: HashSet<ClassKey> = HashSet::default();
        for (model_key, _, origin_module) in origins.iter() {
            found.extend(Model::get_derived_classes(session, *model_key, *origin_module));
        }
        for (_, origin_class, _) in origins.iter() {
            if let Some(origin_class) = origin_class {
                found.remove(origin_class);
            }
        }
        if method_name.is_none() {
            // On a model name, the class holding the cursor is the origin
            let st = session.st();
            found.retain(|class_key| !(st.get_file((*class_key).into()) == Some(file_symbol) && st[*class_key].range.contains(offset.into())));
        }
        let st = session.st();
        for class_key in found {
            match &method_name {
                None => targets.push(class_key.into()),
                Some(name) => {
                    let body_end = st[class_key].body_range.end().into();
                    targets.extend(st.get_content_symbol(class_key.into(), name, body_end).symbols
                        .into_iter()
                        .filter(|symbol| symbol.typ() == SymType::FUNCTION));
                }
            }
        }

        let module_order = Self::module_load_order(session);
        let mut items: Vec<(usize, String, u32, ImplementationItem)> = vec![];
        for target in targets {
            let Some(module_key) = session.st().find_module(target) else { continue };
            let module = session.st()[module_key].dir_name.clone();
            let links = GotoUtils::goto_source_to_location(session, &GotoSource { source: GotoSourceType::SymbolKey(target), origin_selection_range: None });
            for LocationLink { target_uri, target_selection_range, .. } in links {
                let order = module_order.get(&module).copied().unwrap_or(usize::MAX);
                items.push((order, target_uri.to_string(), target_selection_range.start.line, ImplementationItem {
                    module: module.clone(),
                    location: Location { uri: target_uri, range: target_selection_range },
                }));
            }
        }
        items.sort_by(|a, b| (a.0, &a.1, a.2).cmp(&(b.0, &b.1, b.2)));
        Some(items.into_iter().map(|item| item.3).collect())
    }

    /// Position of each module in the Odoo load order
    fn module_load_order(session: &SessionInfo) -> HashMap<OYarn, usize> {
        let st = session.st();
        let mut nodes: Vec<(&str, Vec<&str>)> = vec![];
        for module in session.sync_odoo.modules.values() {
            let Some(module) = module.upgrade(st) else { continue };
            let module = &st[module];
            nodes.push((module.name.as_str(), module.depends.iter().map(|(dep, _)| dep.as_str()).collect()));
        }
        if !nodes.iter().any(|(name, _)| *name == "base") {
            nodes.push(("base", vec![]));
        }
        let sort_result = sort_by_load_order(nodes);
        sort_result.sorted.iter().chain(sort_result.invalid.iter())
            .enumerate()
            .map(|(index, name)| (crate::oyarn!("{}", name), index))
            .collect()
    }
}
