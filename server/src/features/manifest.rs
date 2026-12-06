//! Completion and definition inside `__manifest__.py`: the keys of the manifest, the modules of
//! `depends` and `auto_install`, the value of `category` and the hooks naming functions of the
//! `__init__.py` of the module. The parsing of the manifest itself is in `core/symbols/manifest_create.rs`.

use std::sync::Mutex;

use lsp_types::{CompletionItem, CompletionItemKind, CompletionResponse};
use ruff_python_ast::{Expr, ExprDict, Stmt};
use ruff_text_size::{Ranged, TextRange};

use crate::constants::{OYarn, SymType};
use crate::core::evaluation::{EvaluationSymbolPtr, EvaluationSymbolWeak};
use crate::core::file_mgr::FileInfoKey;
use crate::core::symbols::manifest_create::MANIFEST_HOOK_KEYS;
use crate::core::symbols::symbol_keys::{ModuleKey, SourceFileKey, SymbolKey};
use crate::core::symbols::storage::SymbolTable;
use crate::features::goto_utils::{GotoSource, GotoSourceType};
use crate::threads::SessionInfo;
use crate::utils::{HashMap, HashSet};

/// Keys of `_DEFAULT_MANIFEST` in `odoo/modules/module.py` of Odoo 19, used only when that file cannot
/// be read (Odoo not loaded, or the dict not found in this version of Odoo).
const FALLBACK_KEYS: [&str; 30] = [
    "application", "assets", "auto_install", "bootstrap", "category", "cloc_exclude", "countries", "data", "demo",
    "demo_xml", "depends", "description", "external_dependencies", "images", "init_xml", "installable",
    "kpi_providers", "live_test_url", "post_init_hook", "post_load", "pre_init_hook", "sequence", "summary",
    "test", "uninstall_hook", "update_xml", "version", "web", "website", "theme_customizations",
];
/// Keys that Odoo requires or defaults in `load_manifest` without listing them in `_DEFAULT_MANIFEST`
const IMPLICIT_KEYS: [&str; 3] = ["name", "author", "license"];

/// Keys read from the Odoo that is loaded, with the path of the file they come from
static DEFAULT_KEYS_CACHE: Mutex<Option<(String, Vec<String>)>> = Mutex::new(None);

/// What is under the cursor in a manifest
enum ManifestCursor {
    /// A key of the top-level dict, with the other keys already written
    Key { existing: HashSet<String> },
    /// A module name in the list of `depends` or `auto_install`
    ModuleName,
    Category,
    /// The name of a hook function, with the manifest key it is the value of
    Hook { name: String, range: TextRange },
}

pub struct ManifestFeature;

impl ManifestFeature {
    fn contains(range: TextRange, offset: usize) -> bool {
        offset > range.start().to_usize() && offset <= range.end().to_usize()
    }

    /// Keys of `_DEFAULT_MANIFEST` of the loaded Odoo. The file is parsed on its own: the dict is a plain literal
    /// and no evaluation is needed.
    fn default_keys_from_odoo(session: &SessionInfo) -> Option<Vec<String>> {
        let odoo_path = session.sync_odoo.config.odoo_path()?;
        let module_py = std::path::Path::new(&odoo_path).join("odoo").join("modules").join("module.py");
        let module_py = module_py.to_str()?.to_string();
        if let Ok(cache) = DEFAULT_KEYS_CACHE.lock()
            && let Some((path, keys)) = cache.as_ref()
            && *path == module_py {
                return Some(keys.clone());
        }
        let text = std::fs::read_to_string(&module_py).ok()?;
        let parsed = ruff_python_parser::parse_module(&text).ok()?;
        let mut keys = None;
        for stmt in parsed.suite().iter() {
            let (target, value) = match stmt {
                Stmt::Assign(assign) => (assign.targets.first(), Some(assign.value.as_ref())),
                Stmt::AnnAssign(assign) => (Some(assign.target.as_ref()), assign.value.as_deref()),
                _ => continue,
            };
            if let (Some(Expr::Name(name)), Some(Expr::Dict(dict))) = (target, value)
                && name.id.as_str() == "_DEFAULT_MANIFEST" {
                    keys = Some(dict.items.iter()
                        .filter_map(|item| item.key.as_ref())
                        .filter_map(|key| key.as_string_literal_expr().map(|s| s.value.to_string()))
                        .collect::<Vec<_>>());
                    break;
            }
        }
        let keys = keys.filter(|keys| !keys.is_empty())?;
        if let Ok(mut cache) = DEFAULT_KEYS_CACHE.lock() {
            *cache = Some((module_py, keys.clone()));
        }
        Some(keys)
    }

