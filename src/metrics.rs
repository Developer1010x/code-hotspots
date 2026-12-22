//! The complexity walker.
//!
//! One pass over the syntax tree with a cursor and an explicit stack, so input
//! nesting depth costs heap, not thread stack. Every function-like node opens a
//! `Frame`; closing a frame folds its totals into the enclosing one in O(1), which
//! keeps the walk linear even when functions nest thousands deep.

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::time::{Duration, Instant};

use serde::Serialize;
use tree_sitter::{Node, ParseOptions, Parser, Tree};

use crate::lang::{Lang, LangInfo, Rule};

/// Longest name we keep. Hostile input can nest classes without limit.
const MAX_NAME: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Function {
    /// Qualified name, for example `Class.method`.
    pub name: String,
    /// First and last line, 1-based and inclusive.
    pub start_line: usize,
    pub end_line: usize,
    pub cyclomatic: u64,
    pub cognitive: u64,
    /// The parser had to recover from a syntax error inside this function, so the
    /// numbers may be low.
    pub parse_error: bool,
    #[serde(skip)]
    pub bytes: (usize, usize),
    /// Index of the enclosing reported function.
    #[serde(skip)]
    pub parent: Option<usize>,
}

#[derive(Clone, Debug, Default)]
pub struct FileMetrics {
    pub functions: Vec<Function>,
    /// Lines that are not blank. Comments are included.
    pub loc: usize,
    /// All functions plus decisions in code outside functions.
    pub cyclomatic: u64,
    pub cognitive: u64,
    pub parse_error: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Skip {
    TooLarge(u64),
    Binary,
    Timeout,
    Unreadable(String),
}

impl std::fmt::Display for Skip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Skip::TooLarge(n) => write!(f, "{n} bytes is over --max-bytes"),
            Skip::Binary => write!(f, "contains NUL bytes, looks binary"),
            Skip::Timeout => write!(f, "parsing hit --parse-timeout-ms"),
            Skip::Unreadable(e) => write!(f, "cannot read: {e}"),
        }
    }
}

pub fn analyze(lang: Lang, source: &[u8], timeout: Duration) -> Result<FileMetrics, Skip> {
    if source[..source.len().min(8192)].contains(&0) {
        return Err(Skip::Binary);
    }
    let info = lang.info();
    let tree = parse(info, source, timeout).ok_or(Skip::Timeout)?;
    let mut out = Walker::new(lang, info, source).run(&tree);
    out.loc = source
        .split(|&b| b == b'\n')
        .filter(|l| !l.trim_ascii().is_empty())
        .count();
    Ok(out)
}

fn parse(info: &LangInfo, source: &[u8], timeout: Duration) -> Option<Tree> {
    let mut parser = Parser::new();
    parser
        .set_language(&info.language)
        .expect("grammar ABI is checked by the tests");
    let start = Instant::now();
    let mut progress = |_: &tree_sitter::ParseState| {
        if start.elapsed() > timeout {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    parser.parse_with_options(
        &mut |byte, _| source.get(byte..).unwrap_or(&[]),
        None,
        Some(ParseOptions::new().progress_callback(&mut progress)),
    )
}

/// Totals for one function-like node (or, at the bottom of the stack, the file).
#[derive(Default)]
struct Frame {
    /// Index into `functions`; `None` for the file and for folded closures.
    unit: Option<usize>,
    /// `unit`, or that of the closest frame around this one that has one.
    nearest: Option<usize>,
    /// Nesting level at which the body starts.
    base: u64,
    decisions: u64,
    /// Cognitive increments made directly in this body.
    cog: u64,
    /// How many of those were structural, that is, subject to nesting.
    structural: u64,
    /// The same two totals from nested functions, before the extra level that
    /// being nested in this function adds.
    child_cog: u64,
    child_structural: u64,
    /// Python wrapper function: see `is_python_wrapper`.
    wrapper: bool,
}

/// Walker state for one node on the path from the root.
#[derive(Clone, Copy)]
struct Level<'t> {
    node: Node<'t>,
    rule: Rule,
    nest: u64,
    /// Already counted as part of an enclosing sequence of logical operators.
    in_seq: bool,
    /// Named children entered so far.
    named_seen: u32,
    container: usize,
    opened_frame: bool,
}

struct Container {
    name: String,
    /// The class part only, used to resolve `self.f()`. Empty outside a class.
    class: String,
}

/// What a call refers to, as far as syntax can tell.
#[derive(PartialEq, Eq, Hash, Clone)]
enum Callee {
    Free(String),
    /// `self.f()`, `this.f()`, `Self::f()`, or `r.f()` on a Go receiver.
    Method(String),
}

struct UnitInfo {
    simple: String,
    class: String,
    receiver: Option<String>,
    calls: Vec<Callee>,
}

struct Walker<'s> {
    lang: Lang,
    info: &'static LangInfo,
    src: &'s [u8],
    frames: Vec<Frame>,
    functions: Vec<Function>,
    units: Vec<UnitInfo>,
    containers: Vec<Container>,
}

