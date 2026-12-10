use std::fs;
use std::path::Path;

use lsp_types::{
    PartialResultParams, Position, Range, SemanticTokenModifier, SemanticTokenType, SemanticTokensParams,
    SemanticTokensResult, TextDocumentIdentifier, WorkDoneProgressParams,
};
use odoo_ls_server::core::file_mgr::FileMgr;
use odoo_ls_server::core::odoo::Odoo;
use odoo_ls_server::core::text_document::TextDocument;
use odoo_ls_server::features::semantic_tokens::{line_length, SemanticTokensFeature};
use ruff_source_file::PositionEncoding;
use odoo_ls_server::threads::SessionInfo;
use odoo_ls_server::utils::PathSanitizer;

use crate::common::{create_init_session, setup_server};


const CLASS: SemanticTokenType = SemanticTokenType::CLASS;
const FUNCTION: SemanticTokenType = SemanticTokenType::FUNCTION;
const METHOD: SemanticTokenType = SemanticTokenType::METHOD;
const NAMESPACE: SemanticTokenType = SemanticTokenType::NAMESPACE;
const PARAMETER: SemanticTokenType = SemanticTokenType::PARAMETER;
const PROPERTY: SemanticTokenType = SemanticTokenType::PROPERTY;
// Odoo-specific types, used for the Odoo meaning of the content of a string
fn odoo_type(name: &'static str) -> SemanticTokenType { SemanticTokenType::new(name) }

const DECLARATION: SemanticTokenModifier = SemanticTokenModifier::DECLARATION;
const STATIC: SemanticTokenModifier = SemanticTokenModifier::STATIC;

/// Semantic tokens of the Python files of `module_semantic_tokens`. Starting a server with Odoo
/// is expensive, so everything shares one setup: the `check_*` functions below are ordinary
/// functions, one per family of tokens, and each file is requested exactly once — like a client.
#[test]
fn test_semantic_tokens_python() {
    let (mut odoo, config) = setup_server(true);
    let mut session = create_init_session(&mut odoo, config);
    let module = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests").join("data").join("addons").join("module_semantic_tokens");

    let main = TokenFile::load(&mut session, &module.join("models").join("sem_tokens_main.py").sanitize());
    let manifest = TokenFile::load(&mut session, &module.join("__manifest__.py").sanitize());

    let calls = TokenFile::load(&mut session, &module.join("models").join("sem_tokens_calls.py").sanitize());

    // Loaded last: an offset landing inside one of its multi-byte characters panics
    let non_ascii = TokenFile::load(&mut session, &module.join("models").join("sem_tokens_non_ascii.py").sanitize());

    check_parameter_declarations(&main);
    check_parameter_usages(&main);
    check_class_tokens(&main);
    check_function_and_method_tokens(&main);
    check_property_tokens(&main);
    check_namespace_tokens(&main);
    check_names_left_to_the_grammar(&main);
    check_decorators_left_to_the_grammar(&main);
    check_model_string_tokens(&main);
    check_field_path_string_tokens(&main);
    check_xml_id_string_tokens(&main);
    check_import_shim_tokens(&main);
    check_manifest_module_strings(&manifest);
    check_call_context_tokens(&calls);
    check_concatenated_field_path_tokens(&main);
    check_quoted_field_path_tokens(&main);
    check_escaped_field_path_tokens(&main);
    check_non_ascii_concatenated_tokens(&non_ascii);
}

/// Semantic tokens of the XML data/view file and of the domains of `module_semantic_tokens_xml`.
#[test]
fn test_semantic_tokens_xml_and_domain() {
    let (mut odoo, config) = setup_server(true);
    let mut session = create_init_session(&mut odoo, config);
    let module = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests").join("data").join("addons").join("module_semantic_tokens_xml");

    let domains = TokenFile::load(&mut session, &module.join("models").join("sem_tokens_domain.py").sanitize());
    let views = TokenFile::load(&mut session, &module.join("views").join("sem_tokens_xml_views.xml").sanitize());
    let audit = TokenFile::load(&mut session, &module.join("models").join("sem_tokens_audit.py").sanitize());
    let audit_views = TokenFile::load(&mut session, &module.join("views").join("sem_tokens_xml_audit.xml").sanitize());
    let expressions = TokenFile::load(&mut session, &module.join("views").join("sem_tokens_xml_expressions.xml").sanitize());
    // Loaded as a client would after a keystroke: the document is not valid XML
    let broken = module.join("views").join("sem_tokens_xml_broken.xml").sanitize();

    check_python_string_domain_tokens(&domains);
    check_python_list_domain_tokens(&domains);
    check_xml_model_tokens(&views);
    check_xml_field_tokens(&views);
    check_xml_ref_tokens(&views);
    check_xml_domain_tokens(&views);
    check_xml_domain_entity_and_non_ascii_tokens(&views);
    check_invalid_xml_does_not_panic(&mut session, &broken);
    check_domain_literal_forms_tokens(&audit);
    check_field_keyword_and_decorator_tokens(&audit);
    check_lambda_tokens(&audit);
    check_names_without_resolution_stay_plain(&audit);
    check_xml_button_tokens(&audit_views);
    check_xml_groups_tokens(&audit_views);
    check_xml_format_and_eval_ref_tokens(&audit_views);
    check_xml_expression_tokens(&expressions);
}

/// A domain of a relational field written as a tuple, a concatenation, in `ui_domain=` or as a
/// string there gets the same tokens as the list and string forms of `domain=`.
fn check_domain_literal_forms_tokens(audit: &TokenFile) {
    let field = odoo_type("odooField");
    check(audit, 55, "bom_id", Some((field.clone(), &[])));
    check(audit, 55, "parent_id", Some((field.clone(), &[])));
    check(audit, 56, "state", Some((field.clone(), &[])));
    check(audit, 57, "parent_id", Some((field.clone(), &[])));
    check(audit, 58, "bom_id", Some((field.clone(), &[])));
    check(audit, 58, "state", Some((field.clone(), &[])));
    // Logical operators are left alone, an unknown field too
    check(audit, 59, "bom_id", Some((field.clone(), &[])));
    check(audit, 59, "'|'", None);
    check(audit, 59, "no_such", None);
    check(audit, 60, "other_id", Some((field.clone(), &[])));
    check(audit, 60, "other_name", Some((field.clone(), &[])));
    check(audit, 61, "state", Some((field.clone(), &[])));
    // The domain of a One2many is about its comodel as well, a field without a comodel has none
    check(audit, 62, "state", Some((field, &[])));
    check(audit, 63, "state", None);
}

/// Field names given to the `fields.*` keywords and to `api.*` decorators.
fn check_field_keyword_and_decorator_tokens(audit: &TokenFile) {
    let field = odoo_type("odooField");
    let method = odoo_type("odooMethod");
    check(audit, 17, "'parent_id'", Some((field.clone(), &[])));
    check(audit, 18, "'bom_id'", Some((field.clone(), &[])));
    check(audit, 19, "other_id", Some((field.clone(), &[])));
    check(audit, 19, "other_name", Some((field.clone(), &[])));
    check(audit, 20, "'_compute_computed'", Some((method.clone(), &[])));
    check(audit, 20, "'_inverse_computed'", Some((method.clone(), &[])));
    check(audit, 20, "'_search_computed'", Some((method, &[])));
    check_nth(audit, 22, "other_id", 1, Some((field.clone(), &[])));
    check(audit, 22, "other_name", Some((field.clone(), &[])));
    check(audit, 22, "title", Some((field.clone(), &[])));
    check(audit, 39, "'title'", Some((field.clone(), &[])));
    check(audit, 43, "'title'", Some((field.clone(), &[])));
    check(audit, 43, "'sibling_id'", Some((field, &[])));
}

/// The parameter of a lambda has the type of the recordset: its attributes are properties, and
/// the parameter keeps its `parameter` tokens.
fn check_lambda_tokens(audit: &TokenFile) {
    check_nth(audit, 27, "audit", 1, Some((PARAMETER, &[DECLARATION])));
    check_nth(audit, 27, "audit", 2, Some((PARAMETER, &[])));
    check(audit, 27, "title", Some((PROPERTY, &[])));
    check(audit, 28, "sibling_id", Some((PROPERTY, &[])));
    check(audit, 28, "title", Some((PROPERTY, &[])));
    check(audit, 29, "title", Some((PROPERTY, &[])));
}

/// Names that Definition cannot follow stay with the grammar: a field name given as a plain
/// string to `mapped`, `sorted`, `filtered`, `write`, `_rec_name`, `_order` and the delegate
/// field of `_inherits` has no resolution, so it gets no token.
fn check_names_without_resolution_stay_plain(audit: &TokenFile) {
    check(audit, 10, "'title'", None);
    check(audit, 11, "'title desc, state'", None);
    check(audit, 12, "'delegate_id'", None);
    check(audit, 26, "'other_id.other_name'", None);
    check(audit, 30, "'title'", None);
    check(audit, 31, "'title'", None);
    check(audit, 34, "'title'", None);
}

/// PRD-25 tahap B: the names of the fields in the modifiers and the context of a view arch, in the
/// text of `<attribute>` of an inheriting view and in the domains held by the text of a record.
fn check_xml_expression_tokens(views: &TokenFile) {
    let field = odoo_type("odooField");
    let f = || Some((field.clone(), &[][..]));
    // AC5: only the name of the field
    check_nth(views, 7, "state", 2, f());
    check(views, 7, "'draft'", None);
    check(views, 7, "==", None);
    // AC6
    check(views, 8, "state", f());
    check(views, 8, "no_such_field", None);
    // AC7: bound names and the variables of the context
    check(views, 9, "parent_id", f());
    check(views, 9, "x for x", None);
    check(views, 9, "uid", None);
    check(views, 9, "context_today", None);
    check(views, 9, "True", None);
    check(views, 10, "state", f());
    check(views, 10, "lambda y: y", None);
    // AC9: an entity before the name, accents, a value on several lines
    check(views, 11, "bom_id", f());
    check(views, 11, "state", f());
    check_nth(views, 12, "state", 2, f());
    check(views, 12, "bom_id", f());
    check(views, 14, "state", f());
    check(views, 15, "bom_id", f());
    check_nth(views, 16, "state", 2, f());
    check(views, 16, "parent.state", None);
    // The context: values are read, keys, strings and what follows a dot are not
    check_nth(views, 17, "state", 1, None);
    check_nth(views, 17, "state", 2, f());
    check_nth(views, 17, "state", 3, None);
    check(views, 17, "parent_id", f());
    // `attrs` (Odoo 16 and before): the field paths of its domains
    check(views, 18, "bom_id", f());
    check(views, 18, "parent_id", f());
    check_nth(views, 18, "state", 2, f());
    // AC11-like: the sub-view of a field has another model
    check_nth(views, 21, "state", 2, None);
    // AC10: half typed expression, the rest of the file keeps its tokens
    check_nth(views, 24, "state", 2, None);
    check_nth(views, 25, "parent_id", 2, f());
    check(views, 25, "bom_id", f());
    // AC8: `<attribute>` of a view that inherits the model of its parent, with and without CDATA
    check(views, 34, "state", f());
    check(views, 34, "no_such", None);
    check(views, 37, "bom_id", f());
    check(views, 37, "parent_id", f());
    check(views, 40, "state", f());
    check_nth(views, 43, "state", 2, None);
    check(views, 46, "state", None);
    check(views, 47, "state", None);
    // AC11: a view with no model, own or inherited
    check_nth(views, 55, "state", 2, None);
    // AC8: domains in the text of records, with entities, CDATA and accents
    check(views, 62, "state", f());
    check(views, 62, "other_id", f());
    check(views, 62, "other_name", f());
    check(views, 67, "bom_id", f());
    check(views, 67, "parent_id", f());
    check(views, 67, "state", f());
    check(views, 72, "state", f());
    check(views, 72, "bom_id", f());
}

/// `<button name>` of a view is a method of the model of the view, unless the button runs an
/// action: then the name is an action reference.
fn check_xml_button_tokens(views: &TokenFile) {
    let method = odoo_type("odooMethod");
    check_nth(views, 7, "action_audit", 1, Some((method.clone(), &[])));
    check(views, 8, "no_such_method", None);
    check(views, 11, "action_audit", None);
    check(views, 12, "action_audit", Some((method, &[])));
}

/// `groups` holds an xml id on `<button>`, `<menuitem>` and `<template>`: coloured when it exists.
fn check_xml_groups_tokens(views: &TokenFile) {
    let xml_id = odoo_type("odooXmlId");
    check(views, 7, "base.group_user", Some((xml_id.clone(), &[])));
    check(views, 8, "base.no_such_group", None);
    check(views, 22, "base.group_user", Some((xml_id.clone(), &[])));
    check(views, 23, "base.no_such_group", None);
    check(views, 24, "base.group_user", Some((xml_id, &[])));
}

/// The `%(xml_id)d` of a button and the `ref('xml_id')` of `eval`: coloured on the id only, and
/// only when the record exists. A call that is not closed yet is left alone.
fn check_xml_format_and_eval_ref_tokens(views: &TokenFile) {
    let xml_id = odoo_type("odooXmlId");
    check(views, 9, "sem_xml_action", Some((xml_id.clone(), &[])));
    check(views, 10, "no_such_action", None);
    check(views, 17, "sem_xml_partner", Some((xml_id.clone(), &[])));
    check(views, 18, "base.main_company", Some((xml_id, &[])));
    check(views, 18, "base.no_such", None);
    check(views, 19, "missing", None);
    check(views, 20, "sem_xml_partner", None);
}

/// A domain written as a string on a relational field: the first element of each term is a field
/// path of the comodel, coloured per segment. Operators and values stay with the grammar.
fn check_python_string_domain_tokens(domains: &TokenFile) {
    let field = odoo_type("odooField");
    check_nth(domains, 14, "bom_id", 1, Some((field.clone(), &[])));
    check_nth(domains, 14, "'='", 1, None);
    check_nth(domains, 14, "bom_id", 2, None);
    check(domains, 14, "parent_id", Some((field.clone(), &[])));
    // The path is walked through the comodels, a segment that does not exist stops it
    check(domains, 15, "other_id", Some((field.clone(), &[])));
    check(domains, 15, "other_name", Some((field.clone(), &[])));
    check(domains, 16, "other_id", Some((field.clone(), &[])));
    check(domains, 16, "no_such", None);
    check(domains, 16, "other_name", None);
    // The domain is checked against the comodel, not against the model holding the field
    check(domains, 18, "other_name", Some((field.clone(), &[])));
    check(domains, 18, "state", None);
    // Left alone: a string that is not a domain, a field that has no comodel
    check(domains, 19, "state", None);
    check(domains, 20, "state", None);
}

/// A domain written as a list on a field, and the one of `search`, share the same type.
fn check_python_list_domain_tokens(domains: &TokenFile) {
    let field = odoo_type("odooField");
    check(domains, 17, "state", Some((field.clone(), &[])));
    check(domains, 23, "state", Some((field.clone(), &[])));
    check(domains, 23, "other_id", Some((field.clone(), &[])));
    check(domains, 23, "other_name", Some((field, &[])));
}

/// A model name in `model=` and in the text of `<field name="model">` / `res_model`.
fn check_xml_model_tokens(views: &TokenFile) {
    let model = odoo_type("odooModel");
    check(views, 2, "res.partner", Some((model.clone(), &[])));
    check(views, 8, "ir.ui.view", Some((model.clone(), &[])));
    check(views, 10, "sem.tokens.domain", Some((model.clone(), &[])));
    check(views, 35, "sem.tokens.domain", Some((model, &[])));
    check(views, 3, "Sem Partner", None);
}

/// `<field name>` is coloured against the model of the record; an unknown field stays plain.
fn check_xml_field_tokens(views: &TokenFile) {
    let field = odoo_type("odooField");
    check_nth(views, 3, "name", 2, Some((field.clone(), &[])));
    check(views, 4, "parent_id", Some((field.clone(), &[])));
    check(views, 6, "no_such_field", None);
    // Inside an arch the model is the one the view targets
    check(views, 13, "linked_id", Some((field.clone(), &[])));
    check_nth(views, 19, "state", 1, Some((field.clone(), &[])));
    check(views, 26, "inherit_id", Some((field, &[])));
}

/// An xml id is coloured only when the record exists, wherever the XML data holds one.
fn check_xml_ref_tokens(views: &TokenFile) {
    let xml_id = odoo_type("odooXmlId");
    check(views, 4, "sem_xml_partner", Some((xml_id.clone(), &[])));
    check(views, 5, "base.main_company", Some((xml_id.clone(), &[])));
    check(views, 6, "base.no_such_record", None);
    check(views, 26, "sem_xml_view", Some((xml_id.clone(), &[])));
    check(views, 38, "sem_xml_menu_root", Some((xml_id.clone(), &[])));
    check(views, 38, "sem_xml_action", Some((xml_id.clone(), &[])));
    check(views, 39, "base.no_such_menu", None);
    check(views, 39, "no_such_action", None);
    check_nth(views, 43, "sem_xml_template", 2, Some((xml_id, &[])));
    check(views, 44, "sem_xml_template_missing", None);
}

/// `domain` in an arch: the comodel of the field it sits on, `filter_domain`/`filter` use the model
/// of the view.
fn check_xml_domain_tokens(views: &TokenFile) {
    let field = odoo_type("odooField");
    check_nth(views, 13, "bom_id", 1, Some((field.clone(), &[])));
    check_nth(views, 13, "'='", 1, None);
    check_nth(views, 13, "bom_id", 2, None);
    check(views, 13, "parent_id", Some((field.clone(), &[])));
    check(views, 14, "other_name", Some((field.clone(), &[])));
    check(views, 14, "no_such", None);
    check_nth(views, 15, "other_id", 1, Some((field.clone(), &[])));
    check_nth(views, 15, "other_name", 1, Some((field.clone(), &[])));
    check_nth(views, 15, "other_id", 2, Some((field.clone(), &[])));
    check(views, 15, "no_such", None);
    check_nth(views, 15, "other_name", 2, None);
    // `state` is a Char: no comodel, so no domain to colour
    check_nth(views, 19, "state", 2, None);
    check(views, 29, "state", Some((field.clone(), &[])));
    // The domain of a `<filter>` and the `filter_domain` of a `<field>` are about the model of the view
    check(views, 50, "state", Some((field.clone(), &[])));
    check(views, 50, "other_name", Some((field.clone(), &[])));
    check(views, 51, "parent_id", Some((field, &[])));
}

/// A domain whose quotes are written as entities, on a line with non-ASCII characters before it:
/// the token sits on the field name, not shifted by the entities or by a multi-byte character.
fn check_xml_domain_entity_and_non_ascii_tokens(views: &TokenFile) {
    let field = odoo_type("odooField");
    check(views, 16, "bom_id", Some((field.clone(), &[])));
    check(views, 17, "bom_id", Some((field.clone(), &[])));
    check(views, 18, "bom_id", Some((field, &[])));
}

/// A document that is not well-formed must not panic the server.
fn check_invalid_xml_does_not_panic(session: &mut SessionInfo, path: &str) {
    let params = SemanticTokensParams {
        text_document: TextDocumentIdentifier { uri: FileMgr::pathname2uri(path) },
        work_done_progress_params: WorkDoneProgressParams::default(),
        partial_result_params: PartialResultParams::default(),
    };
    assert!(Odoo::handle_semantic_tokens(session, params).is_ok());
}

/// Signature bindings are coloured directly, without resolution: one `parameter` token with the
/// `declaration` modifier per binding, whatever its kind. `self`/`cls` are left to the grammar,
/// which has a dedicated rule for them, and so is the function name itself.
fn check_parameter_declarations(main: &TokenFile) {
    check(main, 11, "alpha", Some((PARAMETER, &[DECLARATION])));
    check(main, 11, "beta", Some((PARAMETER, &[DECLARATION])));
    check(main, 11, "star_args", Some((PARAMETER, &[DECLARATION])));
    check(main, 11, "kw_only", Some((PARAMETER, &[DECLARATION])));
    check(main, 11, "star_kwargs", Some((PARAMETER, &[DECLARATION])));
    check(main, 11, "free_function", None);
    check(main, 15, "positional", Some((PARAMETER, &[DECLARATION])));
    check(main, 15, "standard", Some((PARAMETER, &[DECLARATION])));
    check(main, 19, "with_annotation", Some((PARAMETER, &[DECLARATION])));
    check(main, 23, "lambda_param", Some((PARAMETER, &[DECLARATION])));
    check(main, 57, "param", Some((PARAMETER, &[DECLARATION])));
    check(main, 57, "self", None);
    check(main, 54, "cls", None);
}

/// Body references resolve through the engine and keep the `parameter` type, without the
/// `declaration` modifier. An attribute base is resolved too, so `record` is coloured even
/// though nothing is known about `record.name`.
fn check_parameter_usages(main: &TokenFile) {
    check(main, 12, "alpha", Some((PARAMETER, &[])));
    check(main, 16, "standard", Some((PARAMETER, &[])));
    check(main, 20, "with_annotation", Some((PARAMETER, &[])));
    check(main, 24, "lambda_param", Some((PARAMETER, &[])));
    check(main, 60, "param", Some((PARAMETER, &[])));
    check(main, 71, "record", Some((PARAMETER, &[])));
    check(main, 71, "name", None);
    check(main, 69, "self", None);
}

fn check_class_tokens(main: &TokenFile) {
    check(main, 19, "PlainClass", Some((CLASS, &[])));
    check(main, 63, "PlainClass", Some((CLASS, &[])));
    check(main, 28, "Model", Some((CLASS, &[])));
    check(main, 32, "Char", Some((CLASS, &[])));
    check(main, 33, "Many2one", Some((CLASS, &[])));
}

/// A `Function` reached bare is a `function`; reached as a member it is a `method`, and
/// `@staticmethod`/`@classmethod` add the `static` modifier.
fn check_function_and_method_tokens(main: &TokenFile) {
    check(main, 59, "module_level_func", Some((FUNCTION, &[])));
    check(main, 64, "instance_method", Some((METHOD, &[])));
    check(main, 65, "static_helper", Some((METHOD, &[STATIC])));
    check(main, 66, "class_helper", Some((METHOD, &[STATIC])));
}

/// Odoo fields are plain properties, and so are `@property` descriptors and class variables.
/// `other_id` is the guard for the rule that semantic tokens colour the symbol AT the cursor
/// and never follow it to its type: a `Many2one` is a `property`, not the comodel `class`.
fn check_property_tokens(main: &TokenFile) {
    check(main, 39, "total", Some((PROPERTY, &[])));
    check(main, 67, "computed_property", Some((PROPERTY, &[])));
    check(main, 68, "class_attribute", Some((PROPERTY, &[])));
    check(main, 69, "name", Some((PROPERTY, &[])));
    check(main, 70, "other_id", Some((PROPERTY, &[])));
}

fn check_namespace_tokens(main: &TokenFile) {
    check(main, 75, "sem_pkg", Some((NAMESPACE, &[])));
    check(main, 75, "SEM_PKG_CONSTANT", Some((PROPERTY, &[])));
}

/// A `Variable` reached as a name gets NO token: the grammar knows more there (constants, class
/// variables...), so emitting one is worse than staying out of the way. Same for a file symbol
/// and for a string that means nothing to the engine.
fn check_names_left_to_the_grammar(main: &TokenFile) {
    check(main, 32, "name", None);
    check(main, 58, "local_value", None);
    check(main, 58, "SEM_CONSTANT", None);
    check(main, 59, "local_value", None);
    check(main, 63, "instance", None);
    check(main, 67, "instance", None);
    check(main, 76, "sem_tokens_shim", None);
    check(main, 83, "'a value'", None);
    check(main, 84, "'not.a.model'", None);
}

/// Only a decorator's arguments are visited; its callee is grammar-owned, which keeps
/// `@api.depends` uniformly coloured instead of split into two unrelated kinds.
fn check_decorators_left_to_the_grammar(main: &TokenFile) {
    check(main, 37, "api", None);
    check(main, 37, "depends", None);
    check(main, 41, "api", None);
    check(main, 41, "model", None);
    check(main, 45, "property", None);
    check(main, 49, "staticmethod", None);
    check(main, 53, "classmethod", None);
}

/// A string naming a model is a `class` over the whole literal, quotes included.
fn check_model_string_tokens(main: &TokenFile) {
    check(main, 29, "'sem.tokens.usage'", Some((odoo_type("odooModel"), &[])));
    check(main, 33, "'sem.tokens.other'", Some((odoo_type("odooModel"), &[])));
    check(main, 80, "'sem.tokens.other'", Some((odoo_type("odooModel"), &[])));
}

/// Field paths are coloured per dotted segment, past the quote; a method named by `compute=`
/// is coloured over the whole literal, quotes included.
fn check_field_path_string_tokens(main: &TokenFile) {
    check(main, 37, "other_id", Some((odoo_type("odooField"), &[])));
    check(main, 37, "other_name", Some((odoo_type("odooField"), &[])));
    check(main, 34, "'_compute_total'", Some((odoo_type("odooMethod"), &[])));
    check(main, 35, "other_id", Some((odoo_type("odooField"), &[])));
    check(main, 35, "other_name", Some((odoo_type("odooField"), &[])));
    check(main, 83, "name", Some((odoo_type("odooField"), &[])));
}

/// A field path split over implicitly concatenated string parts is coloured per segment at its
/// real position, the gap between the parts (quotes, spaces, newline) included.
fn check_concatenated_field_path_tokens(main: &TokenFile) {
    check(main, 87, "other_id", Some((odoo_type("odooField"), &[])));
    check(main, 87, "other_name", Some((odoo_type("odooField"), &[])));
    check(main, 88, "other_id", Some((odoo_type("odooField"), &[])));
    check(main, 89, "other_name", Some((odoo_type("odooField"), &[])));
}

/// A field path whose content starts past a prefix or a triple quote is coloured at its real
/// position, not one byte past the opening quote.
fn check_quoted_field_path_tokens(main: &TokenFile) {
    check(main, 92, "other_id", Some((odoo_type("odooField"), &[])));
    check(main, 92, "other_name", Some((odoo_type("odooField"), &[])));
    check(main, 93, "other_id", Some((odoo_type("odooField"), &[])));
    check(main, 93, "other_name", Some((odoo_type("odooField"), &[])));
}

/// An escape sequence makes the decoded path shorter than its source: segments past it are
/// either mapped back onto the source or left uncoloured, never misplaced.
fn check_escaped_field_path_tokens(main: &TokenFile) {
    check_exact_or_none(main, 95, "other_id", (odoo_type("odooField"), &[]));
    check_exact_or_none(main, 95, "other_name", (odoo_type("odooField"), &[]));
}

/// A non-ASCII comment between concatenated parts: no segment may end inside one of its
/// multi-byte characters, and `other_name` is still coloured on its own line.
fn check_non_ascii_concatenated_tokens(non_ascii: &TokenFile) {
    check(non_ascii, 16, "other_name", Some((odoo_type("odooField"), &[])));
}

/// An xml id is coloured exactly where Definition would navigate from it — so a reference to a
/// record that does not exist stays grammar-coloured.
fn check_xml_id_string_tokens(main: &TokenFile) {
    check(main, 81, "'module_semantic_tokens.sem_token_record'", Some((odoo_type("odooXmlId"), &[])));
    check(main, 82, "'module_semantic_tokens.no_such_record'", None);
}

/// `sem_tokens_shim` re-exports without defining, the shape `odoo/fields/__init__.py` has since
/// 18.1. The names it exposes are import variables, so without following them `PlainClass` would
/// be coloured `property` — this is the regression guard for that.
fn check_import_shim_tokens(main: &TokenFile) {
    check(main, 76, "PlainClass", Some((CLASS, &[])));
    check(main, 77, "module_level_func", Some((METHOD, &[])));
}

/// Module names resolve only inside a manifest: a dependency by directory name, and the module's
/// own name from the `name` key.
fn check_manifest_module_strings(manifest: &TokenFile) {
    check(manifest, 6, "'module_1'", Some((odoo_type("odooModule"), &[])));
    check(manifest, 3, "'Module for Semantic Tokens'", Some((odoo_type("odooModule"), &[])));
    check(manifest, 3, "'name'", None);
    check(manifest, 5, "'Test Module for Semantic Tokens'", None);
    check(manifest, 8, "'LGPL-3'", None);
    check(manifest, 10, "'data/sem_tokens_records.xml'", None);
    // A manifest dict KEY that happens to be a module's name should not get
    // coloured as if it were a module.
    check(manifest, 12, "'website'", None);
    check(manifest, 12, "'https://www.example.com'", None);
}

/// Only the arguments of a call take its context, its callee keeps the one around the call: the
/// path in the callee of `strip()` is still the value of `related`, as hover and definition see it.
fn check_call_context_tokens(calls: &TokenFile) {
    check(calls, 10, "other_id", Some((odoo_type("odooField"), &[])));
    check(calls, 10, "other_name", Some((odoo_type("odooField"), &[])));
}

/// One decoded semantic token: absolute position, and the legend entries its indices name.
struct Tok {
    line: u32,
    start: u32,
    len: u32,
    typ: SemanticTokenType,
    mods: Vec<SemanticTokenModifier>,
}

/// The semantic tokens of one file, next to its source lines so assertions can name an
/// identifier instead of a column.
struct TokenFile {
    path: String,
    lines: Vec<String>,
    tokens: Vec<Tok>,
}

impl TokenFile {
    fn load(session: &mut SessionInfo, path: &str) -> TokenFile {
        let params = SemanticTokensParams {
            text_document: TextDocumentIdentifier { uri: FileMgr::pathname2uri(path) },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
        };
        let tokens = match Odoo::handle_semantic_tokens(session, params) {
            Ok(Some(SemanticTokensResult::Tokens(tokens))) => tokens,
            other => panic!("expected semantic tokens for {path}, got {other:?}"),
        };
        // The wire format is delta-encoded and indexes into the legend; decoding through
        // `legend()` is also what keeps the indices and the legend in sync.
        let legend = SemanticTokensFeature::legend();
        let (mut line, mut start) = (0, 0);
        let decoded = tokens.data.iter().map(|token| {
            line += token.delta_line;
            start = if token.delta_line == 0 { start + token.delta_start } else { token.delta_start };
            Tok {
                line,
                start,
                len: token.length,
                typ: legend.token_types.get(token.token_type as usize)
                    .unwrap_or_else(|| panic!("token type {} is not in the legend", token.token_type)).clone(),
                mods: legend.token_modifiers.iter().enumerate()
                    .filter(|(bit, _)| token.token_modifiers_bitset & (1u32 << *bit) != 0)
                    .map(|(_, modifier)| modifier.clone())
                    .collect(),
            }
        }).collect();
        let content = fs::read_to_string(path).unwrap_or_else(|error| panic!("unable to read {path}: {error}"));
        TokenFile { path: path.to_string(), lines: content.lines().map(str::to_string).collect(), tokens: decoded }
    }
}

/// Assert what covers `needle` on `line` (1-based, as displayed in an editor): `None` when the
/// identifier must be left to the client grammar, `Some((type, modifiers))` for an exact match —
/// modifiers included, in legend order. A `None` expectation fails on any *overlapping* token, so
/// a wider one (a whole quoted string) cannot slip through.
fn check(file: &TokenFile, line: u32, needle: &str, expected: Option<(SemanticTokenType, &[SemanticTokenModifier])>) {
    let (line_index, column) = locate(file, line, needle);
    check_span(file, line, line_index, column, needle, expected);
}

/// Like `check`, for the `occurrence`-th (1-based) appearance of `needle` on the line.
fn check_nth(file: &TokenFile, line: u32, needle: &str, occurrence: usize, expected: Option<(SemanticTokenType, &[SemanticTokenModifier])>) {
    let (line_index, column) = locate_nth(file, line, needle, Some(occurrence));
    check_span(file, line, line_index, column, needle, expected);
}

fn check_span(file: &TokenFile, line: u32, line_index: u32, column: u32, needle: &str, expected: Option<(SemanticTokenType, &[SemanticTokenModifier])>) {
    let (start, end) = (column, column + needle.encode_utf16().count() as u32);
    let overlapping: Vec<&Tok> = file.tokens.iter()
        .filter(|tok| tok.line == line_index && tok.start < end && start < tok.start + tok.len)
        .collect();
    let found = describe(&overlapping);
    match expected {
        None => assert!(overlapping.is_empty(), "{}:{line}: expected no token on `{needle}`, found {found}", file.path),
        Some((typ, mods)) => {
            assert_eq!(overlapping.len(), 1, "{}:{line}: expected one token on `{needle}`, found {found}", file.path);
            let tok = overlapping[0];
            assert!(tok.start == start && tok.len == end - start,
                "{}:{line}: expected a token on columns {start}..{end} of `{needle}`, found {found}", file.path);
            assert_eq!(tok.typ, typ, "{}:{line}: wrong token type on `{needle}`, found {found}", file.path);
            assert_eq!(tok.mods.as_slice(), mods, "{}:{line}: wrong token modifiers on `{needle}`, found {found}", file.path);
        }
    }
}

/// Inverts the result of `check`.
/// Useful for a bug detected but not yet fixed: it will fail when the bug is
/// fixed, so `check_todo` can be toggled to `check`.
#[allow(dead_code)]
fn check_todo(file: &TokenFile, line: u32, needle: &str, expected: Option<(SemanticTokenType, &[SemanticTokenModifier])>) {
    // Outside the catch on purpose: a fixture that drifted must fail in both cases (check and check_todo)
    locate(file, line, needle);
    if std::panic::catch_unwind(|| check(file, line, needle, expected)).is_ok() {
        panic!("{}:{line}: `{needle}` gets its expected token — toggle check_todo -> check", file.path);
    }
}

/// Like `check` with an expected token, but also accepts no token at all: for spans that may be
/// left to the grammar, as long as they are never coloured at the wrong place.
fn check_exact_or_none(file: &TokenFile, line: u32, needle: &str, expected: (SemanticTokenType, &[SemanticTokenModifier])) {
    let (line_index, start) = locate(file, line, needle);
    let end = start + needle.len() as u32;
    if file.tokens.iter().any(|tok| tok.line == line_index && tok.start < end && start < tok.start + tok.len) {
        check(file, line, needle, Some(expected));
    }
}

/// Line index and start column of `needle`, which must appear exactly once on the line — that
/// constraint is what lets the assertions above stay readable.
fn locate(file: &TokenFile, line: u32, needle: &str) -> (u32, u32) {
    locate_nth(file, line, needle, None)
}

/// Line index and start column of the `occurrence`-th (1-based) appearance of `needle`, or of its
/// only one when `occurrence` is `None`. Columns are UTF-16 code units, the default LSP encoding.
fn locate_nth(file: &TokenFile, line: u32, needle: &str, occurrence: Option<usize>) -> (u32, u32) {
    let line_index = line.checked_sub(1).expect("line numbers are 1-based");
    let text = file.lines.get(line_index as usize)
        .unwrap_or_else(|| panic!("{}: line {line} is past the end of the file", file.path));
    let occurrences: Vec<usize> = text.match_indices(needle).map(|(index, _)| index).collect();
    let byte_index = match occurrence {
        None => {
            assert_eq!(occurrences.len(), 1, "{}:{line}: `{needle}` must appear exactly once on `{text}`", file.path);
            occurrences[0]
        }
        Some(n) => *occurrences.get(n - 1)
            .unwrap_or_else(|| panic!("{}:{line}: `{needle}` must appear {n} times on `{text}`", file.path)),
    };
    (line_index, text[..byte_index].encode_utf16().count() as u32)
}

/// The semantic tokens of a file, none when the server answers nothing for it.
fn semantic_token_data(session: &mut SessionInfo, path: &str) -> Vec<lsp_types::SemanticToken> {
    let params = SemanticTokensParams {
        text_document: TextDocumentIdentifier { uri: FileMgr::pathname2uri(path) },
        work_done_progress_params: WorkDoneProgressParams::default(),
        partial_result_params: PartialResultParams::default(),
    };
    match Odoo::handle_semantic_tokens(session, params) {
        Ok(None) => vec![],
        Ok(Some(SemanticTokensResult::Tokens(tokens))) => tokens.data,
        other => panic!("unexpected result for {path}: {other:?}"),
    }
}

/// PRD-25 AC13 (tahap D), Odoo 19: `ir.access` does not exist, so `ir.access.csv` has no token;
/// neither has `ir.model.access.csv`, which has no `domain` column.
#[test]
fn test_ir_access_csv_has_no_token_before_odoo_20() {
    let (mut odoo, config) = setup_server(true);
    let mut session = create_init_session(&mut odoo, config);
    let security = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("addons").join("module_semantic_tokens_csv").join("security");
    assert!(session.sync_odoo.version < (20, 0), "this test needs a workspace older than Odoo 20, got {}", session.sync_odoo.version);
    assert!(semantic_token_data(&mut session, &security.join("ir.access.csv").sanitize()).is_empty());
    assert!(semantic_token_data(&mut session, &security.join("ir.model.access.csv").sanitize()).is_empty());
}

/// PRD-25 AC13 and AC14 (tahap D), Odoo 20: the field paths of the `domain` column are coloured
/// against the model of the `model_id` of the row; a row without a usable model, an invalid domain
/// or broken quoting gives nothing and leaves the other rows alone. Needs an Odoo 20 checkout:
/// `COMMUNITY_PATH_20=/path/to/odoo-20.0 cargo test --test odoo ir_access_csv`.
#[test]
fn test_ir_access_csv_tokens_on_odoo_20() {
    let Ok(odoo_20) = std::env::var("COMMUNITY_PATH_20") else {
        eprintln!("COMMUNITY_PATH_20 is not set: skipping the Odoo 20 half of the ir.access.csv tokens");
        return;
    };
    let (mut odoo, config) = crate::common::setup_server_at(Some(odoo_20));
    let mut session = create_init_session(&mut odoo, config);
    assert!(session.sync_odoo.version >= (20, 0), "COMMUNITY_PATH_20 must be an Odoo 20, got {}", session.sync_odoo.version);
    let security = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("addons").join("module_semantic_tokens_csv").join("security");
    let access = TokenFile::load(&mut session, &security.join("ir.access.csv").sanitize());
    let field = odoo_type("odooField");
    let f = || Some((field.clone(), &[][..]));
    check_nth(&access, 2, "state", 3, f());
    check(&access, 2, "parent_id", f());
    check_nth(&access, 2, "state", 4, f());
    check_nth(&access, 2, "state", 1, None);
    check(&access, 3, "bom_id", f());
    check(&access, 4, "state", None);
    check(&access, 5, "state", None);
    check(&access, 6, "state", None);
    check(&access, 7, "other_id", f());
    check(&access, 7, "other_name", f());
    check(&access, 8, "bom_id", f());
    // Only the `domain` column: the model of the row and its other cells are left alone
    check(&access, 2, "sem.tokens.domain", None);
    assert!(semantic_token_data(&mut session, &security.join("ir.model.access.csv").sanitize()).is_empty());
}

/// PRD-25 AC12 (tahap C): `t-call` is coloured exactly where Definition can jump. Definition
/// follows `t-call` to the declared `t-name` of a template (`js_templates`), and that is already
/// coloured by `owl_virtual::semantic_tokens_xml` as a `type`. It does not follow a `t-call` to a
/// backend `<template id>` (an xml id), so that one gets no token until Definition does.
#[test]
fn test_t_call_tokens_follow_definition() {
    let (mut odoo, config) = setup_server(true);
    let mut session = create_init_session(&mut odoo, config);
    let addons = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("addons");

    let ext = TokenFile::load(&mut session, &addons.join("module_owl").join("static").join("src").join("greeting").join("greeting_ext.xml").sanitize());
    check(&ext, 4, "module_owl.Greeting", Some((SemanticTokenType::TYPE, &[])));

    let backend = addons.join("module_templates_b").join("data").join("backend_templates.xml").sanitize();
    let params = SemanticTokensParams {
        text_document: TextDocumentIdentifier { uri: FileMgr::pathname2uri(&backend) },
        work_done_progress_params: WorkDoneProgressParams::default(),
        partial_result_params: PartialResultParams::default(),
    };
    match Odoo::handle_semantic_tokens(&mut session, params) {
        Ok(None) => {}
        Ok(Some(SemanticTokensResult::Tokens(tokens))) => assert!(tokens.data.is_empty(), "no t-call of {backend} may be coloured, got {:?}", tokens.data),
        other => panic!("unexpected result for {backend}: {other:?}"),
    }
    // The second `t-call` names a template that exists (`module_templates_a.backend_template_a`)
    let symbol = odoo_ls_server::core::odoo::SyncOdoo::get_symbol_of_opened_file(&mut session, Path::new(&backend)).expect("file symbol");
    let info = session.file_mgr().get_file_info(&backend).expect("file info");
    let text = fs::read_to_string(&backend).unwrap();
    let character = text.lines().nth(5).unwrap().find("module_templates_a").unwrap() as u32 + 2;
    assert!(crate::common::get_definition_locs(&mut session, symbol, info, 5, character).is_empty(), "Definition does not follow a t-call to a backend template yet");
}

fn raw_range(line: u32, start: u32, end: u32) -> Range {
    Range::new(Position::new(line, start), Position::new(line, end))
}

/// What `merge_tokens` returns as `(line, start, end, type)`, for short assertions.
fn merged(raw: Vec<(Range, u32, u32, u8)>, line_len: &dyn Fn(u32) -> Option<u32>) -> Vec<(u32, u32, u32, u32)> {
    SemanticTokensFeature::merge_tokens(raw, line_len).into_iter().map(|(range, typ, _)| {
        assert_eq!(range.start.line, range.end.line, "a merged token must be on one line");
        (range.start.line, range.start.character, range.end.character, typ)
    }).collect()
}

/// PRD-25 AC1: tokens that do not overlap give the same delta-encoded data as before the merge.
#[test]
fn merge_keeps_tokens_without_overlap() {
    let raw = vec![
        (raw_range(2, 4, 9), 7, 1),
        (raw_range(0, 10, 12), 17, 0),
        (raw_range(0, 0, 3), 16, 0),
        (raw_range(2, 9, 12), 17, 0),
    ];
    let tokens = SemanticTokensFeature::encode(raw, &|_| None);
    let data: Vec<(u32, u32, u32, u32, u32)> = tokens.data.iter()
        .map(|t| (t.delta_line, t.delta_start, t.length, t.token_type, t.token_modifiers_bitset)).collect();
    assert_eq!(data, vec![(0, 0, 3, 16, 0), (0, 10, 2, 17, 0), (2, 4, 5, 7, 1), (0, 5, 3, 17, 0)]);
}

/// PRD-25 AC2: a nested token wins over what it covers, the outer one stays on both sides.
#[test]
fn merge_nested_token_wins_and_outer_remains_around() {
    let raw = vec![(raw_range(0, 0, 10), 14, 0, 0), (raw_range(0, 3, 6), 17, 0, 0)];
    assert_eq!(merged(raw, &|_| None), vec![(0, 0, 3, 14), (0, 3, 6, 17), (0, 6, 10, 14)]);
    // The inner token wins even when it has a lower priority, and when it touches an edge
    let raw = vec![(raw_range(0, 0, 10), 14, 0, 5), (raw_range(0, 0, 4), 17, 0, 0)];
    assert_eq!(merged(raw, &|_| None), vec![(0, 0, 4, 17), (0, 4, 10, 14)]);
    // Two levels of nesting, and the result never overlaps
    let raw = vec![(raw_range(0, 0, 20), 1, 0, 0), (raw_range(0, 2, 12), 2, 0, 0), (raw_range(0, 5, 7), 3, 0, 0)];
    assert_eq!(merged(raw, &|_| None), vec![(0, 0, 2, 1), (0, 2, 5, 2), (0, 5, 7, 3), (0, 7, 12, 2), (0, 12, 20, 1)]);
}

/// PRD-25 AC3: same range, the higher priority wins; same priority, the last added wins.
#[test]
fn merge_same_range_uses_priority_then_order() {
    let raw = vec![(raw_range(1, 2, 6), 7, 0, 1), (raw_range(1, 2, 6), 13, 0, 0)];
    assert_eq!(merged(raw, &|_| None), vec![(1, 2, 6, 7)]);
    let raw = vec![(raw_range(1, 2, 6), 13, 0, 0), (raw_range(1, 2, 6), 7, 0, 1)];
    assert_eq!(merged(raw, &|_| None), vec![(1, 2, 6, 7)]);
    let raw = vec![(raw_range(1, 2, 6), 7, 0, 1), (raw_range(1, 2, 6), 13, 0, 1)];
    assert_eq!(merged(raw, &|_| None), vec![(1, 2, 6, 13)]);
}

/// Partially overlapping tokens never overlap in the result; empty and inverted ones are dropped.
#[test]
fn merge_partial_overlap_and_empty_tokens() {
    let raw = vec![(raw_range(0, 0, 6), 1, 0, 0), (raw_range(0, 4, 10), 2, 0, 0), (raw_range(0, 3, 3), 3, 0, 0)];
    assert_eq!(merged(raw, &|_| None), vec![(0, 0, 4, 1), (0, 4, 10, 2)]);
    let inverted = Range::new(Position::new(0, 5), Position::new(0, 2));
    assert!(merged(vec![(inverted, 1, 0, 0)], &|_| None).is_empty());
}

/// PRD-25 AC4: a multi-line token is split per line, measured in the session encoding.
#[test]
fn merge_splits_multiline_tokens_per_line_in_each_encoding() {
    // Line 1 holds an accented letter (2 bytes, 1 unit) and an emoji (4 bytes, 2 UTF-16 units, 1 UTF-32)
    let text = "ab\n\u{e9}x\u{1F600}y\r\nlast\n";
    let document = TextDocument::new(text.to_string(), 0);
    let token = |end_character| vec![(Range::new(Position::new(0, 1), Position::new(2, end_character)), 17, 0, 0)];
    let cases = [
        (PositionEncoding::Utf16, 5, 4),
        (PositionEncoding::Utf8, 8, 4),
        (PositionEncoding::Utf32, 4, 4),
    ];
    for (encoding, line_one_len, last_end) in cases {
        let line_len = |line| line_length(&document, line, encoding);
        assert_eq!(line_len(1), Some(line_one_len), "{encoding:?}");
        assert_eq!(merged(token(last_end), &line_len),
            vec![(0, 1, 2, 17), (1, 0, line_one_len, 17), (2, 0, last_end, 17)], "{encoding:?}");
    }
    let line_len = |line| line_length(&document, line, PositionEncoding::Utf16);
    assert_eq!(line_len(2), Some(4));
    assert_eq!(line_len(9), None);
    // A nested token cuts one of the pieces only
    let raw = vec![(Range::new(Position::new(0, 1), Position::new(2, 4)), 14, 0, 0), (raw_range(1, 1, 2), 17, 0, 0)];
    assert_eq!(merged(raw, &line_len), vec![(0, 1, 2, 14), (1, 0, 1, 14), (1, 1, 2, 17), (1, 2, 5, 14), (2, 0, 4, 14)]);
    // A line that cannot be measured ends the token
    let raw = vec![(Range::new(Position::new(0, 1), Position::new(40, 4)), 14, 0, 0)];
    assert_eq!(merged(raw, &line_len).len(), 3);
}

/// AC19: time of `semanticTokens/full` on the biggest XML views of the Odoo under `COMMUNITY_PATH`.
/// Slow, so run it by hand: `cargo test --release --test odoo real_odoo_xml_semantic_tokens_timing -- --ignored --nocapture`.
#[test]
#[ignore]
fn real_odoo_xml_semantic_tokens_timing() {
    use odoo_ls_server::core::config::ConfigKey;

    let community = std::path::PathBuf::from(std::env::var("COMMUNITY_PATH").expect("COMMUNITY_PATH"));
    let addons = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("semantic_tokens_real_addons");
    fs::create_dir_all(&addons).unwrap();
    let files = [("account", "views/account_move_views.xml"), ("website_sale", "views/templates.xml")];
    for (module, _) in files {
        let link = addons.join(module);
        if !link.exists() {
            std::os::unix::fs::symlink(community.join("addons").join(module), &link).unwrap();
        }
    }
    let (mut odoo, mut config) = setup_server(true);
    odoo.load_odoo_addons = true;
    config.set_string_list(ConfigKey::AddonsPaths, [addons.sanitize()]);
    let mut session = create_init_session(&mut odoo, config);
    for (module, file) in files {
        let path = community.join("addons").join(module).join(file).sanitize();
        let params = || SemanticTokensParams {
            text_document: TextDocumentIdentifier { uri: FileMgr::pathname2uri(&path) },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
        };
        // The first request builds the file; the next ones are the steady state of an editor
        for run in 0..4 {
            let start = std::time::Instant::now();
            let result = Odoo::handle_semantic_tokens(&mut session, params());
            let elapsed = start.elapsed();
            let count = match result {
                Ok(Some(SemanticTokensResult::Tokens(tokens))) => tokens.data.len(),
                other => panic!("expected semantic tokens for {path}, got {other:?}"),
            };
            println!("TIMING {module}/{file} run {run}: {elapsed:?}, {count} tokens");
        }
    }
}

fn describe(tokens: &[&Tok]) -> String {
    if tokens.is_empty() {
        return "no token".to_string();
    }
    tokens.iter().map(|tok| {
        let mods: Vec<&str> = tok.mods.iter().map(|modifier| modifier.as_str()).collect();
        format!("{}..{} {}{}", tok.start, tok.start + tok.len, tok.typ.as_str(),
            if mods.is_empty() { String::new() } else { format!("+{}", mods.join("+")) })
    }).collect::<Vec<String>>().join(", ")
}
