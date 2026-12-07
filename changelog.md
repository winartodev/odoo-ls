# Changelog

## [Unreleased]

### Server

- Go to definition on the name of a method in a `def` line opens the method of the same name further down the model MRO (the one it overrides). Nothing is returned when there is no parent.
- Add completion, go to definition, hover and references for the fields written in the `domain` of a `<filter>` and in the `domain` / `filter_domain` of a `<field>` in a view arch: field paths (`partner_id.name`) resolve from the model of the view (the comodel for the `domain` of a field), the operator of a term is completed, and so are the values of a Selection field (`('state', '=', '...')`, also in the list of `in`).
- Indexing no longer validates workspace files that are not opened: diagnostics of the validation step (the bulk of the problems) are produced when a file is opened or edited, which shortens indexing. Syntax and build-time diagnostics are unchanged. The CLI still validates everything.
- The `addons_path` of an `odoo.conf` placed next to an `odools.toml` is now read automatically (re-read when the file changes) and merged into `addons_paths`. `odools.toml` only needs overrides. Missing paths are reported in the config diagnostics.
- `<odoo_path>/odoo/addons` is added to `addons_paths` automatically once `odoo_path` is known.
- Starting without any workspace folder now shows an explicit error asking to open a folder with `odools.toml` and `odoo.conf`.
- `scripts/odoo_conf_to_odools.py --check` validates `odoo.conf` against `odools.toml` for CI.
- Add completion, go to definition and references for the keys of `ir.config_parameter` (`get_param`, `set_param`, `get_/set_` bool/int/str, `config_parameter=` on fields, and XML records).
- Add completion, go to definition and references for the keys of the Odoo context (`context.get('key')`, `ctx['key']`, `depends_context`, `with_context(...)`, dict contexts, `context=` on fields, and `context` attributes in XML).
- Add completion, go to definition and references for the names of `decimal.precision` (`digits=` and `min_display_digits=` of `Float` fields, `precision_get`, and XML records), and the diagnostic OLS03304 (Warning) for a name that is not declared in the module or its dependencies.
- Add completion of method overrides in the body of a model class: typing a method name (or `def ` then a name) offers the methods of the model's ancestors and inserts the signature, the `@api.model`, `@api.model_create_multi` and `@api.depends(...)` decorators and a `super()` call.
- The parameter of a lambda given to `filtered`, `mapped`, `sorted`, `grouped` and other methods annotated `Callable[[Self], ...]` now has the type of the recordset, so completion, definition, hover and references work inside the lambda.
- A domain written as a string in the `domain=` (or `ui_domain=`) of a relational field now has completion of the field names (per segment of a path) and of the operators, go to definition, hover and references for the fields it names, resolved on the comodel of the field. A half-typed or invalid domain gives nothing and never fails.
- The same now works for a domain written as a list (or tuple, or concatenation of lists) in the `domain=` or `ui_domain=` of a relational field: completion of the field names and operators, go to definition, hover and references, with the logical operators `&`, `|` and `!` left alone.
- Add auto-import for Python names: completion of a name that is not imported yet offers classes, functions and constants of the current module, its dependencies and the Odoo core, and selecting one adds the `from ... import ...` line (merged into an existing import of the same module, `odoo` names always from `odoo`).
- Add `@http.route` support: workspace symbols for the paths of controller routes (`route` imported from `odoo.http`, also aliased), completion of `auth`, `type` and `methods` values and of the decorator keyword names, go to definition from `auth='...'` to `_auth_method_<name>` of `ir.http`, and the diagnostics OLS03305 (invalid `type` or `methods`) and OLS03306 (unknown `auth`), both Warning.
- The content of Odoo strings in Python now has its own semantic token types (`odooModel`, `odooModule`, `odooXmlId`, `odooField`, `odooMethod`) with distinct default colors, so models, fields, methods, XML IDs and modules stand out from plain strings. The colors can be changed with `editor.semanticTokenColorCustomizations`.
- Add semantic tokens for XML data and view files, with the same types as Python: models (`model="..."`, `<field name="model">`), fields of `<field name="...">`, and XML IDs (`ref`, `inherit_id`, `parent`, `action`), each coloured only where the model, field or record exists. Field names inside domains are now coloured too: the `domain` attribute in XML views (against the comodel of the field) and the `domain=` of relational fields in Python, written as a list or a string, per segment of dotted paths.
- More names are now coloured by semantic tokens in XML, with the existing types: the method of `<button name="...">` in a view (`odooMethod`, not for `type="action"`), the XML ids of `groups` on `<button>`, `<menuitem>` and `<template>`, of `%(xml_id)d` in any attribute and of `ref('...')` in `eval=` and `search=` (`odooXmlId`), each only where the record exists. The domain of a relational field in Python written as a tuple or with `ui_domain=` is coloured the same way as the list and string forms (no client change: no new token type).
- Add completion in XML data and view files: XML ids (`ref`, `inherit_id`, `parent`, `action`, `groups`, `%(xml_id)d` of buttons, `t-call`, the `id` of a record) filtered by the model the attribute expects and limited to the current module, its dependencies and `base`; model names (`model=`, `res_model`, the text of `model` fields); field names of records and of view arches (with their type); and the keys of Selection fields, including `selection_add` of dependent modules. A document being typed (unclosed quote or tag) still completes.
- Add support for `ref('module.xml_id')` in the `eval=` and `search=` attributes of `<field>`, `<value>` and `<function>` in XML data files: go to definition, references, completion of the XML id, and the diagnostics OLS05001, OLS05003, OLS05039 and OLS05051 already used by `ref=`.
- Add the evaluation context of the `domain_force` field of `ir.rule`: completion of `user`, `company_ids` and `company_id` (and of the fields of `user`, followed through relations), and the diagnostic OLS05078 (Warning) for a name that is not part of the context.
- Add support for `__manifest__.py`: completion of the manifest keys (read from `_DEFAULT_MANIFEST` of the loaded Odoo, without the ones already written), of the modules of `depends` and `auto_install` (without the module itself or the modules that depend on it, with the module name in the detail), of `category` (from the other modules) and of the hooks `pre_init_hook`, `post_init_hook`, `uninstall_hook` and `post_load`; go to definition from a hook name to its function in `__init__.py`, also when it is imported there; and the diagnostics OLS04021 (hook function not found) and OLS04022 (module of `auto_install` not found), both Error.
- Add `textDocument/prepareRename` and `textDocument/rename` for XML IDs, fields and models. XML IDs: definition and usages in XML, Python strings and CSV, `module.id` references keep their module prefix. Fields: usages in Python (attributes, domains, `related`, `depends`, ...) and XML views, on every class of the model. Models: `_name`, `_inherit`, `comodel_name`, `env[...]`, and the XML `model` attribute and field. Symbols declared outside the workspace, ambiguous symbols, invalid names and names already taken are refused. Not renamed: `.po` files, `ir.model` XML IDs (`model_xxx`), data file names, and usages the references feature does not find.
- Add support for the `expr` of `<xpath>` in inheriting views: completion of tag names and of the `@name` / `@string` values from the parent view and its ancestors, go to definition to the node in the parent view (when there is exactly one candidate), and the diagnostic OLS05079 (Warning) when an expression made of tags, `[@attr]`, `[@attr='v']`, `hasclass(...)`, `[n]`, `and` and `or` matches no node. Nothing is reported when the parent chain cannot be read in full (unknown parent, cycle, QWeb template), for anything outside that subset, or when a view applied before could add the node.

## [1.6.2] - 2026/11/04 - Fixes

### Server

- Go to implementation (`textDocument/implementation`) on a model name goes to the classes deriving from it through `_inherit` (recursively, in module load order). On a method, it goes to its overrides in those classes. `_inherits` is not followed.
- Automatically detect ANSI color support and add a new CLI argument: `--color [mode]`, where `mode` can be `auto`, `always`, or `never`. `auto` is selected by default.
- Add a warning for users of tsserver versions earlier than 6. tsserver 6 is the minimum required version for OdooLS.

### PyCharm

- *We are updating OdooLS's PyCharm dependencies to support recent versions of PyCharm (later than 2026.2). Unfortunately, this means dropping support for older versions. PyCharm 2025.3.1 is now the oldest supported version.*

### Fixes

- Ensure that OdooLS does not stay alive after the client is closed.
- Fix the evaluation of a function annotated with `@api.returns` so that it returns an instance of the specified model.