    /// The keys offered in a manifest: those of the loaded Odoo, or a fixed list when Odoo is not available
    fn known_keys(session: &SessionInfo) -> Vec<String> {
        let mut keys = Self::default_keys_from_odoo(session)
            .unwrap_or_else(|| FALLBACK_KEYS.iter().map(|k| k.to_string()).collect());
        for implicit in IMPLICIT_KEYS {
            if !keys.iter().any(|k| k == implicit) {
                keys.push(implicit.to_string());
            }
        }
        keys.sort();
        keys.dedup();
        keys
    }

    /// The module of the manifest, when the file is a `__manifest__.py`. The symbol given for a manifest is
    /// the module itself (its `__init__.py`), so the manifest is recognized by the path of the file.
    fn manifest_module(session: &SessionInfo, file_symbol: SourceFileKey, file_info: FileInfoKey) -> Option<ModuleKey> {
        if !session.file_mgr()[file_info].uri.ends_with("__manifest__.py") {
            return None;
        }
        session.st().find_module(file_symbol)
    }

    fn top_level_dict(session: &SessionInfo, file_info: FileInfoKey) -> Option<ExprDict> {
        let py_ast = session.file_mgr()[file_info].file_info_ast.ast.as_py_ast().cloned()?;
        let stmts = py_ast.get_stmts();
        match stmts.first() {
            Some(Stmt::Expr(expr)) if stmts.len() == 1 => expr.value.as_dict_expr().cloned(),
            _ => None,
        }
    }

    fn cursor(dict: &ExprDict, offset: usize) -> Option<ManifestCursor> {
        for item in dict.items.iter() {
            if let Some(Expr::StringLiteral(key)) = item.key.as_ref() {
                if Self::contains(key.range, offset) {
                    let mut existing: HashSet<String> = HashSet::default();
                    for other in dict.items.iter() {
                        if let Some(Expr::StringLiteral(other_key)) = other.key.as_ref()
                            && other_key.range != key.range {
                                existing.insert(other_key.value.to_string());
                        }
                    }
                    return Some(ManifestCursor::Key { existing });
                }
                if !Self::contains(item.value.range(), offset) {
                    continue;
                }
                let key_str = key.value.to_str();
                if key_str == "depends" || key_str == "auto_install" {
                    if let Expr::List(list) = &item.value
                        && list.elts.iter().any(|elt| elt.is_string_literal_expr() && Self::contains(elt.range(), offset)) {
                            return Some(ManifestCursor::ModuleName);
                    }
                } else if key_str == "category" {
                    if item.value.is_string_literal_expr() {
                        return Some(ManifestCursor::Category);
                    }
                } else if MANIFEST_HOOK_KEYS.contains(&key_str)
                    && let Expr::StringLiteral(value) = &item.value {
                        return Some(ManifestCursor::Hook { name: value.value.to_string(), range: value.range });
                }
            }
        }
        None
    }

    /// Functions an import of `__init__.py` leads to, or the symbol itself when it is not an import
    fn resolve_hook_symbol(session: &mut SessionInfo, symbol: SymbolKey) -> Vec<SymbolKey> {
        let ptr = EvaluationSymbolPtr::WEAK(EvaluationSymbolWeak::new(symbol, None, false));
        SymbolTable::follow_imported_ref(&ptr, session, None).into_iter()
            .filter_map(|end| end.upgrade_weak(session.st()))
            .collect()
    }

    fn complete_keys(session: &SessionInfo, existing: &HashSet<String>) -> Vec<CompletionItem> {
        Self::known_keys(session).into_iter()
            .filter(|key| !existing.contains(key))
            .map(|key| CompletionItem {
                label: key,
                kind: Some(CompletionItemKind::PROPERTY),
                ..Default::default()
            }).collect()
    }

