//! Completion inside the Python expression held by the text of an XML field (the `domain_force` of
//! `ir.rule`): the variables of its evaluation context, and the attributes of the ones that are
//! records. The text is the one of a document being typed, so it is read lexically, from the
//! start of the text run to the caret, never parsed.

use std::ops::Range;

use crate::core::xml_eval_context::{self, ExprVariable};
use crate::threads::SessionInfo;

/// What the caret asks for in an expression.
pub enum ExprWant {
    /// A name: `(name, type)` of the variables and constants that can be written here
    Variables(Vec<(String, String)>),
    /// An attribute of a record: the fields of `model` once `chain` (fields) is followed from it
    Fields { model: String, chain: Vec<String> },
}

pub struct ExprCompletion {
    pub want: ExprWant,
    /// Bytes replaced by the chosen item: the word under the caret
    pub range: Range<usize>,
    /// The typed part of the word
    pub prefix: String,
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Is the caret inside a string literal of the text before it?
fn in_string(before: &str) -> bool {
    let plain = before.replace("&quot;", "\"").replace("&apos;", "'");
    plain.matches('\'').count() % 2 == 1 || plain.matches('"').count() % 2 == 1
}

/// The completion of the text of the field `field` of a record of `model`, with the caret at
/// `offset`. The text run starts at `run_start`. `None` when this field holds no expression with a
/// known context, or the caret is not where a name or an attribute goes.
pub fn complete_text(session: &SessionInfo, text: &str, offset: usize, run_start: usize, model: &str, field: &str) -> Option<ExprCompletion> {
    let variables = xml_eval_context::text_variables(model, field)?;
    let before = text.get(run_start..offset)?;
    if in_string(before) {
        return None;
    }
    let bytes = text.as_bytes();
    let mut start = offset;
    while start > run_start && is_word_byte(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = offset;
    while bytes.get(end).is_some_and(|&byte| is_word_byte(byte)) {
        end += 1;
    }
    // `a.b.` before the word: the words of the chain, the first one being a variable
    let mut chain = vec![];
    let mut pos = start;
    while pos > run_start && bytes[pos - 1] == b'.' {
        let word_end = pos - 1;
        let mut word_start = word_end;
        while word_start > run_start && is_word_byte(bytes[word_start - 1]) {
            word_start -= 1;
        }
        if word_start == word_end {
            return None;
        }
        chain.push(text[word_start..word_end].to_string());
        pos = word_start;
    }
    let prefix = text[start..offset].to_string();
    if chain.is_empty() {
        let mut names = variables.iter().map(|variable| (variable.name.to_string(), variable.detail.to_string())).collect::<Vec<_>>();
        names.extend(xml_eval_context::conditional_variable(session, model, field).map(|v: ExprVariable| (v.name.to_string(), v.detail.to_string())));
        names.extend(["True", "False", "None"].map(|name| (name.to_string(), String::new())));
        return Some(ExprCompletion { want: ExprWant::Variables(names), range: start..end, prefix });
    }
    chain.reverse();
    let base = variables.iter().find(|variable| variable.name == chain[0])?;
    Some(ExprCompletion {
        want: ExprWant::Fields { model: base.model?.to_string(), chain: chain.split_off(1) },
        range: start..end,
        prefix,
    })
}
