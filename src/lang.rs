//! Languages, and the table that maps each grammar's node kinds to a counting rule.
//!
//! The tables are the only per-language knowledge the walker needs, apart from a
//! few structural quirks handled in `metrics.rs`. `docs/COUNTING_RULES.md` states
//! the same rules in prose.

use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    Python,
    Rust,
    JavaScript,
    TypeScript,
    Tsx,
    Go,
    C,
    Cpp,
}

/// What a syntax node contributes. See `metrics::Walker::enter`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    None,
    If,
    /// Python `elif`.
    Elif,
    Else,
    Loop,
    /// `switch`, `match`, `select`.
    Switch,
    /// One arm. Whether it is a default arm is decided in the walker.
    Case,
    /// `match_pattern` in Rust: carries the arm guard.
    MatchPattern,
    /// Python `if` inside a comprehension, or a `case` guard.
    IfClause,
    /// Python `for` inside a comprehension.
    CompFor,
    Catch,
    Ternary,
    /// Any binary expression. Only the logical operators count.
    Binary,
    /// Rust `if let A = b && c`.
    LetChain,
    /// `a ||= b` and friends.
    LogicalAssign,
    LetDeclaration,
    /// Rust `?`.
    Question,
    /// `break` or `continue`, which count only when labelled.
    Jump,
    Goto,
    Paren,
    PreprocIf,
    PreprocElse,
    /// A function with declaration syntax.
    Func,
    /// A lambda, closure, arrow function or function expression.
    Closure,
    /// A class, impl block, module or namespace: only used to build names.
    Container,
    Call,
}

pub struct LangInfo {
    pub language: tree_sitter::Language,
    /// Indexed by node kind id.
    rules: Vec<Rule>,
}

impl LangInfo {
    pub fn rule(&self, node: &tree_sitter::Node) -> Rule {
        // Error nodes use id 65535, which is outside the table.
        self.rules
            .get(node.kind_id() as usize)
            .copied()
            .unwrap_or(Rule::None)
    }
}

impl Lang {
    pub const ALL: [Lang; 8] = [
        Lang::Python,
        Lang::Rust,
        Lang::JavaScript,
        Lang::TypeScript,
        Lang::Tsx,
        Lang::Go,
        Lang::C,
        Lang::Cpp,
    ];

    /// Pick a language from the file extension. `.h` is ambiguous: the content
    /// decides (see `header_is_cpp`).
    pub fn detect(path: &[u8], source: &[u8]) -> Option<Lang> {
        let lang = Self::from_extension(path)?;
        if lang == Lang::C && path.ends_with(b".h") && header_is_cpp(source) {
            return Some(Lang::Cpp);
        }
        Some(lang)
    }

    pub fn from_extension(path: &[u8]) -> Option<Lang> {
        let name = path.rsplit(|&b| b == b'/').next()?;
        let dot = name.iter().rposition(|&b| b == b'.')?;
        Some(match &name[dot + 1..] {
            b"py" | b"pyi" => Lang::Python,
            b"rs" => Lang::Rust,
            b"js" | b"jsx" | b"mjs" | b"cjs" => Lang::JavaScript,
            b"ts" | b"mts" | b"cts" => Lang::TypeScript,
            b"tsx" => Lang::Tsx,
            b"go" => Lang::Go,
            b"c" | b"h" => Lang::C,
            b"cc" | b"cpp" | b"cxx" | b"c++" | b"hh" | b"hpp" | b"hxx" | b"h++" | b"ipp" => {
                Lang::Cpp
            }
            _ => return None,
        })
    }

    pub fn is_js(self) -> bool {
        matches!(self, Lang::JavaScript | Lang::TypeScript | Lang::Tsx)
    }

