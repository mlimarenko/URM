//! Parser-only static reads in the graph domain. Python Jinja remains the sole
//! evaluator; no Environment, compilation, rendering or constant evaluation.
use std::collections::BTreeSet;
use std::ops::Range;

use minijinja::machinery::{
    Token,
    ast::{CallArg, Expr, Stmt},
    parse, parse_expr, tokenize,
};
use minijinja::syntax::SyntaxConfig;

#[derive(Default)]
pub(super) struct StepReferences {
    pub(super) paths: BTreeSet<Vec<String>>,
    pub(super) native: bool,
    pub(super) direct: Option<Vec<String>>,
}

pub(super) fn step_references(text: &str, bare: bool) -> Result<StepReferences, &'static str> {
    let normalized = jinja_literals(text, bare)?;
    let mut references = StepReferences::default();
    if bare {
        let expr = parse_expr(&normalized.text).map_err(|_| "invalid expression syntax")?;
        collect_expr(&expr, &mut references.paths)?;
    } else {
        let tree = parse(&normalized.text, "<graph>", SyntaxConfig::default())
            .map_err(|_| "invalid expression syntax")?;
        collect_stmt(&tree, &mut references.paths)?;
        let native = text
            .trim()
            .strip_prefix("{{")
            .and_then(|s| s.strip_suffix("}}"))
            .filter(|s| !s.contains("{{") && !s.contains("}}"));
        references.native = native.is_some();
        if let Some(native) = native {
            // Match the worker's actual bare native payload, not template
            // whitespace-control interpretation of {{- ... -}}.
            let normalized = jinja_literals(native.trim(), true)?;
            let expr =
                parse_expr(&normalized.text).map_err(|_| "invalid native expression syntax")?;
            references.direct = static_path(&expr)?;
        }
    }
    Ok(references)
}

/// Only the release tokenizer identifies quoted tokens, including raw/comment
/// exclusion and escaped quote boundaries. The byte-for-byte source is retained
/// outside those tokens. A same-length shielding view prevents `MiniJinja`'s
/// incompatible unescaper from refusing Python-valid octal/Unicode literals;
/// it is never parsed, evaluated or used for token values.
struct LiteralSpan {
    original: Range<usize>,
    normalized: Range<usize>,
}

struct NormalizedSource {
    text: String,
    literals: Vec<LiteralSpan>,
}

impl NormalizedSource {
    fn original_offset(&self, offset: usize) -> Result<usize, &'static str> {
        let mut normalized_end = 0;
        let mut original_end = 0;
        for literal in &self.literals {
            if offset <= literal.normalized.start {
                return Ok(original_end + offset - normalized_end);
            }
            if offset < literal.normalized.end {
                return Err("unsafe reference span");
            }
            normalized_end = literal.normalized.end;
            original_end = literal.original.end;
        }
        Ok(original_end + offset - normalized_end)
    }
}

fn jinja_literals(source: &str, bare: bool) -> Result<NormalizedSource, &'static str> {
    let mut shield = source.as_bytes().to_vec();
    let mut index = 0;
    while index < shield.len() {
        if shield[index] == b'\\' {
            shield[index] = b'_';
            if let Some(next) = shield.get_mut(index + 1) {
                if matches!(*next, b'\\' | b'\'' | b'"') {
                    *next = b'_';
                }
                index += 1;
            }
        }
        index += 1;
    }
    let shield = String::from_utf8(shield).map_err(|_| "invalid expression encoding")?;
    let mut normalized = String::new();
    let mut literals = Vec::new();
    let mut previous = 0;
    for token in tokenize(&shield, bare, SyntaxConfig::default()) {
        let (token, span) = token.map_err(|_| "invalid expression syntax")?;
        if !matches!(token, Token::Str(_) | Token::String(_)) {
            continue;
        }
        let start = span.start_offset as usize;
        let end = span.end_offset as usize;
        let literal = source.get(start..end).ok_or("invalid string token span")?;
        let decoded = decode_jinja_literal(literal)?;
        normalized.push_str(&source[previous..start]);
        let normalized_start = normalized.len();
        normalized
            .push_str(&serde_json::to_string(&decoded).map_err(|_| "invalid string literal")?);
        literals.push(LiteralSpan {
            original: start..end,
            normalized: normalized_start..normalized.len(),
        });
        previous = end;
    }
    normalized.push_str(&source[previous..]);
    Ok(NormalizedSource { text: normalized, literals })
}