impl<'s> Walker<'s> {
    fn new(lang: Lang, info: &'static LangInfo, src: &'s [u8]) -> Self {
        Walker {
            lang,
            info,
            src,
            frames: vec![Frame::default()],
            functions: vec![],
            units: vec![],
            containers: vec![Container {
                name: String::new(),
                class: String::new(),
            }],
        }
    }

    fn run(mut self, tree: &Tree) -> FileMetrics {
        let mut cursor = tree.walk();
        let mut stack: Vec<Level> = vec![Level {
            node: tree.root_node(),
            rule: Rule::None,
            nest: 0,
            in_seq: false,
            named_seen: 0,
            container: 0,
            opened_frame: false,
        }];
        let mut descend = true;
        loop {
            let moved = if descend {
                cursor.goto_first_child()
            } else {
                cursor.goto_next_sibling()
            };
            if moved {
                let field = cursor.field_name();
                let level = self.enter(&mut stack, cursor.node(), field);
                stack.push(level);
                descend = true;
                continue;
            }
            if !descend && !cursor.goto_parent() {
                break;
            }
            // Either a leaf (failed to descend) or the last sibling (now back on
            // the parent): the top of the stack is finished.
            let done = stack.pop().expect("stack mirrors the cursor");
            if done.opened_frame {
                self.close_frame();
            }
            if stack.is_empty() {
                break;
            }
            descend = false;
        }

        let add = self.recursion();
        for (f, a) in self.functions.iter_mut().zip(&add) {
            f.cognitive += a;
        }
        let file = &self.frames[0];
        let top_level_recursion: u64 = self
            .functions
            .iter()
            .zip(&add)
            .filter(|(f, _)| f.parent.is_none())
            .map(|(_, a)| a)
            .sum();
        FileMetrics {
            loc: 0,
            cyclomatic: file.decisions + self.functions.iter().map(|f| f.cyclomatic).sum::<u64>(),
            cognitive: file.cog + file.child_cog + top_level_recursion,
            parse_error: tree.root_node().has_error(),
            functions: self.functions,
        }
    }

    fn enter<'t>(
        &mut self,
        stack: &mut [Level<'t>],
        node: Node<'t>,
        field: Option<&str>,
    ) -> Level<'t> {
        let rule = self.info.rule(&node);
        let parent = stack.last_mut().expect("root is always on the stack");
        let named_index = parent.named_seen;
        if node.is_named() && !node.is_extra() {
            parent.named_seen += 1;
        }
        let parent = *parent;

        let (nest, else_if) = self.child_nesting(&parent, &node, rule, field, named_index);
        let logical = |r: Rule, n: &Node| match r {
            Rule::LetChain => true,
            Rule::Binary => matches!(logical_op(n), Some(Op::And | Op::Or)),
            _ => false,
        };
        let in_seq = match parent.rule {
            Rule::Paren => parent.in_seq,
            r => logical(r, &parent.node),
        } && matches!(rule, Rule::Paren | Rule::Binary | Rule::LetChain);

        let mut level = Level {
            node,
            rule,
            nest,
            in_seq,
            named_seen: 0,
            container: parent.container,
            opened_frame: false,
        };

