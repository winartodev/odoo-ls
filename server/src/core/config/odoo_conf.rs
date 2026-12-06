//! Minimal `odoo.conf` reader: only the `addons_path` option of the `[options]`
//! section is needed. `odoo.conf` is the source of truth for the addons paths;
//! `odools.toml` only holds overrides on top of it.

use std::fs;
use std::path::Path;

use crate::utils::{HashSet, PathSanitizer};

use super::value::{ConfigValue, Profile, ProfileSet, Sourced};
use super::ConfigKey;

pub(super) const ODOO_CONF_FILE: &str = "odoo.conf";

/// Raw `addons_path` entries of an `odoo.conf` text: split on commas, trimmed,
/// without empty entries or duplicates, order kept. Entries are left as written
/// (relative paths are resolved later, against the folder of the conf file).
pub(super) fn parse_addons_path(contents: &str) -> Vec<String> {
    let mut in_options = false;
    let mut value: Option<String> = None;
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        // Continuation of a multi-line value (indented line).
        if line.starts_with([' ', '\t'])
            && let Some(v) = value.as_mut()
        {
            v.push_str(trimmed);
            continue;
        }
        if let Some(section) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            in_options = section.trim() == "options";
            continue;
        }
        if !in_options {
            continue;
        }
        if let Some((key, val)) = trimmed.split_once('=')
            && key.trim() == "addons_path"
        {
            value = Some(val.trim().to_string());
        }
    }
    let mut seen = HashSet::default();
    value
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty() && seen.insert(s.to_string()))
        .map(str::to_string)
        .collect()
}

/// Add the `addons_path` of `<dir>/odoo.conf` (if it exists) to every profile of
/// `set`, which was parsed from `<dir>/odools.toml`. A `default` profile is
/// created when the file declares none, so the paths are never lost.
pub(super) fn merge_sibling_odoo_conf(set: &mut ProfileSet, dir: &Path) -> Result<(), String> {
    let conf = dir.join(ODOO_CONF_FILE);
    if !conf.is_file() {
        return Ok(());
    }
    let contents =
        fs::read_to_string(&conf).map_err(|e| format!("{}: {e}", conf.sanitize()))?;
    let entries = parse_addons_path(&contents);
    if entries.is_empty() {
        return Ok(());
    }
    let source = conf.sanitize();
    set.entry(super::value::DEFAULT_PROFILE_NAME.to_string())
        .or_insert_with(|| Profile::new(super::value::DEFAULT_PROFILE_NAME));
    for profile in set.values_mut() {
        let mut list: Vec<Sourced<String>> = match profile.values.remove(&ConfigKey::AddonsPaths) {
            Some(ConfigValue::List(items)) => items,
            _ => Vec::new(),
        };
        list.extend(entries.iter().map(|e| Sourced::new(e.clone(), source.clone())));
        let grouped = super::value::group_sourced_iters(list).collect();
        profile
            .values
            .insert(ConfigKey::AddonsPaths, ConfigValue::List(grouped));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::parse_addons_path;

    #[test]
    fn parses_section_and_continuation() {
        let text = "[other]\naddons_path = nope\n[options]\n# c\naddons_path = a, b ,,a,\n  c\n";
        assert_eq!(parse_addons_path(text), vec!["a", "b", "c"]);
    }

    #[test]
    fn missing_option_is_empty() {
        assert!(parse_addons_path("[options]\nport = 1\n").is_empty());
    }
}