/// Source-preserving edits use AST first-access spans, never a reference regex.
pub(super) fn rename_step(
    text: &str,
    bare: bool,
    old: &str,
    next: &str,
) -> Result<String, &'static str> {
    // Apply the same static safety boundary, including native payload syntax.
    step_references(text, bare)?;
    if old == next {
        return Ok(text.to_owned());
    }
    let normalized = jinja_literals(text, bare)?;
    let mut spans = Vec::new();
    if bare {
        let expr = parse_expr(&normalized.text).map_err(|_| "invalid expression syntax")?;
        rename_expression_spans(&expr, old, &mut spans)?;
    } else {
        let tree = parse(&normalized.text, "<rename>", SyntaxConfig::default())
            .map_err(|_| "invalid expression syntax")?;
        rename_statement_spans(&tree, old, &mut spans)?;
    }
    let replacement =
        format!("steps[{}]", serde_json::to_string(next).map_err(|_| "invalid identifier")?);
    let mut edits = spans
        .into_iter()
        .map(|span| {
            Ok(normalized.original_offset(span.start)?..normalized.original_offset(span.end)?)
        })
        .collect::<Result<Vec<_>, &'static str>>()?;
    edits.sort_unstable_by_key(|span| span.start);
    if edits.windows(2).any(|pair| pair[0].end > pair[1].start) {
        return Err("overlapping reference spans");
    }
    let mut result = text.to_owned();
    for edit in edits.into_iter().rev() {
        if result.get(edit.clone()).is_none() {
            return Err("unsafe reference span");
        }
        result.replace_range(edit, &replacement);
    }
    step_references(&result, bare)?;
    Ok(result)
}

fn rename_expression_spans(
    expr: &Expr<'_>,
    old: &str,
    spans: &mut Vec<Range<usize>>,
) -> Result<(), &'static str> {
    let access = match expr {
        Expr::GetAttr(node) if matches!(&node.expr, Expr::Var(var) if var.id == "steps") => {
            Some(node.span())
        }
        Expr::GetItem(node) if matches!(&node.expr, Expr::Var(var) if var.id == "steps") => {
            Some(node.span())
        }
        _ => None,
    };
    if let Some(span) = access {
        if static_path(expr)?.is_some_and(|path| path == [old]) {
            spans.push(span.start_offset as usize..span.end_offset as usize);
        }
        return Ok(());
    }
    for child in expression_children(expr) {
        rename_expression_spans(child, old, spans)?;
    }
    Ok(())
}

fn rename_statement_spans(
    stmt: &Stmt<'_>,
    old: &str,
    spans: &mut Vec<Range<usize>>,
) -> Result<(), &'static str> {
    let (expressions, children) = statement_children(stmt);
    for expr in expressions {
        rename_expression_spans(expr, old, spans)?;
    }
    for child in children {
        rename_statement_spans(child, old, spans)?;
    }
    Ok(())
}

/// Jinja's lexer normalizes newlines, ASCII/backslashreplace-encodes the
/// contents, then applies Python unicode-escape. This decoder implements that
/// string-token contract only; grammar and token boundaries stay in `MiniJinja`.
fn decode_jinja_literal(literal: &str) -> Result<String, &'static str> {
    let quote = literal.as_bytes().first().copied().ok_or("invalid string literal")?;
    if !matches!(quote, b'\'' | b'"')
        || literal.as_bytes().last() != Some(&quote)
        || literal.len() < 2
    {
        return Err("invalid string literal");
    }
    let content = literal[1..literal.len() - 1].replace("\r\n", "\n").replace('\r', "\n");
    decode_unicode_escape(&ascii_backslashreplace(&content)?)
}

