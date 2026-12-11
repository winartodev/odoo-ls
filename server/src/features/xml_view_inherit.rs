//! View inheritance: the parent views of a view, and the `expr` of the `<xpath>` elements that
//! locate nodes in them.
//!
//! Odoo evaluates `expr` against the merged arch of the parent view. Here the arch of a view is
//! read again from its XML file (the symbol table keeps no arch), and `expr` is evaluated by a
//! small evaluator that covers the forms written in practice: `//tag`, `/tag`, `tag`, `.//tag`,
//! chained with `/`, with the predicates `[@attr]`, `[@attr='v']`, `[hasclass('a', 'b')]`, `[n]`,
//! `and`, `or` and parentheses. Anything else is "unknown" and is never reported.
//!
//! The merged arch of the parent is not rebuilt: the arch of every view of the chain is kept as
//! its own tree, and a node counts as present when one of them holds it. This over-approximates
//! what Odoo has at that point, which is the safe side for a diagnostic.

use std::collections::{BTreeSet, HashSet};
use std::ops::Range;

use lsp_types::{Diagnostic, Position, Range as LspRange};
use ruff_text_size::{TextRange, TextSize};

use crate::core::diagnostics::{create_diagnostic, DiagnosticCode};
use crate::core::file_mgr::FileMgr;
use crate::core::symbols::symbol_keys::{ModuleKey, SourceFileKey, XmlId, XmlRecordKey};
use crate::features::completion_xml::lookup_xml_id;
use crate::features::goto_utils::{GotoSource, GotoSourceType};
use crate::threads::SessionInfo;
use crate::utils::HashMap;

/* **********************************************************************
****************************** Arch trees *******************************
*********************************************************************** */

#[derive(Debug, Clone)]
pub struct ArchNode {
    pub tag: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<usize>,
    /// Bytes of the start tag in the file
    pub range: Range<usize>,
    /// An `<xpath>` or an element with a `position`: it designates a node of the parent, it is
    /// not content of the view
    pub locator: bool,
}

impl ArchNode {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(attr, _)| attr == name).map(|(_, value)| value.as_str())
    }
}

/// The elements of an arch, numbered in document order. Node 0 is the document itself, its only
/// child is the root element.
#[derive(Debug, Clone)]
pub struct ArchTree {
    pub nodes: Vec<ArchNode>,
    /// The arch of a view that inherits another one: its locators are not nodes of the result
    pub extension: bool,
}

/// End of the start tag that begins at `start`, quotes taken into account.
fn start_tag_end(text: &str, start: usize) -> usize {
    let mut quote = None;
    for (i, byte) in text.as_bytes().iter().enumerate().skip(start) {
        match (quote, *byte) {
            (Some(q), b) if b == q => quote = None,
            (Some(_), _) => {},
            (None, b'"' | b'\'') => quote = Some(*byte),
            (None, b'>') => return i + 1,
            _ => {},
        }
    }
    text.len()
}

impl ArchTree {
    fn new(extension: bool) -> Self {
        let document = ArchNode { tag: String::new(), attrs: vec![], children: vec![], range: 0..0, locator: false };
        ArchTree { nodes: vec![document], extension }
    }

    fn add(&mut self, parent: usize, node: roxmltree::Node, text: &str) -> usize {
        let attrs: Vec<(String, String)> = node.attributes().map(|a| (a.name().to_string(), a.value().to_string())).collect();
        let tag = node.tag_name().name().to_string();
        let start = node.range().start;
        let locator = tag == "xpath" || attrs.iter().any(|(name, _)| name == "position");
        let index = self.nodes.len();
        self.nodes.push(ArchNode { tag, attrs, children: vec![], range: start..start_tag_end(text, start), locator });
        self.nodes[parent].children.push(index);
        for child in node.children().filter(|c| c.is_element()) {
            self.add(index, child, text);
        }
        index
    }

    /// The tree of the element `root`.
    fn from_element(root: roxmltree::Node, text: &str, extension: bool) -> Self {
        let mut tree = ArchTree::new(extension);
        tree.add(0, root, text);
        tree
    }

    /// The tree whose root is a made-up `tag` element holding the children of `holder`.
    fn from_children(holder: roxmltree::Node, tag: &str, text: &str, extension: bool) -> Self {
        let mut tree = ArchTree::new(extension);
        let start = holder.range().start;
        tree.nodes.push(ArchNode { tag: tag.to_string(), attrs: vec![], children: vec![], range: start..start_tag_end(text, start), locator: false });
        tree.nodes[0].children.push(1);
        for child in holder.children().filter(|c| c.is_element()) {
            tree.add(1, child, text);
        }
        tree
    }

    pub fn parse(xml: &str, extension: bool) -> Option<Self> {
        let document = roxmltree::Document::parse(xml).ok()?;
        Some(ArchTree::from_element(document.root_element(), xml, extension))
    }

