//! Hooks for XML/CSV data file events.

use crate::core::config_param_index::{CONFIG_PARAM_MODEL, ConfigParamEntry, ConfigParamSide};
use crate::core::decimal_precision_index::{DECIMAL_PRECISION_MODEL, DecimalPrecisionEntry, DecimalPrecisionSide};
use crate::core::odoo::SyncOdoo;
use crate::core::symbols::storage::xml::xml_field_symbol::XmlFieldName;
use crate::core::symbols::symbol_keys::{SourceFileKey, XmlRecordKey};
use crate::threads::SessionInfo;
use std::sync::LazyLock;

// ============================================================================
// Record Creation Hooks
// ============================================================================

pub type RecordCreationHookFn =
    fn(session: &mut SessionInfo, source_file: SourceFileKey, record: XmlRecordKey);

/// A hook that triggers when records of specific models are created.
pub struct RecordCreationHook {
    /// Model names this hook applies to (e.g., ["res.lang", "res.country"])
    pub models: Vec<&'static str>,
    pub func: RecordCreationHookFn,
}

/// Registry of all record creation hooks
#[allow(non_upper_case_globals)]
static record_creation_hooks: LazyLock<Vec<RecordCreationHook>> = LazyLock::new(|| {
    vec![
        // Hook: Track res.lang records for language validation
        RecordCreationHook {
            models: vec!["res.lang"],
            func: |session, source_file, record_key| {
                // Collect valid "code" field key
                let Some(text) = session.st()[record_key].get_field_text(XmlFieldName::Code, session.st()) else {
                    return;
                };
                SyncOdoo::add_language(session, &text, source_file);
            },
        },
        // Hook: Index the keys of ir.config_parameter records (XML only)
        RecordCreationHook {
            models: vec![CONFIG_PARAM_MODEL],
            func: |session, source_file, record_key| {
                if !matches!(source_file, SourceFileKey::XmlFile(_)) {
                    return;
                }
                let st = session.st();
                let Some(&field_key) = st[record_key].fields().get(XmlFieldName::Key.as_str()) else {
                    return;
                };
                let field = &st[field_key];
                let Some(text) = field.text.as_deref().map(str::trim).filter(|t| !t.is_empty()) else {
                    return;
                };
                let entry = ConfigParamEntry {
                    key: text.to_string(),
                    side: ConfigParamSide::Set,
                    file: source_file,
                    range: field.text_range.unwrap_or(field.range),
                };
                session.sync_odoo.add_config_param(entry);
            },
        },
        // Hook: Index the names of decimal.precision records (XML only)
        RecordCreationHook {
            models: vec![DECIMAL_PRECISION_MODEL],
            func: |session, source_file, record_key| {
                if !matches!(source_file, SourceFileKey::XmlFile(_)) {
                    return;
                }
                let st = session.st();
                let Some(&field_key) = st[record_key].fields().get(XmlFieldName::Name.as_str()) else {
                    return;
                };
                let field = &st[field_key];
                let Some(text) = field.text.as_deref().map(str::trim).filter(|t| !t.is_empty()) else {
                    return;
                };
                let entry = DecimalPrecisionEntry {
                    name: text.to_string(),
                    side: DecimalPrecisionSide::Declaration,
                    file: source_file,
                    range: field.text_range.unwrap_or(field.range),
                };
                session.sync_odoo.add_decimal_precision(entry);
            },
        },
    ]
});

/// Dispatch to all matching hooks when a record is created.
/// Called from xml_arch_builder.rs and csv_arch_builder.rs.
pub fn on_record_creation(
    session: &mut SessionInfo,
    source_file: SourceFileKey,
    record: XmlRecordKey,
) {
    let model_name = session.st()[record].model.0.clone();
    for hook in record_creation_hooks.iter() {
        // Check if hook applies to this model
        if hook.models.iter().any(|m| model_name == *m) {
            (hook.func)(session, source_file, record);
        }
    }
}

// ============================================================================
// Data File Unload Hooks
// ============================================================================

pub type FileUnloadHookFn = fn(session: &mut SessionInfo, file: SourceFileKey);

/// A hook that triggers when a data file (XML/CSV) symbol is unloaded.
pub struct FileUnloadHook {
    pub func: FileUnloadHookFn,
}

/// Registry of file unload hooks
#[allow(non_upper_case_globals)]
static file_unload_hooks: LazyLock<Vec<FileUnloadHook>> = LazyLock::new(|| {
    vec![FileUnloadHook {
        // Hook: Remove language codes when data file is unloaded
        func: |session, file| {
            SyncOdoo::remove_language_source(session, file);
        },
    }, FileUnloadHook {
        // Hook: Remove ir.config_parameter keys when data file is unloaded
        func: |session, file| {
            session.sync_odoo.remove_config_param_source(file);
        },
    }, FileUnloadHook {
        // Hook: Remove context keys when data file is unloaded
        func: |session, file| {
            session.sync_odoo.remove_context_key_source(file);
        },
    }, FileUnloadHook {
        // Hook: Remove decimal.precision names when data file is unloaded
        func: |session, file| {
            session.sync_odoo.remove_decimal_precision_source(file);
        },
    }]
});

/// Dispatch to all hooks when data file (XML/CSV) is unloaded
pub fn on_file_unload(session: &mut SessionInfo, file: SourceFileKey) {
    for hook in file_unload_hooks.iter() {
        (hook.func)(session, file);
    }
}