fn ascii_backslashreplace(content: &str) -> Result<String, &'static str> {
    let mut ascii = String::new();
    for ch in content.chars() {
        if ch.is_ascii() {
            ascii.push(ch);
        } else {
            use std::fmt::Write as _;
            let code = u32::from(ch);
            let result = match code {
                0..=0xff => write!(ascii, "\\x{code:02x}"),
                0x100..=0xffff => write!(ascii, "\\u{code:04x}"),
                _ => write!(ascii, "\\U{code:08x}"),
            };
            result.map_err(|_| "invalid string literal")?;
        }
    }
    Ok(ascii)
}

fn decode_unicode_escape(ascii: &str) -> Result<String, &'static str> {
    let mut chars = ascii.chars().peekable();
    let mut decoded = String::new();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            decoded.push(ch);
            continue;
        }
        let escape = chars.next().ok_or("trailing string escape")?;
        match escape {
            '\\' | '\'' | '"' => decoded.push(escape),
            '\n' => {}
            'a' => decoded.push('\u{7}'),
            'b' => decoded.push('\u{8}'),
            'f' => decoded.push('\u{c}'),
            'n' => decoded.push('\n'),
            'r' => decoded.push('\r'),
            't' => decoded.push('\t'),
            'v' => decoded.push('\u{b}'),
            'x' | 'u' | 'U' => {
                decoded.push(decode_hex_escape(&mut chars, escape)?);
            }
            '0'..='7' => {
                let mut code = u32::from(escape) - u32::from('0');
                for _ in 0..2 {
                    if let Some(digit) = chars.peek().and_then(|ch| ch.to_digit(8)) {
                        code = code * 8 + digit;
                        chars.next();
                    } else {
                        break;
                    }
                }
                decoded.push(char::from_u32(code).ok_or("invalid octal escape")?);
            }
            'N' => {
                decoded.push(decode_name_escape(&mut chars)?);
            }
            _ => {
                decoded.push('\\');
                decoded.push(escape);
            }
        }
    }
    Ok(decoded)
}

fn decode_hex_escape(
    chars: &mut impl Iterator<Item = char>,
    escape: char,
) -> Result<char, &'static str> {
    let count = match escape {
        'x' => 2,
        'u' => 4,
        _ => 8,
    };
    let mut code = 0u32;
    for _ in 0..count {
        let digit = chars.next().and_then(|ch| ch.to_digit(16)).ok_or("invalid Unicode escape")?;
        code = code
            .checked_mul(16)
            .and_then(|code| code.checked_add(digit))
            .ok_or("invalid Unicode escape")?;
    }
    // Python permits surrogate code units in its AST, but they cannot name a
    // serde/JSON graph field. Never combine them into a different, valid scalar
    // field (MiniJinja's JSON semantics).
    char::from_u32(code).ok_or("unrepresentable Unicode key")
}

fn decode_name_escape(chars: &mut impl Iterator<Item = char>) -> Result<char, &'static str> {
    if chars.next() != Some('{') {
        return Err("invalid Unicode name escape");
    }
    let mut name = String::new();
    loop {
        match chars.next() {
            Some('}') => break,
            Some(ch) => name.push(ch),
            None => return Err("invalid Unicode name escape"),
        }
    }
    let ch = unicode_names2::character(&name).ok_or("unknown Unicode character name")?;
    // The library accepts padded algorithmic CJK hex names; CPython requires
    // the canonical spelling (case-insensitive).
    if name.to_ascii_uppercase().starts_with("CJK UNIFIED IDEOGRAPH-")
        && !unicode_names2::name(ch)
            .is_some_and(|canonical| canonical.to_string().eq_ignore_ascii_case(&name))
    {
        return Err("noncanonical Unicode character name");
    }
    Ok(ch)
}