    fn root(&self) -> Option<usize> {
        self.nodes[0].children.first().copied()
    }

    fn descendants_or_self(&self, from: usize) -> Vec<usize> {
        let mut out = vec![];
        let mut stack = vec![from];
        while let Some(node) = stack.pop() {
            out.push(node);
            stack.extend(self.nodes[node].children.iter().rev());
        }
        out
    }

    /// The nodes that count as present: locators of an extension are left out.
    fn content(&self) -> impl Iterator<Item = &ArchNode> {
        self.nodes.iter().skip(1).filter(|node| !(self.extension && node.locator))
    }
}

/* **********************************************************************
******************************** XPath **********************************
*********************************************************************** */

#[derive(Debug, Clone, PartialEq)]
enum Cond {
    Attr(String, Option<String>),
    HasClass(Vec<String>),
    And(Vec<Cond>),
    Or(Vec<Cond>),
}

impl Cond {
    fn test(&self, node: &ArchNode) -> bool {
        match self {
            Cond::Attr(name, None) => node.attr(name).is_some(),
            Cond::Attr(name, Some(value)) => node.attr(name) == Some(value.as_str()),
            // No `class`: false, whatever the arguments
            Cond::HasClass(wanted) => node.attr("class").is_some_and(|class| {
                let words: Vec<&str> = class.split_whitespace().collect();
                wanted.iter().all(|w| words.contains(&w.as_str()))
            }),
            Cond::And(list) => list.iter().all(|c| c.test(node)),
            Cond::Or(list) => list.iter().any(|c| c.test(node)),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Pred {
    Index(usize),
    Cond(Cond),
}

#[derive(Debug, Clone, PartialEq)]
struct Step {
    /// Written with `//`: any depth
    deep: bool,
    /// `None` for `*`
    tag: Option<String>,
    preds: Vec<Pred>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct XPath {
    /// Starts at the document, not at the root element
    absolute: bool,
    steps: Vec<Step>,
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Slash,
    DSlash,
    LBr,
    RBr,
    LPar,
    RPar,
    Comma,
    At,
    Eq,
    Star,
    Dot,
    Str(String),
    Num(usize),
    Name(String),
}

fn tokenize(src: &str) -> Option<Vec<Tok>> {
    let bytes = src.as_bytes();
    let mut toks = vec![];
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        match byte {
            b' ' | b'\t' | b'\n' | b'\r' => i += 1,
            b'/' if bytes.get(i + 1) == Some(&b'/') => { toks.push(Tok::DSlash); i += 2 },
            b'/' => { toks.push(Tok::Slash); i += 1 },
            b'[' => { toks.push(Tok::LBr); i += 1 },
            b']' => { toks.push(Tok::RBr); i += 1 },
            b'(' => { toks.push(Tok::LPar); i += 1 },
            b')' => { toks.push(Tok::RPar); i += 1 },
            b',' => { toks.push(Tok::Comma); i += 1 },
            b'@' => { toks.push(Tok::At); i += 1 },
            b'=' => { toks.push(Tok::Eq); i += 1 },
            b'*' => { toks.push(Tok::Star); i += 1 },
            b'.' => { toks.push(Tok::Dot); i += 1 },
            b'"' | b'\'' => {
                let end = src[i + 1..].find(byte as char)? + i + 1;
                toks.push(Tok::Str(src[i + 1..end].to_string()));
                i = end + 1;
            },
            b'0'..=b'9' => {
                let end = bytes[i..].iter().position(|b| !b.is_ascii_digit()).map_or(bytes.len(), |p| i + p);
                toks.push(Tok::Num(src[i..end].parse().ok()?));
                i = end;
            },
            b if b.is_ascii_alphabetic() || b == b'_' => {
                let end = bytes[i..].iter().position(|b| !(b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))).map_or(bytes.len(), |p| i + p);
                toks.push(Tok::Name(src[i..end].to_string()));
                i = end;
            },
            // `|`, `$`, `!`, `<`, non ASCII text...
            _ => return None,
        }
    }
    Some(toks)
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn next(&mut self) -> Option<Tok> {
        let tok = self.toks.get(self.pos).cloned();
        self.pos += 1;
        tok
    }

    fn eat(&mut self, tok: Tok) -> Option<()> {
        (self.next()? == tok).then_some(())
    }

    fn keyword(&self, word: &str) -> bool {
        matches!(self.peek(), Some(Tok::Name(name)) if name == word)
    }

    fn step(&mut self, deep: bool) -> Option<Step> {
        let tag = match self.next()? {
            Tok::Star => None,
            // `ancestor::x`, `child::x`: axes are outside the subset
            Tok::Name(name) if !name.contains("::") => Some(name),
            _ => return None,
        };
        let mut preds = vec![];
        while self.peek() == Some(&Tok::LBr) {
            self.pos += 1;
            let pred = match (self.peek(), self.toks.get(self.pos + 1)) {
                (Some(Tok::Num(n)), Some(Tok::RBr)) => {
                    let n = *n;
                    self.pos += 1;
                    Pred::Index(n)
                },
                _ => Pred::Cond(self.or()?),
            };
            self.eat(Tok::RBr)?;
            preds.push(pred);
        }
        Some(Step { deep, tag, preds })
    }

    fn or(&mut self) -> Option<Cond> {
        let mut list = vec![self.and()?];
        while self.keyword("or") {
            self.pos += 1;
            list.push(self.and()?);
        }
        Some(if list.len() == 1 { list.remove(0) } else { Cond::Or(list) })
    }

    fn and(&mut self) -> Option<Cond> {
        let mut list = vec![self.atom()?];
        while self.keyword("and") {
            self.pos += 1;
            list.push(self.atom()?);
        }
        Some(if list.len() == 1 { list.remove(0) } else { Cond::And(list) })
    }

    fn atom(&mut self) -> Option<Cond> {
        match self.next()? {
            Tok::At => {
                let Tok::Name(name) = self.next()? else { return None };
                if self.peek() == Some(&Tok::Eq) {
                    self.pos += 1;
                    let Tok::Str(value) = self.next()? else { return None };
                    return Some(Cond::Attr(name, Some(value)));
                }
                Some(Cond::Attr(name, None))
            },
            Tok::LPar => {
                let inner = self.or()?;
                self.eat(Tok::RPar)?;
                Some(inner)
            },
            Tok::Name(name) if name == "hasclass" => {
                self.eat(Tok::LPar)?;
                let mut classes = vec![];
                loop {
                    let Tok::Str(class) = self.next()? else { return None };
                    classes.push(class);
                    match self.next()? {
                        Tok::Comma => {},
                        Tok::RPar => break,
                        _ => return None,
                    }
                }
                Some(Cond::HasClass(classes))
            },
            _ => None,
        }
    }
}

impl XPath {
    /// `None` when `src` is not in the subset: the caller must then stay silent.
    pub fn parse(src: &str) -> Option<XPath> {
        // `%(xml_id)d` is replaced by the id when the arch is loaded, in the parent and in the
        // expression alike, each from its own module: the texts cannot be compared
        if src.contains("%(") {
            return None;
        }
        let mut parser = Parser { toks: tokenize(src)?, pos: 0 };
        let (absolute, mut deep) = match parser.peek()? {
            Tok::DSlash => { parser.pos += 1; (true, true) },
            Tok::Slash => { parser.pos += 1; (true, false) },
            Tok::Dot => {
                parser.pos += 1;
                match parser.next()? {
                    Tok::DSlash => (false, true),
                    Tok::Slash => (false, false),
                    _ => return None,
                }
            },
            _ => (false, false),
        };
        let mut steps = vec![];
        loop {
            steps.push(parser.step(deep)?);
            match parser.next() {
                None => break,
                Some(Tok::Slash) => deep = false,
                Some(Tok::DSlash) => deep = true,
                Some(_) => return None,
            }
        }
        Some(XPath { absolute, steps })
    }

    /// The nodes of `tree` the expression selects, in document order. Odoo takes the first.
    pub fn eval(&self, tree: &ArchTree) -> Vec<usize> {
        let Some(root) = tree.root() else { return vec![] };
        let mut context = vec![if self.absolute { 0 } else { root }];
        for step in &self.steps {
            let mut out = BTreeSet::new();
            for &from in &context {
                let bases = if step.deep { tree.descendants_or_self(from) } else { vec![from] };
                for base in bases {
                    let mut candidates: Vec<usize> = tree.nodes[base].children.iter().copied().filter(|&n| {
                        let node = &tree.nodes[n];
                        step.tag.as_ref().is_none_or(|tag| *tag == node.tag) && !(tree.extension && node.locator)
                    }).collect();
                    for pred in &step.preds {
                        candidates = match pred {
                            Pred::Index(n) => n.checked_sub(1).and_then(|n| candidates.get(n)).copied().into_iter().collect(),
                            Pred::Cond(cond) => candidates.into_iter().filter(|&n| cond.test(&tree.nodes[n])).collect(),
                        };
                    }
                    out.extend(candidates);
                }
            }
            context = out.into_iter().collect();
            if context.is_empty() {
                break;
            }
        }
        context
    }

    /// Only the last step, at any depth, without the position: what is left of the expression
    /// when the structure around the node is not trusted.
    fn relaxed(&self) -> XPath {
        let last = self.steps.last().expect("a parsed expression has a step");
        XPath {
            absolute: true,
            steps: vec![Step {
                deep: true,
                tag: last.tag.clone(),
                preds: last.preds.iter().filter(|p| !matches!(p, Pred::Index(_))).cloned().collect(),
            }],
        }
    }
}

/* **********************************************************************
*************************** Views and chains ****************************
*********************************************************************** */

/// A view read back from its file.
struct ViewData {
    file: SourceFileKey,
    tree: ArchTree,
    inherit_id: Option<String>,
    module: Option<ModuleKey>,
    /// `None` when it is written in a form that is not a plain number
    priority: Option<i64>,
    primary: bool,
    /// A QWeb template: its siblings are not indexed, so nothing can be said about its arch
    qweb: bool,
    /// `expr` and the bytes of the value of each `<xpath>` of the arch
    xpaths: Vec<(String, Range<usize>)>,
}

pub struct ChainView {
    pub key: XmlId,
    pub priority: Option<i64>,
    pub file: SourceFileKey,
    pub tree: ArchTree,
}

/// The views a view inherits, the parent first.
pub struct ParentChain {
    pub views: Vec<ChainView>,
    /// Every view of the chain was read, up to a root, and none is a template: only then the
    /// absence of a node means something
    pub sure: bool,
}

impl ArchTree {
    /// Whether what is put at `node` is read against another model than the one of the view: the
    /// node is below a `<field>` or a `<groupby>` (the sub-view of a field), or in the `<header>`
    /// of a list. `inside` is whether the content goes inside `node` rather than around it.
    fn in_sub_view(&self, node: usize, inside: bool) -> bool {
        let mut parents = vec![None; self.nodes.len()];
        for (index, candidate) in self.nodes.iter().enumerate() {
            for &child in &candidate.children {
                parents[child] = Some(index);
            }
        }
        let own_context = |index: usize| match self.nodes[index].tag.as_str() {
            "field" | "groupby" => true,
            "header" => parents[index].is_some_and(|parent| matches!(self.nodes[parent].tag.as_str(), "list" | "tree")),
            _ => false,
        };
        if inside && own_context(node) {
            return true;
        }
        let mut current = parents[node];
        while let Some(index) = current {
            if own_context(index) {
                return true;
            }
            current = parents[index];
        }
        false
    }
}

impl ParentChain {
    /// Whether the nodes `expr` designates in the views of the chain exist, and none of them is
    /// where the fields read are the ones of another model than the view's (see `in_sub_view`).
    /// `position` is the one of the locator: content goes inside the node when it is `inside` or absent.
    pub fn locates_in_view_model(&self, expr: &str, position: Option<&str>) -> bool {
        if !self.sure {
            return false;
        }
        let Some(xpath) = XPath::parse(expr) else { return false };
        let inside = matches!(position, None | Some("inside"));
        let mut found = false;
        for view in &self.views {
            for node in xpath.eval(&view.tree) {
                found = true;
                if view.tree.in_sub_view(node, inside) {
                    return false;
                }
            }
        }
        found
    }
}

fn file_text(session: &SessionInfo, file: SourceFileKey) -> Option<String> {
    let path = session.st().file_path(file);
    if let Some(info) = session.file_mgr().get_file_info(path)
        && let Some(document) = session.file_mgr()[info].file_info_ast.text_document.as_ref() {
        return Some(document.contents().to_string());
    }
    std::fs::read_to_string(path).ok()
}

fn field_of<'a, 'input>(record: roxmltree::Node<'a, 'input>, name: &str) -> Option<roxmltree::Node<'a, 'input>> {
    record.children().find(|c| c.is_element() && c.has_tag_name("field") && c.attribute("name") == Some(name))
}

fn field_text(record: roxmltree::Node, name: &str) -> Option<String> {
    field_of(record, name)?.text().map(|t| t.trim().to_string())
}

/// The `inherit_id` a `record` or a `template` element declares, as written.
fn declared_inherit_id(node: roxmltree::Node) -> Option<String> {
    let value = match node.tag_name().name() {
        "record" => field_of(node, "inherit_id")?.attribute("ref")?,
        "template" => node.attribute("inherit_id")?,
        _ => return None,
    };
    Some(value.trim().to_string()).filter(|v| !v.is_empty())
}

fn collect_xpaths(holder: roxmltree::Node) -> Vec<(String, Range<usize>)> {
    holder.descendants()
        .filter(|n| n.is_element() && n.has_tag_name("xpath"))
        .filter_map(|n| n.attribute_node("expr"))
        .map(|attr| (attr.value().to_string(), attr.range_value()))
        .collect()
}

fn load_view(session: &SessionInfo, id: XmlId) -> Option<ViewData> {
    let (symbol, range, model_is_view) = match id {
        XmlId::XmlRecord(key) => {
            let record = &session.st()[key];
            (key.into(), record.range, record.model.0 == "ir.ui.view")
        },
        XmlId::XmlTemplate(key) => (key.into(), session.st()[key].range, true),
        _ => return None,
    };
    if !model_is_view {
        return None;
    }
    let file = session.st().get_file(symbol)?;
    let module = session.st().find_module(symbol);
    let text = file_text(session, file)?;
    let document = roxmltree::Document::parse(&text).ok()?;
    let start = range.start().to_usize();
    let node = document.descendants().find(|n| n.is_element() && n.range().start == start && matches!(n.tag_name().name(), "record" | "template"))?;
    let inherit_id = declared_inherit_id(node);
    let extension = inherit_id.is_some();
    if node.tag_name().name() == "template" {
        let priority = node.attribute("priority").map_or(Some(16), |p| p.trim().parse().ok());
        return Some(ViewData {
            file,
            tree: ArchTree::from_children(node, "t", &text, extension),
            inherit_id,
            module,
            priority,
            primary: node.attribute("primary").is_some_and(|p| p.eq_ignore_ascii_case("true")),
            qweb: true,
            xpaths: collect_xpaths(node).into_iter().filter(|(_, r)| r.start > start).collect(),
        });
    }
    let arch = ["arch", "arch_db"].iter().find_map(|name| field_of(node, name))?;
    let elements: Vec<_> = arch.children().filter(|c| c.is_element()).collect();
    let tree = match elements.as_slice() {
        [] => return None,
        [root] => ArchTree::from_element(*root, &text, extension),
        _ => ArchTree::from_children(arch, "data", &text, extension),
    };
    Some(ViewData {
        file,
        qweb: field_text(node, "type").as_deref() == Some("qweb") || tree.nodes.get(1).is_some_and(|n| n.tag == "t"),
        tree,
        inherit_id,
        module,
        priority: field_of(node, "priority").map_or(Some(16), |f| f.attribute("eval").map(str::to_string).or_else(|| field_text(node, "priority")).and_then(|p| p.trim().parse().ok())),
        primary: field_text(node, "mode").as_deref() == Some("primary"),
        xpaths: collect_xpaths(arch),
    })
}

/// The views `inherit_ref` (as written in the module `from`) designates, then the ones it
/// inherits in turn, with a guard against cycles. `None` when the first one cannot be read.
pub fn resolve_chain(session: &SessionInfo, from: ModuleKey, inherit_ref: &str) -> Option<ParentChain> {
    let mut views = vec![];
    let mut sure = true;
    let mut visited = HashSet::new();
    let mut next = Some((inherit_ref.to_string(), from));
    while let Some((reference, module)) = next.take() {
        let found = lookup_xml_id(session, module, &reference);
        let loaded = match found.as_slice() {
            [id] if visited.insert(*id) => load_view(session, *id).map(|data| (*id, data)),
            _ => None,
        };
        let Some((key, data)) = loaded else {
            if views.is_empty() {
                return None;
            }
            sure = false;
            break;
        };
        if data.qweb {
            sure = false;
        }
        next = data.inherit_id.clone().zip(data.module);
        // An ancestor that names a parent but has no module to resolve it from cannot be followed
        if data.inherit_id.is_some() && next.is_none() {
            sure = false;
        }
        views.push(ChainView { key, priority: data.priority, file: data.file, tree: data.tree });
    }
    Some(ParentChain { views, sure })
}

/// The arch of the views Odoo applies to the chain before `own`: the views that inherit a view of
/// the chain, other than `own`, whose `priority` does not put them after the view of the chain
/// they sit next to, and everything that inherits those, at any depth. `None` when one of them
/// cannot be read.
fn sibling_trees(session: &SessionInfo, chain: &ParentChain, own: XmlRecordKey, own_priority: i64) -> Option<Vec<ArchTree>> {
    // Who inherits whom, over every view of the workspace
    let mut children: HashMap<XmlId, Vec<XmlRecordKey>> = HashMap::default();
    let mut seen = HashSet::new();
    for module in session.sync_odoo.modules.values() {
        let Some(module) = module.upgrade(session.st()) else { continue };
        for set in session.st()[module].xml_ids.values() {
            for id in set.iter_valid(session.st()) {
                let XmlId::XmlRecord(key) = id else { continue };
                if !seen.insert(key) {
                    continue;
                }
                let record = &session.st()[key];
                if record.model.0 != "ir.ui.view" {
                    continue;
                }
                let Some((reference, _)) = record.fields().get("inherit_id").and_then(|f| session.st()[*f].ref_key.clone()) else { continue };
                let Some(record_module) = session.st().find_module(key) else { continue };
                for target in lookup_xml_id(session, record_module, &reference) {
                    children.entry(target).or_default().push(key);
                }
            }
        }
    }
    let chain_keys: HashSet<XmlId> = chain.views.iter().map(|view| view.key).collect();
    let mut trees = vec![];
    let mut visited: HashSet<XmlRecordKey> = HashSet::new();
    visited.insert(own);
    // The views of the chain, with the priority they are compared with: the one of the view of
    // the chain below them, or the one of `own` for the parent
    let mut pending: Vec<XmlRecordKey> = vec![];
    for (i, view) in chain.views.iter().enumerate() {
        let limit = if i == 0 { Some(own_priority) } else { chain.views[i - 1].priority };
        for &child in children.get(&view.key).map(Vec::as_slice).unwrap_or_default() {
            if chain_keys.contains(&XmlId::XmlRecord(child)) {
                continue;
            }
            let data = load_view(session, XmlId::XmlRecord(child))?;
            let after = limit.zip(data.priority).is_some_and(|(limit, priority)| priority > limit);
            if !data.primary && !after && visited.insert(child) {
                pending.push(child);
                trees.push(data.tree);
            }
        }
    }
    while let Some(view) = pending.pop() {
        for &child in children.get(&XmlId::XmlRecord(view)).map(Vec::as_slice).unwrap_or_default() {
            if !visited.insert(child) {
                continue;
            }
            let data = load_view(session, XmlId::XmlRecord(child))?;
            if data.primary {
                continue;
            }
            pending.push(child);
            trees.push(data.tree);
        }
    }
    Some(trees)
}

/* **********************************************************************
****************************** Diagnostics ******************************
*********************************************************************** */

/// Reports the `<xpath>` of the view `record` whose `expr` is in the subset and matches no node
/// of the views it inherits. Silent whenever the chain, or what applies to it, is uncertain.
/// The files the answer depends on are pushed to `dependencies`.
pub fn validate_view(session: &SessionInfo, module: ModuleKey, record: XmlRecordKey, diagnostics: &mut Vec<Diagnostic>, dependencies: &mut Vec<SourceFileKey>) {
    let symbol = &session.st()[record];
    if symbol.model.0 != "ir.ui.view" {
        return;
    }
    let Some((inherit_ref, _)) = symbol.fields().get("inherit_id").and_then(|f| session.st()[*f].ref_key.clone()) else { return };
    let Some(own) = load_view(session, XmlId::XmlRecord(record)) else { return };
    if own.qweb {
        return;
    }
    let to_check: Vec<(XPath, Range<usize>, String)> = own.xpaths.iter()
        .filter_map(|(expr, range)| XPath::parse(expr).map(|xpath| (xpath, range.clone(), expr.clone())))
        .collect();
    if to_check.is_empty() {
        return;
    }
    // How early the siblings are applied is unknown
    let Some(own_priority) = own.priority else { return };
    let Some(chain) = resolve_chain(session, module, &inherit_ref) else { return };
    let own_file = own.file;
    for view in &chain.views {
        if view.file != own_file && !dependencies.contains(&view.file) {
            dependencies.push(view.file);
        }
    }
    if !chain.sure {
        return;
    }
    let mut siblings: Option<Option<Vec<ArchTree>>> = None;
    for (xpath, range, expr) in to_check {
        let relaxed = xpath.relaxed();
        // What the view itself adds counts only when it is written before the `<xpath>`
        let before = |query: &XPath| query.eval(&own.tree).into_iter().any(|n| own.tree.nodes[n].range.start < range.start);
        let mut found = chain.views.iter().any(|v| !xpath.eval(&v.tree).is_empty() || !relaxed.eval(&v.tree).is_empty())
            || before(&xpath)
            || before(&relaxed);
        if !found {
            let trees = siblings.get_or_insert_with(|| sibling_trees(session, &chain, record, own_priority));
            // A sibling that cannot be read: no certainty, no report
            found = trees.as_ref().is_none_or(|trees| trees.iter().any(|t| !xpath.eval(t).is_empty() || !relaxed.eval(t).is_empty()));
        }
        if found {
            continue;
        }
        if let Some(diagnostic) = create_diagnostic(session, DiagnosticCode::OLS05079, &[&expr, &inherit_ref]) {
            diagnostics.push(Diagnostic {
                range: LspRange { start: Position::new(range.start as u32, 0), end: Position::new(range.end as u32, 0) },
                ..diagnostic
            });
        }
    }
}

/* **********************************************************************
****************************** Definition *******************************
*********************************************************************** */

/// Go to definition from the `expr` of an `<xpath>` to its node in the parent view, when there
/// is exactly one candidate.
pub fn definition(session: &mut SessionInfo, file_symbol: SourceFileKey, document: &roxmltree::Document, offset: usize) -> Vec<GotoSource> {
    let Some(attr) = document.descendants()
        .filter(|n| n.is_element() && n.has_tag_name("xpath"))
        .filter_map(|n| n.attribute_node("expr").map(|attr| (n, attr)))
        .find(|(_, attr)| attr.range_value().start <= offset && offset <= attr.range_value().end) else { return vec![] };
    let (node, attr) = attr;
    let Some(xpath) = XPath::parse(attr.value()) else { return vec![] };
    let Some(inherit_ref) = node.ancestors().find_map(declared_inherit_id) else { return vec![] };
    let Some(module) = session.st().find_module(file_symbol) else { return vec![] };
    let Some(chain) = resolve_chain(session, module, &inherit_ref) else { return vec![] };
    let mut candidates = vec![];
    for view in &chain.views {
        for index in xpath.eval(&view.tree) {
            candidates.push((view.file, view.tree.nodes[index].range.clone()));
        }
    }
    let [(file, range)] = candidates.as_slice() else { return vec![] };
    let target = session.st().file_path(*file).to_string();
    let own_path = session.st().path(file_symbol).to_string();
    let origin = FileMgr::std_range_to_range(session, &own_path, &attr.range_value());
    vec![GotoSource {
        source: GotoSourceType::Location {
            uri: target,
            range: TextRange::new(TextSize::new(range.start as u32), TextSize::new(range.end as u32)),
        },
        origin_selection_range: Some(origin),
    }]
}

/* **********************************************************************
****************************** Completion *******************************
*********************************************************************** */

/// What the caret asks for in an `expr`.
#[derive(Debug, PartialEq)]
pub enum ExprContext {
    /// A tag name, after `/`, `//` or at the start
    Tag { prefix: String },
    /// The value of `@name` or `@string` in a predicate of a step on `tag`
    Value { tag: Option<String>, attr: String, prefix: String },
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':' | '.')
}

/// Position of the `[` the end of `text` is inside, ignoring what is quoted.
fn open_bracket(text: &str) -> Option<usize> {
    let mut stack = vec![];
    let mut quote = None;
    for (i, c) in text.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {},
            (None, '\'' | '"') => quote = Some(c),
            (None, '[') => stack.push(i),
            (None, ']') => { stack.pop(); },
            _ => {},
        }
    }
    stack.pop()
}