    /// Separator used in qualified function names.
    pub fn separator(self) -> &'static str {
        match self {
            Lang::Rust | Lang::C | Lang::Cpp => "::",
            _ => ".",
        }
    }

    pub fn info(self) -> &'static LangInfo {
        static INFO: [OnceLock<LangInfo>; 8] = [const { OnceLock::new() }; 8];
        INFO[self as usize].get_or_init(|| {
            let language: tree_sitter::Language = match self {
                Lang::Python => tree_sitter_python::LANGUAGE.into(),
                Lang::Rust => tree_sitter_rust::LANGUAGE.into(),
                Lang::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
                Lang::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
                Lang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
                Lang::Go => tree_sitter_go::LANGUAGE.into(),
                Lang::C => tree_sitter_c::LANGUAGE.into(),
                Lang::Cpp => tree_sitter_cpp::LANGUAGE.into(),
            };
            let table = self.table();
            let rules = (0..language.node_kind_count() as u16)
                .map(|id| {
                    let kind = language.node_kind_for_id(id).unwrap_or("");
                    // Anonymous tokens share names with nodes ("if", "lambda").
                    if !language.node_kind_is_named(id) {
                        return Rule::None;
                    }
                    table
                        .iter()
                        .find(|(k, _)| *k == kind)
                        .map_or(Rule::None, |(_, r)| *r)
                })
                .collect();
            LangInfo { language, rules }
        })
    }

    pub fn table(self) -> &'static [(&'static str, Rule)] {
        use Rule::*;
        match self {
            Lang::Python => &[
                ("if_statement", If),
                ("elif_clause", Elif),
                ("else_clause", Else),
                ("for_statement", Loop),
                ("while_statement", Loop),
                ("match_statement", Switch),
                ("case_clause", Case),
                ("if_clause", IfClause),
                ("for_in_clause", CompFor),
                ("except_clause", Catch),
                ("conditional_expression", Ternary),
                ("boolean_operator", Binary),
                ("parenthesized_expression", Paren),
                ("function_definition", Func),
                ("lambda", Closure),
                ("class_definition", Container),
                ("call", Call),
            ],
            Lang::Rust => &[
                ("if_expression", If),
                ("else_clause", Else),
                ("for_expression", Loop),
                ("while_expression", Loop),
                ("loop_expression", Loop),
                ("match_expression", Switch),
                ("match_arm", Case),
                ("match_pattern", MatchPattern),
                ("binary_expression", Binary),
                ("let_chain", LetChain),
                ("let_declaration", LetDeclaration),
                ("try_expression", Question),
                ("break_expression", Jump),
                ("continue_expression", Jump),
                ("parenthesized_expression", Paren),
                ("function_item", Func),
                ("closure_expression", Closure),
                ("impl_item", Container),
                ("trait_item", Container),
                ("mod_item", Container),
                ("call_expression", Call),
            ],
            Lang::JavaScript | Lang::TypeScript | Lang::Tsx => &[
                ("if_statement", If),
                ("else_clause", Else),
                ("for_statement", Loop),
                ("for_in_statement", Loop),
                ("while_statement", Loop),
                ("do_statement", Loop),
                ("switch_statement", Switch),
                ("switch_case", Case),
                ("catch_clause", Catch),
                ("ternary_expression", Ternary),
                ("binary_expression", Binary),
                ("augmented_assignment_expression", LogicalAssign),
                ("break_statement", Jump),
                ("continue_statement", Jump),
                ("parenthesized_expression", Paren),
                ("function_declaration", Func),
                ("generator_function_declaration", Func),
                ("method_definition", Func),
                ("function_expression", Closure),
                ("generator_function", Closure),
                ("arrow_function", Closure),
                ("class_declaration", Container),
                ("abstract_class_declaration", Container),
                ("class", Container),
                ("internal_module", Container),
                ("call_expression", Call),
            ],
            Lang::Go => &[
                ("if_statement", If),
                ("for_statement", Loop),
                ("expression_switch_statement", Switch),
                ("type_switch_statement", Switch),
                ("select_statement", Switch),
                ("expression_case", Case),
                ("type_case", Case),
                ("communication_case", Case),
                ("binary_expression", Binary),
                ("break_statement", Jump),
                ("continue_statement", Jump),
                ("goto_statement", Goto),
                ("parenthesized_expression", Paren),
                ("function_declaration", Func),
                ("method_declaration", Func),
                ("func_literal", Closure),
                ("call_expression", Call),
            ],
            Lang::C | Lang::Cpp => &[
                ("if_statement", If),
                ("else_clause", Else),
                ("for_statement", Loop),
                ("for_range_loop", Loop),
                ("while_statement", Loop),
                ("do_statement", Loop),
                ("switch_statement", Switch),
                ("case_statement", Case),
                ("catch_clause", Catch),
                ("conditional_expression", Ternary),
                ("binary_expression", Binary),
                ("goto_statement", Goto),
                ("parenthesized_expression", Paren),
                ("preproc_if", PreprocIf),
                ("preproc_ifdef", PreprocIf),
                ("preproc_elif", PreprocElse),
                ("preproc_elifdef", PreprocElse),
                ("preproc_else", PreprocElse),
                ("function_definition", Func),
                ("lambda_expression", Closure),
                ("class_specifier", Container),
                ("struct_specifier", Container),
                ("union_specifier", Container),
                ("namespace_definition", Container),
                ("call_expression", Call),
            ],
        }
    }
}

/// A header is treated as C++ if some line starts with a construct C does not have.
fn header_is_cpp(source: &[u8]) -> bool {
    const MARKS: [&[u8]; 8] = [
        b"class ",
        b"namespace ",
        b"template ",
        b"template<",
        b"public:",
        b"private:",
        b"protected:",
        b"using ",
    ];
    source.split(|&b| b == b'\n').any(|line| {
        let line = line.trim_ascii_start();
        MARKS.iter().any(|m| line.starts_with(m))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A grammar upgrade that renames a node would silently stop a rule firing.
    #[test]
    fn every_table_entry_names_a_real_node() {
        for lang in Lang::ALL {
            let l = &lang.info().language;
            for (kind, _) in lang.table() {
                // The table is shared between C and C++, and between JavaScript
                // and TypeScript, so a few kinds exist in only one of the pair.
                let only_in_sibling = match lang {
                    Lang::C => [
                        "for_range_loop",
                        "catch_clause",
                        "lambda_expression",
                        "class_specifier",
                        "namespace_definition",
                    ]
                    .contains(kind),
                    Lang::JavaScript => {
                        ["abstract_class_declaration", "internal_module"].contains(kind)
                    }
                    _ => false,
                };
                assert_eq!(
                    l.id_for_node_kind(kind, true) == 0,
                    only_in_sibling,
                    "{lang:?} {kind}"
                );
            }
        }
    }

    #[test]
    fn detection() {
        assert_eq!(Lang::detect(b"a/b.py", b""), Some(Lang::Python));
        assert_eq!(Lang::detect(b"a.h", b"int f(void);"), Some(Lang::C));
        assert_eq!(Lang::detect(b"a.h", b"  namespace x {\n}"), Some(Lang::Cpp));
        assert_eq!(Lang::detect(b"dir.py/README", b""), None);
        assert_eq!(Lang::detect(b"\xff\xfe.rs", b""), Some(Lang::Rust));
    }
}