fn static_path(expr: &Expr<'_>) -> Result<Option<Vec<String>>, &'static str> {
    namespace_path(expr, "steps")
}

fn namespace_path(expr: &Expr<'_>, namespace: &str) -> Result<Option<Vec<String>>, &'static str> {
    let (parent, key) = match expr {
        Expr::Var(var) if var.id == namespace => return Ok(Some(Vec::new())),
        Expr::GetAttr(access) => (&access.expr, Some(access.name)),
        Expr::GetItem(access) => (
            &access.expr,
            match &access.subscript_expr {
                Expr::Const(key) => key.value.as_str(),
                _ => None,
            },
        ),
        _ => return Ok(None),
    };
    let Some(mut path) = namespace_path(parent, namespace)? else { return Ok(None) };
    let key = key.filter(|key| !key.starts_with("__")).ok_or("literal non-dunder keys required")?;
    path.push(key.to_owned());
    Ok(Some(path))
}

pub(super) fn answer_references(text: &str, bare: bool) -> Result<StepReferences, &'static str> {
    let normalized = jinja_literals(text, bare)?;
    let mut result = StepReferences::default();
    if bare {
        let expr = parse_expr(&normalized.text).map_err(|_| "invalid expression syntax")?;
        collect_answer_expr(&expr, &mut result.paths)?;
    } else {
        let tree = parse(&normalized.text, "<graph>", SyntaxConfig::default())
            .map_err(|_| "invalid expression syntax")?;
        collect_answer_stmt(&tree, &mut result.paths)?;
        if let Some(native) = text
            .trim()
            .strip_prefix("{{")
            .and_then(|s| s.strip_suffix("}}"))
            .filter(|s| !s.contains("{{") && !s.contains("}}"))
        {
            result.native = true;
            let source = jinja_literals(native.trim(), true)?;
            let expr = parse_expr(&source.text).map_err(|_| "invalid expression syntax")?;
            result.direct = namespace_path(&expr, "answer")?;
        }
    }
    Ok(result)
}

fn collect_answer_expr(
    expr: &Expr<'_>,
    paths: &mut BTreeSet<Vec<String>>,
) -> Result<(), &'static str> {
    if let Some(path) = namespace_path(expr, "answer")? {
        if path.len() != 1 {
            return Err("answer requires a literal flat field");
        }
        paths.insert(path);
        return Ok(());
    }
    let mut nested = BTreeSet::new();
    for child in expression_children(expr) {
        collect_answer_expr(child, &mut nested)?;
    }
    if !nested.is_empty() && matches!(expr, Expr::Call(_) | Expr::Slice(_)) {
        return Err("calls and indexing involving answer are unsupported");
    }
    paths.extend(nested);
    Ok(())
}

fn collect_answer_stmt(
    stmt: &Stmt<'_>,
    paths: &mut BTreeSet<Vec<String>>,
) -> Result<(), &'static str> {
    let (expressions, children) = statement_children(stmt);
    let mut nested = BTreeSet::new();
    for expr in expressions {
        collect_answer_expr(expr, &mut nested)?;
    }
    for child in children {
        collect_answer_stmt(child, &mut nested)?;
    }
    if !nested.is_empty() && !matches!(stmt, Stmt::Template(_) | Stmt::EmitExpr(_)) {
        return Err("answer is unavailable in template statements");
    }
    paths.extend(nested);
    Ok(())
}