/// What is asked at the end of `before`, the part of `expr` that precedes the caret.
pub fn expr_context(before: &str) -> Option<ExprContext> {
    if before.contains('&') {
        return None;
    }
    let mut quote: Option<(char, usize)> = None;
    for (i, c) in before.char_indices() {
        match quote {
            Some((q, _)) if c == q => quote = None,
            Some(_) => {},
            None if c == '\'' || c == '"' => quote = Some((c, i)),
            None => {},
        }
    }
    if let Some((_, at)) = quote {
        let head = before[..at].trim_end().strip_suffix('=')?.trim_end();
        let name_len = head.chars().rev().take_while(|&c| is_name_char(c)).count();
        let attr = &head[head.len() - name_len..];
        head[..head.len() - name_len].strip_suffix('@')?;
        if !matches!(attr, "name" | "string") {
            return None;
        }
        let bracket = open_bracket(&before[..at])?;
        let step = before[..bracket].rsplit('/').next().unwrap_or_default().trim();
        let tag = (!step.is_empty() && step != "*").then(|| step.to_string());
        return Some(ExprContext::Value { tag, attr: attr.to_string(), prefix: before[at + 1..].to_string() });
    }
    if open_bracket(before).is_some() {
        return None;
    }
    let ident_len = before.chars().rev().take_while(|&c| is_name_char(c)).count();
    let head = &before[..before.len() - ident_len];
    if !(head.is_empty() || head.ends_with('/')) {
        return None;
    }
    Some(ExprContext::Tag { prefix: before[before.len() - ident_len..].to_string() })
}