    /// Every module known except the current one and the modules that depend on it, as they would make a cycle
    fn complete_modules(session: &SessionInfo, module: ModuleKey) -> Vec<CompletionItem> {
        let st = session.st();
        let current = st[module].dir_name.clone();
        let mut items = vec![];
        for (name, weak) in session.sync_odoo.modules.iter() {
            let Some(other) = weak.upgrade(st) else { continue };
            let other_module = &st[other];
            if *name == current || other_module.get_all_depends().contains(&current) {
                continue;
            }
            let display = other_module.module_name.to_string();
            items.push(CompletionItem {
                label: name.to_string(),
                kind: Some(CompletionItemKind::MODULE),
                detail: (!display.is_empty()).then_some(display),
                ..Default::default()
            });
        }
        items.sort_by(|a, b| a.label.cmp(&b.label));
        items
    }

    /// The categories of the manifests of the other modules, once each
    fn complete_categories(session: &SessionInfo, module: ModuleKey) -> Vec<CompletionItem> {
        let st = session.st();
        let mut categories: HashSet<OYarn> = HashSet::default();
        for weak in session.sync_odoo.modules.values() {
            let Some(other) = weak.upgrade(st) else { continue };
            if other == module {
                continue;
            }
            if let Some(category) = st[other].category.as_ref().filter(|c| !c.is_empty()) {
                categories.insert(category.clone());
            }
        }
        let mut categories: Vec<OYarn> = categories.into_iter().collect();
        categories.sort();
        categories.into_iter().map(|category| CompletionItem {
            label: category.to_string(),
            kind: Some(CompletionItemKind::VALUE),
            ..Default::default()
        }).collect()
    }

    /// The top-level functions of the `__init__.py` of the module, imported ones included
    fn complete_hooks(session: &mut SessionInfo, module: ModuleKey) -> Vec<CompletionItem> {
        let visible: HashMap<OYarn, Vec<SymbolKey>> = session.st().get_all_visible_symbols(module.into(), "", u32::MAX);
        let mut names = vec![];
        for (name, symbols) in visible {
            let is_function = symbols.iter().any(|&symbol| {
                Self::resolve_hook_symbol(session, symbol).iter().any(|end| end.typ() == SymType::FUNCTION)
            });
            if is_function {
                names.push(name);
            }
        }
        names.sort();
        names.into_iter().map(|name| CompletionItem {
            label: name.to_string(),
            kind: Some(CompletionItemKind::FUNCTION),
            ..Default::default()
        }).collect()
    }

    /// Completion in a manifest. `None` when the file is not a manifest or the cursor is not on something it completes.
    pub fn complete(session: &mut SessionInfo, file_symbol: SourceFileKey, file_info: FileInfoKey, offset: usize) -> Option<CompletionResponse> {
        let module = Self::manifest_module(session, file_symbol, file_info)?;
        let dict = Self::top_level_dict(session, file_info)?;
        let items = match Self::cursor(&dict, offset)? {
            ManifestCursor::Key { existing } => Self::complete_keys(session, &existing),
            ManifestCursor::ModuleName => Self::complete_modules(session, module),
            ManifestCursor::Category => Self::complete_categories(session, module),
            ManifestCursor::Hook { .. } => Self::complete_hooks(session, module),
        };
        Some(CompletionResponse::Array(items))
    }

    /// Go to definition on a hook name: the function in `__init__.py`, or the one it imports.
    /// `None` when the cursor is not on a hook of a manifest.
    pub fn definition_sources(session: &mut SessionInfo, file_symbol: SourceFileKey, file_info: FileInfoKey, offset: usize) -> Option<Vec<GotoSource>> {
        let module = Self::manifest_module(session, file_symbol, file_info)?;
        let dict = Self::top_level_dict(session, file_info)?;
        let ManifestCursor::Hook { name, range } = Self::cursor(&dict, offset)? else {
            return None;
        };
        let encoding = session.sync_odoo.encoding;
        let origin = session.file_mgr()[file_info].text_range_to_range(range, encoding);
        let symbols = session.st().get_content_symbol(module.into(), &name, u32::MAX).symbols;
        let mut sources = vec![];
        for symbol in symbols {
            for end in Self::resolve_hook_symbol(session, symbol) {
                sources.push(GotoSource {
                    source: GotoSourceType::SymbolKey(end),
                    origin_selection_range: Some(origin),
                });
            }
        }
        Some(sources)
    }
}