fn collect_expr(expr: &Expr<'_>, paths: &mut BTreeSet<Vec<String>>) -> Result<(), &'static str> {
    if let Some(path) = static_path(expr)? {
        if path.len() <= 2 || path[1] != "output" {
            return Err("a declared output field is required");
        }
        paths.insert(path);
        return Ok(());
    }
    let mut nested = BTreeSet::new();
    for child in expression_children(expr) {
        collect_expr(child, &mut nested)?;
    }
    if !nested.is_empty() && matches!(expr, Expr::Call(_) | Expr::Slice(_)) {
        return Err("calls and indexing involving steps are unsupported");
    }
    paths.extend(nested);
    Ok(())
}

fn argument_expr<'a, 's>(arg: &'a CallArg<'s>) -> &'a Expr<'s> {
    match arg {
        CallArg::Pos(expr)
        | CallArg::Kwarg(_, expr)
        | CallArg::PosSplat(expr)
        | CallArg::KwargSplat(expr) => expr,
    }
}

fn expression_children<'a, 's>(expr: &'a Expr<'s>) -> Vec<&'a Expr<'s>> {
    match expr {
        Expr::Var(_) | Expr::Const(_) => Vec::new(),
        Expr::GetAttr(node) => vec![&node.expr],
        Expr::GetItem(node) => vec![&node.expr, &node.subscript_expr],
        Expr::Slice(node) => std::iter::once(&node.expr)
            .chain(node.start.iter())
            .chain(node.stop.iter())
            .chain(node.step.iter())
            .collect(),
        Expr::UnaryOp(node) => vec![&node.expr],
        Expr::BinOp(node) => vec![&node.left, &node.right],
        Expr::Compare(node) => {
            std::iter::once(&node.expr).chain(node.ops.iter().map(|op| &op.expr)).collect()
        }
        Expr::IfExpr(node) => {
            [&node.test_expr, &node.true_expr].into_iter().chain(node.false_expr.iter()).collect()
        }
        Expr::Filter(node) => node.expr.iter().chain(node.args.iter().map(argument_expr)).collect(),
        Expr::Test(node) => {
            std::iter::once(&node.expr).chain(node.args.iter().map(argument_expr)).collect()
        }
        Expr::Call(node) => {
            std::iter::once(&node.expr).chain(node.args.iter().map(argument_expr)).collect()
        }
        Expr::List(node) => node.items.iter().collect(),
        Expr::Tuple(node) => node.items.iter().collect(),
        Expr::Map(node) => node.keys.iter().chain(&node.values).collect(),
    }
}

fn collect_stmt(stmt: &Stmt<'_>, paths: &mut BTreeSet<Vec<String>>) -> Result<(), &'static str> {
    let (expressions, children) = statement_children(stmt);
    let mut nested = BTreeSet::new();
    for expr in expressions {
        collect_expr(expr, &mut nested)?;
    }
    for child in children {
        collect_stmt(child, &mut nested)?;
    }
    if !nested.is_empty()
        && matches!(
            stmt,
            Stmt::Set(_)
                | Stmt::SetBlock(_)
                | Stmt::ForLoop(_)
                | Stmt::WithBlock(_)
                | Stmt::CallBlock(_)
                | Stmt::Do(_)
        )
    {
        return Err("calls and namespace aliasing are unsupported");
    }
    paths.extend(nested);
    Ok(())
}

fn statement_children<'a, 's>(stmt: &'a Stmt<'s>) -> (Vec<&'a Expr<'s>>, Vec<&'a Stmt<'s>>) {
    match stmt {
        Stmt::Template(node) => (vec![], node.children.iter().collect()),
        Stmt::EmitExpr(node) => (vec![&node.expr], vec![]),
        Stmt::EmitRaw(_) => (vec![], vec![]),
        Stmt::ForLoop(node) => (
            [&node.target, &node.iter].into_iter().chain(node.filter_expr.iter()).collect(),
            node.body.iter().chain(&node.else_body).collect(),
        ),
        Stmt::IfCond(node) => {
            (vec![&node.expr], node.true_body.iter().chain(&node.false_body).collect())
        }
        Stmt::WithBlock(node) => (
            node.assignments.iter().flat_map(|(key, value)| [key, value]).collect(),
            node.body.iter().collect(),
        ),
        Stmt::Set(node) => (vec![&node.target, &node.expr], vec![]),
        Stmt::SetBlock(node) => (
            std::iter::once(&node.target).chain(node.filter.iter()).collect(),
            node.body.iter().collect(),
        ),
        Stmt::AutoEscape(node) => (vec![&node.enabled], node.body.iter().collect()),
        Stmt::FilterBlock(node) => (vec![&node.filter], node.body.iter().collect()),
        Stmt::Block(node) => (vec![], node.body.iter().collect()),
        Stmt::Import(node) => (vec![&node.expr, &node.name], vec![]),
        Stmt::FromImport(node) => (
            std::iter::once(&node.expr)
                .chain(
                    node.names
                        .iter()
                        .flat_map(|(name, alias)| std::iter::once(name).chain(alias.iter())),
                )
                .collect(),
            vec![],
        ),
        Stmt::Extends(node) => (vec![&node.name], vec![]),
        Stmt::Include(node) => (vec![&node.name], vec![]),
        Stmt::Macro(node) => {
            (node.args.iter().chain(&node.defaults).collect(), node.body.iter().collect())
        }
        Stmt::CallBlock(node) => (
            std::iter::once(&node.call.expr)
                .chain(node.call.args.iter().map(argument_expr))
                .chain(&node.macro_decl.args)
                .chain(&node.macro_decl.defaults)
                .collect(),
            node.macro_decl.body.iter().collect(),
        ),
        Stmt::Do(node) => (
            std::iter::once(&node.call.expr)
                .chain(node.call.args.iter().map(argument_expr))
                .collect(),
            vec![],
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn rename_matrix_original_source_spans() {
        let cases = [
            ("{{ (steps).old.output.value }}", false, "{{ steps[\"renamed\"].output.value }}"),
            ("{{ steps[(\"old\")].output.value }}", false, "{{ steps[\"renamed\"].output.value }}"),
            ("{{ steps.old.output.value }}", false, "{{ steps[\"renamed\"].output.value }}"),
            (
                "{{ steps['old'].output['value'] }}",
                false,
                "{{ steps[\"renamed\"].output['value'] }}",
            ),
            (
                "{{ steps['\\U0000006fld'].output['\\x76alue'] }}",
                false,
                "{{ steps[\"renamed\"].output['\\x76alue'] }}",
            ),
            (
                "é {{ '\\N{SNOWMAN}' }} {{ steps['\\157ld'].output.value }} / {{ steps.old.output.items }}",
                false,
                "é {{ '\\N{SNOWMAN}' }} {{ steps[\"renamed\"].output.value }} / {{ steps[\"renamed\"].output.items }}",
            ),
            ("{{ 'steps.old.output.value' }}", false, "{{ 'steps.old.output.value' }}"),
            (
                "{# steps.old.output.value #}{% raw %}{{ steps.old.output.value }}{% endraw %} {{ steps.old.output.value }}",
                false,
                "{# steps.old.output.value #}{% raw %}{{ steps.old.output.value }}{% endraw %} {{ steps[\"renamed\"].output.value }}",
            ),
            (
                "steps['\\N{LATIN SMALL LETTER O}ld'].output.value == 'steps.old.output.value'",
                true,
                "steps[\"renamed\"].output.value == 'steps.old.output.value'",
            ),
            ("literal steps.old.output.value", false, "literal steps.old.output.value"),
            ("{{ steps.other.output.value }}", false, "{{ steps.other.output.value }}"),
            (
                "{{ steps [ 'old' ] . output . value }}",
                false,
                "{{ steps[\"renamed\"] . output . value }}",
            ),
        ];
        for (text, bare, expected) in cases {
            assert_eq!(rename_step(text, bare, "old", "renamed").unwrap(), expected, "{text}");
        }
        assert_eq!(
            rename_step("{{ steps['a-b'].output.value }}", false, "a-b", "renamed").unwrap(),
            "{{ steps[\"renamed\"].output.value }}"
        );
        assert_eq!(
            rename_step("{{ steps.old.output.value }}", false, "old", "old").unwrap(),
            "{{ steps.old.output.value }}"
        );
        for text in [
            "{{ steps[vars.id].output.value }}",
            "{{ steps.old.output.value() }}",
            "{% set alias = steps.old.output.value %}",
            "{{ steps.old.output.value -}}",
        ] {
            assert!(rename_step(text, false, "old", "renamed").is_err());
        }
    }

    #[test]
    fn shared_ast_parity() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../../../apps/worker/tests/fixtures/step_bindings.json"
        ))
        .unwrap();
        for case in fixture["cases"].as_array().unwrap() {
            let result = step_references(
                case["text"].as_str().unwrap(),
                case["expression"].as_bool().unwrap_or(false),
            );
            if case["reject"] == true || case["rust_reject"] == true {
                assert!(result.is_err(), "{case}");
                continue;
            }
            let references = result.unwrap_or_else(|error| panic!("{case}: {error}"));
            assert_eq!(json!(references.paths), case["paths"], "{case}");
            assert_eq!(references.native, case["native"], "{case}");
            assert_eq!(json!(references.direct), case["direct"], "{case}");
        }
    }

    #[test]
    fn escaped_fields_reach_the_canonical_type_and_secrecy_gate() {
        use super::super::{ActionCatalog, ActionSchemas, validate_output_bindings};
        use std::collections::BTreeMap;
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../../../apps/worker/tests/fixtures/output_bindings.json"
        ))
        .unwrap();
        for case in fixture["cases"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|case| case["name"].as_str().unwrap().starts_with("escaped"))
        {
            let catalog = ActionCatalog::new(
                BTreeMap::from([
                    (
                        "producer".to_owned(),
                        ActionSchemas {
                            inputs: json!({"type":"object"}),
                            outputs: json!({"type":"object","properties":{"value":case["source"]},"required":["value"]}),
                        },
                    ),
                    (
                        "consumer".to_owned(),
                        ActionSchemas {
                            inputs: json!({"type":"object","properties":{"value":case["destination"]}}),
                            outputs: json!({"type":"object"}),
                        },
                    ),
                ]),
                BTreeSet::new(),
            );
            let body = json!({"start":"producer","nodes":[{"id":"producer","type":"action","action":"producer"},{"id":"consumer","type":"action","action":"consumer","inputs":{"value":case["text"]}}],"edges":[{"from":"producer","to":"consumer"}]});
            let result = validate_output_bindings(&body, &BTreeMap::new(), &catalog);
            assert_eq!(result.is_ok(), case["accept"].as_bool().unwrap(), "{case}: {result:?}");
        }
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../../../apps/worker/tests/fixtures/step_bindings.json"
        ))
        .unwrap();
        let catalog = ActionCatalog::new(
            BTreeMap::from([(
                "producer".to_owned(),
                ActionSchemas {
                    inputs: json!({"type":"object"}),
                    outputs: json!({"type":"object","properties":{"value":{"type":"string","writeOnly":true}},"required":["value"]}),
                },
            )]),
            BTreeSet::new(),
        );
        for case in
            fixture["cases"].as_array().unwrap().iter().filter(|case| case["secret_guard"] == true)
        {
            let body = json!({"start":"producer","nodes":[{"id":"producer","type":"action","action":"producer"}],"edges":[{"from":"producer","to":null,"when":case["text"]},{"from":"producer","to":null}]});
            let result = validate_output_bindings(&body, &BTreeMap::new(), &catalog).unwrap_err();
            assert_eq!(result[0].code, "steps_reference");
            assert_eq!(result[0].path, "/edges/0/when");
            assert!(result[0].message.contains("secret outputs require direct"));
        }
    }
}