/// `(label, detail)` candidates for `context`, from the views of the chain.
pub fn completion_names(chain: &ParentChain, context: &ExprContext) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![];
    let mut seen = HashSet::new();
    for view in &chain.views {
        for node in view.tree.content() {
            match context {
                ExprContext::Tag { .. } => {
                    if seen.insert(node.tag.clone()) {
                        out.push((node.tag.clone(), String::new()));
                    }
                },
                ExprContext::Value { tag, attr, .. } => {
                    if tag.as_ref().is_some_and(|tag| *tag != node.tag) {
                        continue;
                    }
                    if let Some(value) = node.attr(attr).filter(|v| !v.is_empty())
                        && seen.insert(value.to_string()) {
                        out.push((value.to_string(), node.tag.clone()));
                    }
                },
            }
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARCH: &str = r#"<form>
        <sheet>
            <group name="main">
                <field name="partner_id"/>
                <field name="name" string="Name"/>
                <div class="a b c" name="both"/>
                <div class="a" name="only_a"/>
                <div name="no_class"/>
            </group>
            <notebook><page name="p1"><field name="line_ids"/></page></notebook>
        </sheet>
    </form>"#;

    fn names(expr: &str) -> Vec<String> {
        let tree = ArchTree::parse(ARCH, false).unwrap();
        let xpath = XPath::parse(expr).unwrap_or_else(|| panic!("{expr} is in the subset"));
        xpath.eval(&tree).into_iter()
            .map(|n| tree.nodes[n].attr("name").unwrap_or(&tree.nodes[n].tag).to_string())
            .collect()
    }

    #[test]
    fn hasclass_needs_every_class() {
        assert_eq!(names("//div[hasclass('a', 'b')]"), vec!["both"]);
        assert_eq!(names("//div[hasclass('a')]"), vec!["both", "only_a"]);
        assert!(names("//div[hasclass('a', 'zzz')]").is_empty());
    }

    #[test]
    fn hasclass_is_false_without_a_class_attribute() {
        assert!(names("//field[hasclass('a')]").is_empty());
        assert_eq!(names("//div[@name='no_class' or hasclass('b')]"), vec!["both", "no_class"]);
    }

    #[test]
    fn tags_and_paths() {
        assert_eq!(names("//field[@name='partner_id']"), vec!["partner_id"]);
        assert_eq!(names("/form/sheet/group"), vec!["main"]);
        assert_eq!(names("sheet/group/field[2]"), vec!["name"]);
        assert_eq!(names(".//page"), vec!["p1"]);
        assert_eq!(names("//page//field"), vec!["line_ids"]);
        assert_eq!(names("//form"), vec!["form"]);
        assert!(names(".//form").is_empty());
        assert!(names("/sheet").is_empty());
        assert!(names("//field[@name='missing']").is_empty());
        assert_eq!(names("//field[@string]"), vec!["name"]);
    }

    #[test]
    fn and_binds_tighter_than_or() {
        assert_eq!(names("//div[@name='both' or @name='only_a' and hasclass('b')]"), vec!["both"]);
        assert_eq!(names("//div[(@name='both' or @name='only_a') and hasclass('b')]"), vec!["both"]);
    }

    #[test]
    fn index_counts_among_the_siblings_of_the_tag() {
        assert_eq!(names("//group/field[1]"), vec!["partner_id"]);
        assert_eq!(names("//div[3]"), vec!["no_class"]);
        assert!(names("//div[4]").is_empty());
    }

    #[test]
    fn outside_the_subset_is_unknown() {
        for expr in ["//a | //b", "ancestor::x", "//field/..", "//field[position()=1]", "//field[last()]",
            "//button[@name='%(m.action)d']", "//field[@name!='x']", "//field[contains(@name, 'x')]", "//field[text()='x']", "//*[@name=$v]", "", "//", "//field[", "//field[@name='x'"] {
            assert!(XPath::parse(expr).is_none(), "{expr:?} must be unknown");
        }
    }

    #[test]
    fn locators_of_an_extension_are_not_nodes() {
        let xml = r#"<data><field name="x" position="after"><field name="added"/></field><xpath expr="//y" position="inside"><div name="in_xpath"/></xpath></data>"#;
        let tree = ArchTree::parse(xml, true).unwrap();
        assert!(XPath::parse("//field[@name='x']").unwrap().eval(&tree).is_empty());
        assert!(XPath::parse("//xpath").unwrap().eval(&tree).is_empty());
        assert_eq!(XPath::parse("//field[@name='added']").unwrap().eval(&tree).len(), 1);
        assert_eq!(XPath::parse("//div[@name='in_xpath']").unwrap().eval(&tree).len(), 1);
    }

    #[test]
    fn relaxed_keeps_the_last_step_only() {
        let tree = ArchTree::parse(ARCH, false).unwrap();
        let xpath = XPath::parse("//notebook/field[@name='partner_id'][1]").unwrap();
        assert!(xpath.eval(&tree).is_empty());
        assert_eq!(xpath.relaxed().eval(&tree).len(), 1);
    }

    #[test]
    fn expr_context_reads_the_caret() {
        assert_eq!(expr_context("//"), Some(ExprContext::Tag { prefix: String::new() }));
        assert_eq!(expr_context("//gr"), Some(ExprContext::Tag { prefix: "gr".into() }));
        assert_eq!(expr_context("//group/fi"), Some(ExprContext::Tag { prefix: "fi".into() }));
        assert_eq!(expr_context("//field[@name='pa"), Some(ExprContext::Value { tag: Some("field".into()), attr: "name".into(), prefix: "pa".into() }));
        assert_eq!(expr_context("//group[@name = \""), Some(ExprContext::Value { tag: Some("group".into()), attr: "name".into(), prefix: String::new() }));
        assert_eq!(expr_context("//*[@string='"), Some(ExprContext::Value { tag: None, attr: "string".into(), prefix: String::new() }));
        assert_eq!(expr_context("//field[@class='"), None);
        assert_eq!(expr_context("//field[@"), None);
        assert_eq!(expr_context("//field[@name='x']"), None);
    }
}