        match rule {
            Rule::None | Rule::Paren => {}
            Rule::MatchPattern => {
                if node.child_by_field_name("condition").is_some() {
                    self.decision();
                }
            }
            Rule::If => {
                self.decision();
                if else_if {
                    self.fundamental(1);
                } else {
                    self.structural(nest);
                }
            }
            Rule::Elif => {
                self.decision();
                self.fundamental(1);
            }
            Rule::Else => {
                if !self.is_else_if_clause(&node) {
                    self.fundamental(1);
                }
            }
            Rule::Loop | Rule::Catch | Rule::Ternary => {
                self.decision();
                self.structural(nest);
            }
            Rule::Switch => self.structural(nest),
            Rule::Case => {
                if !self.is_default_case(&node) {
                    self.decision();
                }
            }
            Rule::IfClause | Rule::CompFor | Rule::Question => self.decision(),
            Rule::Binary | Rule::LetChain => {
                if rule == Rule::LetChain {
                    let mut c = node.walk();
                    let ands = node.children(&mut c).filter(|n| n.kind() == "&&").count();
                    self.top().decisions += ands as u64;
                } else if logical_op(&node).is_some() {
                    self.decision();
                }
                if logical(rule, &node) && !in_seq {
                    let runs = self.operator_runs(node);
                    self.fundamental(runs);
                }
            }
            Rule::LogicalAssign => {
                let op = node.child_by_field_name("operator");
                if op.is_some_and(|o| matches!(o.kind(), "&&=" | "||=" | "??=")) {
                    self.decision();
                }
            }
            Rule::LetDeclaration => {
                if node.child_by_field_name("alternative").is_some() {
                    self.decision();
                    self.structural(nest);
                }
            }
            Rule::Jump => {
                let mut c = node.walk();
                let labelled = node
                    .named_children(&mut c)
                    .any(|n| matches!(n.kind(), "label" | "label_name" | "statement_identifier"));
                if labelled {
                    self.fundamental(1);
                }
            }
            Rule::Goto => self.fundamental(1),
            Rule::PreprocIf => {
                if self.frames.len() > 1 {
                    self.structural(nest);
                }
            }
            Rule::PreprocElse => {
                if self.frames.len() > 1 {
                    self.fundamental(1);
                }
            }
            Rule::Container => {
                level.container = self.open_container(&node, parent.container);
            }
            Rule::Call => self.record_call(&node),
            Rule::Func | Rule::Closure => {
                if has_body(&node) {
                    level.opened_frame = true;
                    level.nest = if self.frames.len() > 1 {
                        nest + 1
                    } else {
                        nest
                    };
                    level.container = self.open_function(stack, &level, parent.container);
                }
            }
        }

        // Go has no else node: `alternative` is the block or the next `if`.
        if self.lang == Lang::Go
            && parent.rule == Rule::If
            && field == Some("alternative")
            && rule != Rule::If
        {
            self.fundamental(1);
        }
        level
    }

    /// Nesting level for a child, and whether it is the `if` of an `else if`.
    fn child_nesting(
        &self,
        parent: &Level,
        child: &Node,
        rule: Rule,
        field: Option<&str>,
        named_index: u32,
    ) -> (u64, bool) {
        let n = parent.nest;
        // `n` for these three is already the level of the bodies they hold.
        let is_clause = matches!(rule, Rule::Else | Rule::Elif | Rule::PreprocElse);
        match parent.rule {
            Rule::Elif if field == Some("condition") => (n.saturating_sub(1), false),
            Rule::Else if rule == Rule::If => (n.saturating_sub(1), true),
            Rule::Elif | Rule::Else | Rule::PreprocElse => (n, false),
            _ if is_clause => {
                let file_level_preproc = parent.rule == Rule::PreprocIf && self.frames.len() == 1;
                (if file_level_preproc { n } else { n + 1 }, false)
            }
            Rule::If if field == Some("alternative") && rule == Rule::If => (n, true),
            Rule::If if matches!(field, Some("consequence" | "alternative")) => (n + 1, false),
            Rule::Loop if field == Some("body") => (n + 1, false),
            Rule::Switch
                if !matches!(
                    field,
                    Some("value" | "condition" | "subject" | "alias" | "initializer")
                ) =>
            {
                (n + 1, false)
            }
            Rule::Catch => (n + 1, false),
            Rule::Ternary => {
                let is_condition = field == Some("condition")
                    || (self.lang == Lang::Python && child.is_named() && named_index == 1);
                (if is_condition { n } else { n + 1 }, false)
            }
            Rule::LetDeclaration if field == Some("alternative") => (n + 1, false),
            Rule::PreprocIf
                if self.frames.len() > 1 && !matches!(field, Some("condition" | "name")) =>
            {
                (n + 1, false)
            }
            _ => (n, false),
        }
    }

    fn top(&mut self) -> &mut Frame {
        self.frames.last_mut().expect("the file frame stays open")
    }

    fn decision(&mut self) {
        self.top().decisions += 1;
    }

    fn fundamental(&mut self, by: u64) {
        self.top().cog += by;
    }

    fn structural(&mut self, nest: u64) {
        let f = self.top();
        // Syntax errors can put a clause outside its `if`, hence the saturation.
        f.cog += 1 + nest.saturating_sub(f.base);
        f.structural += 1;
    }

    /// `else { if ... }` with braces is an `else` holding an `if`; `else if` is not.
    fn is_else_if_clause(&self, else_clause: &Node) -> bool {
        let mut c = else_clause.walk();
        else_clause
            .named_children(&mut c)
            .find(|n| !n.is_extra())
            .is_some_and(|n| self.info.rule(&n) == Rule::If)
    }

    fn is_default_case(&self, case: &Node) -> bool {
        match self.lang {
            Lang::C | Lang::Cpp => case.child(0).is_some_and(|t| t.kind() == "default"),
            Lang::Rust => case.child_by_field_name("pattern").is_some_and(|p| {
                p.child_by_field_name("condition").is_none() && self.text(&p) == "_"
            }),
            Lang::Python => {
                if case.child_by_field_name("guard").is_some() {
                    return false;
                }
                let mut c = case.walk();
                let mut patterns = case
                    .named_children(&mut c)
                    .filter(|n| n.kind() == "case_pattern");
                let first = patterns.next();
                // A bare name always matches: it is a capture, not a comparison.
                patterns.next().is_none()
                    && first.is_some_and(|p| {
                        let t = self.text(&p);
                        !t.is_empty()
                            && !matches!(&*t, "None" | "True" | "False")
                            && !t.starts_with(|c: char| c.is_ascii_digit())
                            && t.chars().all(|c| c == '_' || c.is_alphanumeric())
                    })
            }
            _ => false,
        }
    }

    /// Number of runs of like operators, reading left to right and looking through
    /// parentheses: `a && b || c || d` is 2.
    fn operator_runs(&self, root: Node) -> u64 {
        let mut runs = 0;
        let mut last = None;
        let mut stack = vec![root];
        while let Some(n) = stack.pop() {
            if !n.is_named() {
                let op = Op::parse(n.kind());
                if op.is_some() && op != last {
                    runs += 1;
                    last = op;
                }
                continue;
            }
            let transparent = match self.info.rule(&n) {
                Rule::Paren | Rule::LetChain => true,
                Rule::Binary => matches!(logical_op(&n), Some(Op::And | Op::Or)),
                _ => false,
            };
            if transparent {
                let at = stack.len();
                let mut c = n.walk();
                stack.extend(n.children(&mut c));
                stack[at..].reverse();
            }
        }
        runs
    }

    fn text(&self, node: &Node) -> String {
        clip(&String::from_utf8_lossy(
            &self.src[node.start_byte()..node.end_byte().min(node.start_byte() + 4 * MAX_NAME)],
        ))
    }

    fn field_text(&self, node: &Node, field: &str) -> Option<String> {
        node.child_by_field_name(field).map(|n| self.text(&n))
    }

    fn qualify(&self, container: usize, name: &str) -> String {
        let outer = &self.containers[container].name;
        if outer.is_empty() {
            name.to_string()
        } else if outer.len() + name.len() > MAX_NAME {
            // Keep the innermost name, which is the useful part.
            clip(&format!("...{}{name}", self.lang.separator()))
        } else {
            format!("{outer}{}{name}", self.lang.separator())
        }
    }

    fn open_container(&mut self, node: &Node, outer: usize) -> usize {
        let name = match node.kind() {
            "impl_item" => node.child_by_field_name("type").map(|t| self.base_type(t)),
            _ => self.field_text(node, "name"),
        };
        let Some(name) = name else { return outer };
        let full = self.qualify(outer, &name);
        let is_class = !matches!(
            node.kind(),
            "mod_item" | "namespace_definition" | "internal_module"
        );
        self.containers.push(Container {
            class: if is_class {
                full.clone()
            } else {
                String::new()
            },
            name: full,
        });
        self.containers.len() - 1
    }

    /// `&mut a::Foo<T>` becomes `Foo`.
    fn base_type(&self, mut node: Node) -> String {
        for _ in 0..16 {
            let next = match node.kind() {
                "generic_type" | "pointer_type" | "reference_type" => node
                    .child_by_field_name("type")
                    .or_else(|| node.named_child(0)),
                "scoped_type_identifier" => node.child_by_field_name("name"),
                _ => None,
            };
            match next {
                Some(n) => node = n,
                None => break,
            }
        }
        self.text(&node)
    }

    fn open_function(&mut self, stack: &[Level], level: &Level, outer: usize) -> usize {
        let node = level.node;
        let enclosing = self.top().nearest;
        let bound = self.bound_name(stack, &node);
        // A named function always gets a row. A closure gets one if nothing encloses
        // it, or, in JavaScript, if it is bound to a name.
        let reported = level.rule == Rule::Func
            || enclosing.is_none()
            || (self.lang.is_js() && bound.is_some());
        let mut frame = Frame {
            nearest: enclosing,
            base: level.nest,
            wrapper: self.lang == Lang::Python && self.is_python_wrapper(&node),
            ..Frame::default()
        };
        let mut container = outer;
        if reported {
            let mut simple = match level.rule {
                Rule::Func => self.declared_name(&node),
                _ => bound,
            }
            .unwrap_or_else(|| "<anonymous>".into());
            let mut class = self.containers[outer].class.clone();
            let mut receiver = None;
            let name = if let Some((var, ty)) = self.go_receiver(&node) {
                receiver = var;
                class = ty.clone();
                format!("{ty}.{simple}")
            } else {
                self.qualify(outer, &simple)
            };
            if self.lang == Lang::Cpp
                && let Some((scope, last)) = simple.clone().rsplit_once("::")
            {
                class = self.qualify(outer, scope);
                simple = last.to_string();
            }
            frame.unit = Some(self.functions.len());
            frame.nearest = frame.unit;
            self.containers.push(Container {
                name: name.clone(),
                class: class.clone(),
            });
            container = self.containers.len() - 1;
            self.functions.push(Function {
                name,
                start_line: node.start_position().row + 1,
                end_line: node.end_position().row + 1,
                cyclomatic: 1,
                cognitive: 0,
                parse_error: node.has_error(),
                bytes: (node.start_byte(), node.end_byte()),
                parent: enclosing,
            });
            self.units.push(UnitInfo {
                simple,
                class,
                receiver,
                calls: vec![],
            });
        }
        self.frames.push(frame);
        container
    }

    fn close_frame(&mut self) {
        let f = self.frames.pop().expect("frame was opened");
        let outermost = self.frames.len() == 1;
        // Paper, appendix A: a purely declarative outer function in JavaScript, and
        // a Python decorator, do not add a nesting level to what they contain.
        let exempt = f.wrapper || (self.lang.is_js() && outermost && f.structural == 0);
        let cog = f.cog + f.child_cog + if exempt { 0 } else { f.child_structural };
        let structural = f.structural + f.child_structural;

        let unit = f.unit;
        if let Some(u) = unit {
            self.functions[u].cyclomatic += f.decisions;
            self.functions[u].cognitive = cog;
        }
        let parent = self.top();
        if unit.is_none() {
            parent.decisions += f.decisions;
        }
        if outermost {
            parent.child_cog += cog;
        } else {
            // One of the levels between the two bodies belongs to `parent` being a
            // function; it is held back until we know whether `parent` is exempt.
            let control_levels = f.base.saturating_sub(parent.base + 1);
            parent.child_cog += cog + structural * control_levels;
            parent.child_structural += structural;
        }
    }

    /// Paper, appendix A: the body holds only one nested function and a return.
    fn is_python_wrapper(&self, node: &Node) -> bool {
        let Some(body) = node.child_by_field_name("body") else {
            return false;
        };
        let mut functions = 0;
        let mut c = body.walk();
        for n in body.named_children(&mut c).filter(|n| !n.is_extra()) {
            match n.kind() {
                "function_definition" => functions += 1,
                "decorated_definition"
                    if n.child_by_field_name("definition")
                        .is_some_and(|d| d.kind() == "function_definition") =>
                {
                    functions += 1
                }
                "return_statement" => {}
                _ => return false,
            }
        }
        functions == 1
    }

    fn declared_name(&self, node: &Node) -> Option<String> {
        if !matches!(self.lang, Lang::C | Lang::Cpp) {
            return self.field_text(node, "name");
        }
        // C declarators nest: `int *(*f(int a))(void)`. Follow them to the name.
        let mut d = node.child_by_field_name("declarator")?;
        for _ in 0..64 {
            match d.kind() {
                "identifier"
                | "field_identifier"
                | "qualified_identifier"
                | "destructor_name"
                | "operator_name"
                | "operator_cast"
                | "template_function" => break,
                _ => {}
            }
            d = match d.child_by_field_name("declarator") {
                Some(next) => next,
                // reference_declarator and parenthesized_declarator have no field.
                None => {
                    let mut c = d.walk();
                    d.named_children(&mut c).find(|n| {
                        n.kind().ends_with("declarator") || n.kind().ends_with("identifier")
                    })?
                }
            };
        }
        Some(self.text(&d))
    }

    /// Receiver variable and type of a Go method.
    fn go_receiver(&self, node: &Node) -> Option<(Option<String>, String)> {
        if node.kind() != "method_declaration" {
            return None;
        }
        let param = node.child_by_field_name("receiver")?.named_child(0)?;
        let ty = self.base_type(param.child_by_field_name("type")?);
        Some((self.field_text(&param, "name"), ty))
    }

    /// The name a function expression is assigned to, if its syntax says so.
    fn bound_name(&self, stack: &[Level], node: &Node) -> Option<String> {
        if let Some(own) = self.field_text(node, "name") {
            return Some(own);
        }
        let outer = stack
            .iter()
            .rev()
            .take(2)
            .take_while(|l| !matches!(l.rule, Rule::Func | Rule::Closure));
        outer.into_iter().find_map(|l| {
            let field = match l.node.kind() {
                "variable_declarator" | "var_spec" | "public_field_definition" => "name",
                "pair" => "key",
                "field_definition" => "property",
                "assignment_expression" | "assignment" => "left",
                "init_declarator" => "declarator",
                _ => return None,
            };
            let name = self.field_text(&l.node, field)?;
            let name = name.trim_matches(['"', '\'']);
            (!name.is_empty()).then(|| name.to_string())
        })
    }

    fn record_call(&mut self, call: &Node) {
        let Some(unit) = self.top().nearest else {
            return;
        };
        let Some(f) = call.child_by_field_name("function") else {
            return;
        };
        let (object, name) = match f.kind() {
            "identifier" => {
                let name = self.text(&f);
                self.units[unit].calls.push(Callee::Free(name));
                return;
            }
            "attribute" => ("object", "attribute"),
            "member_expression" => ("object", "property"),
            "field_expression" if self.lang == Lang::Rust => ("value", "field"),
            "field_expression" => ("argument", "field"),
            "scoped_identifier" => ("path", "name"),
            "selector_expression" => ("operand", "field"),
            _ => return,
        };
        let (Some(object), Some(name)) = (self.field_text(&f, object), self.field_text(&f, name))
        else {
            return;
        };
        let info = &mut self.units[unit];
        let on_self = match self.lang {
            Lang::Python => matches!(&*object, "self" | "cls"),
            Lang::Rust => matches!(&*object, "self" | "Self"),
            Lang::Go => info.receiver.as_deref() == Some(&*object),
            _ => object == "this",
        };
        if on_self {
            info.calls.push(Callee::Method(name));
        }
    }

    /// +1 for each function on a call cycle, plus what its nested functions got.
    ///
    /// Only calls that syntax can resolve inside the file are followed, and only
    /// when exactly one function has that name.
    fn recursion(&self) -> Vec<u64> {
        let n = self.units.len();
        let mut free: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut methods: HashMap<(&str, &str), Vec<usize>> = HashMap::new();
        for (i, u) in self.units.iter().enumerate() {
            if u.class.is_empty() {
                free.entry(&u.simple).or_default().push(i);
            } else {
                methods.entry((&u.class, &u.simple)).or_default().push(i);
            }
        }
        let unique = |v: Option<&Vec<usize>>| match v.map(Vec::as_slice) {
            Some([one]) => Some(*one),
            _ => None,
        };
        let edges: Vec<Vec<usize>> = self
            .units
            .iter()
            .map(|u| {
                let mut out: Vec<usize> = u
                    .calls
                    .iter()
                    .filter_map(|c| match c {
                        Callee::Method(m) => unique(methods.get(&(&*u.class, &**m))),
                        Callee::Free(f) => {
                            // In C++ an unqualified name looks in the class first.
                            let own = (self.lang == Lang::Cpp && !u.class.is_empty())
                                .then(|| methods.get(&(&*u.class, &**f)))
                                .flatten();
                            unique(own.or_else(|| free.get(&**f)))
                        }
                    })
                    .collect();
                out.sort_unstable();
                out.dedup();
                out
            })
            .collect();

        let mut add: Vec<u64> = on_cycle(&edges).into_iter().map(u64::from).collect();
        // Parents come before children, so one reverse pass rolls everything up.
        for i in (0..n).rev() {
            if let Some(p) = self.functions[i].parent {
                add[p] += add[i];
            }
        }
        add
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Op {
    And,
    Or,
    Coalesce,
}

impl Op {
    fn parse(token: &str) -> Option<Op> {
        Some(match token {
            "&&" | "and" => Op::And,
            "||" | "or" => Op::Or,
            "??" => Op::Coalesce,
            _ => return None,
        })
    }
}

fn logical_op(binary: &Node) -> Option<Op> {
    Op::parse(binary.child_by_field_name("operator")?.kind())
}

/// `S() = default;` and `f() = 0;` parse as definitions but have nothing to count.
fn has_body(node: &Node) -> bool {
    let mut c = node.walk();
    !node.children(&mut c).any(|n| {
        matches!(
            n.kind(),
            "default_method_clause" | "delete_method_clause" | "pure_virtual_clause"
        )
    })
}

/// Collapse whitespace and cut to `MAX_NAME` bytes on a character boundary.
fn clip(s: &str) -> String {
    let mut out = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if out.len() > MAX_NAME {
        let mut end = MAX_NAME;
        while !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
    }
    out
}

/// Which vertices lie on a directed cycle: Tarjan's algorithm with an explicit stack.
fn on_cycle(edges: &[Vec<usize>]) -> Vec<bool> {
    const NEW: usize = usize::MAX;
    let n = edges.len();
    let (mut index, mut low) = (vec![NEW; n], vec![0; n]);
    let mut on_stack = vec![false; n];
    let mut result = vec![false; n];
    let (mut scc, mut work) = (vec![], vec![]);
    let mut next = 0;
    for root in 0..n {
        if index[root] != NEW {
            continue;
        }
        work.push((root, 0));
        while let Some(&mut (v, ref mut i)) = work.last_mut() {
            if *i == 0 {
                index[v] = next;
                low[v] = next;
                next += 1;
                scc.push(v);
                on_stack[v] = true;
            }
            if let Some(&w) = edges[v].get(*i) {
                *i += 1;
                if w == v {
                    result[v] = true;
                }
                if index[w] == NEW {
                    work.push((w, 0));
                } else if on_stack[w] {
                    low[v] = low[v].min(index[w]);
                }
                continue;
            }
            work.pop();
            if let Some(&(p, _)) = work.last() {
                low[p] = low[p].min(low[v]);
            }
            if low[v] == index[v] {
                let at = scc
                    .iter()
                    .rposition(|&x| x == v)
                    .expect("v is on the stack");
                let members = scc.split_off(at);
                for &m in &members {
                    on_stack[m] = false;
                    result[m] |= members.len() > 1;
                }
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::on_cycle;

    #[test]
    fn cycles() {
        // 0 -> 1 -> 2 -> 1, 3 -> 3, 4 -> 0
        let e = vec![vec![1], vec![2], vec![1], vec![3], vec![0]];
        assert_eq!(on_cycle(&e), [false, true, true, true, false]);
        // A long chain must not recurse.
        let long: Vec<Vec<usize>> = (0..200_000).map(|i| vec![(i + 1) % 200_000]).collect();
        assert!(on_cycle(&long).iter().all(|&b| b));
    }
}
