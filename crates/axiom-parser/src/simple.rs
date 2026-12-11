//! Simple syntax: a small, line-based form that lowers to contract syntax.
//!
//! ```text
//! fit_price(price, min, max)
//!   need min <= max
//!
//!   price < min -> min
//!   price > max -> max
//!   -> price
//! ```
//!
//! Each source line maps to the same output line so parser errors keep their
//! line numbers. Arithmetic must provably stay within `0..=u32::MAX` using the
//! `need` bounds; see [`check_ranges`].

use crate::ast::{BinaryOp, Contract, MAX_EXPR_DEPTH, SpecExpr, Type};
use crate::lexer::{Lexer, Token};

/// Returns true when the first meaningful line is a simple-syntax header:
/// `name(...)`, `from file: names`, or `page Name`.
pub fn is_simple(source: &str) -> bool {
    let Some(line) = source
        .lines()
        .map(|line| strip_comment(line).trim())
        .find(|line| !line.is_empty())
    else {
        return false;
    };
    if line.contains('{') || line.ends_with(';') {
        return false;
    }
    if line.starts_with("from ")
        || line.starts_with("page ")
        || line.starts_with("use settle for ")
        || line.starts_with("type ")
        || line.starts_with("effect ")
    {
        return true;
    }
    let Some((name, _)) = line.split_once('(') else {
        return false;
    };
    let name = name.trim();
    !name.is_empty()
        && name.chars().all(|c| c.is_alphanumeric() || c == '_')
        && !name.chars().next().is_some_and(|c| c.is_ascii_digit())
}

/// Rejects the old contract syntax in user files. Internal tests and legacy
/// fixtures opt back in with `AXIOM_LEGACY_SYNTAX=1`.
pub fn check_user_syntax(source: &str) -> Result<(), String> {
    if is_simple(source) || std::env::var("AXIOM_LEGACY_SYNTAX").as_deref() == Ok("1") {
        return Ok(());
    }
    Err(
        "this file uses the old syntax, which is no longer supported; start with `name(a, b)`, `from file: name`, or `page Name` (see docs/writing-specs.md)"
            .to_string(),
    )
}

/// The part of a lexer or parser error (`N:C: message`) worth showing for
/// simple syntax: none when it names internal tokens of the translated text.
fn user_message(error: &str) -> Option<String> {
    let message = error.splitn(3, ':').nth(2).map_or(error, str::trim);
    if message.starts_with("Unexpected token") || message.starts_with("Expected") {
        None
    } else {
        Some(message.to_string())
    }
}

/// Rewrites a lexer or parser error on translated simple syntax as
/// `line N: ...`: its column and token names describe the translation.
pub fn user_error(error: String) -> String {
    let mut parts = error.splitn(3, ':');
    let (Some(line), Some(column), Some(_)) = (parts.next(), parts.next(), parts.next()) else {
        return error;
    };
    if line.parse::<usize>().is_err() || column.parse::<usize>().is_err() {
        return error;
    }
    let message = user_message(&error).unwrap_or_else(|| {
        "this line is incomplete or has a symbol in the wrong place".to_string()
    });
    format!("line {line}: {message}")
}

/// Appends the source line an error points at (`line N: ...` or `N:C: ...`).
pub fn show_source_line(error: String, source: &str) -> String {
    let number = error
        .strip_prefix("line ")
        .and_then(|rest| rest.split(':').next())
        .or_else(|| error.split(':').next())
        .and_then(|text| text.trim().parse::<usize>().ok());
    match number.and_then(|n| source.lines().nth(n.wrapping_sub(1)).map(|line| (n, line))) {
        Some((n, line)) => format!("{error}\n  {n} | {}", line.trim_end()),
        None => error,
    }
}

enum Current {
    Rule(Block),
    Page { last_index: usize, page: PageInfo },
}

/// What a page declares that later lines depend on.
struct PageInfo {
    name: String,
    lists: Vec<(String, usize)>,
    /// `yes`/`no` values, passed to rules as 1 and 0.
    yes_no: Vec<String>,
    /// Group sizes `settle(...)` is used with; each adds its rules.
    settles: Vec<usize>,
    /// Text values.
    texts: Vec<String>,
    /// Tables (`save t = table of a, b`) and their columns.
    tables: Vec<(String, Vec<String>)>,
    /// Record declarations for the tables, placed after the page.
    records: String,
    /// Every value: name, whether it can be negative, decimal places.
    values: Vec<(String, bool, u32)>,
    /// The open `when "Label" is clicked` block.
    click: Option<Click>,
}

/// `when "Label" is clicked` and the `name = rule(...)` lines below it.
struct Click {
    label: String,
    indent: usize,
    index: usize,
    line_no: usize,
    /// Value name and translated rule call, in order.
    sets: Vec<(String, String)>,
}

impl Click {
    /// One value becomes a button; several become a reducer that sets them in
    /// order, each seeing the values set before it, or none if one fails.
    fn finish(self, out: &mut [String]) -> Result<(), String> {
        let Click {
            label,
            index,
            line_no,
            sets,
            ..
        } = self;
        // Table rows (`__append`) are not rules, so they always go in a reducer.
        let rows = sets.iter().any(|(_, value)| value.starts_with("__"));
        out[index] = match sets.as_slice() {
            [] => {
                return Err(format!(
                    "line {line_no}: add the values to set on the lines below, like `    total = cart(prices)`"
                ));
            }
            [(target, value)] if !rows => {
                format!("    button {label} updates {target} with {value};")
            }
            _ => {
                let updates: String = sets
                    .iter()
                    .map(|(target, value)| format!(" updates {target} with {value};"))
                    .collect();
                format!(
                    "    reducer click_{line_no} {{{updates} }}    button {label} runs click_{line_no};"
                )
            }
        };
        Ok(())
    }
}

/// Decimal places declared with `with N decimals`, which the contract syntax
/// cannot express: rule name to places, and (page, value) to places.
#[derive(Debug, Default)]
pub struct Decimals {
    pub rules: Vec<(String, u32)>,
    pub states: Vec<(String, String, u32)>,
    /// Rules whose answers are texts: answer `n` means `labels[n]`.
    pub labels: Vec<(String, Vec<String>)>,
    /// Rules with 64-bit numbers (`with big numbers`).
    pub wide: Vec<String>,
}

impl Current {
    fn finish(self, out: &mut [String], decimals: &mut Decimals) -> Result<(), String> {
        match self {
            Current::Rule(block) => block.finish(out, decimals),
            Current::Page { last_index, page } => {
                if let Some(click) = page.click {
                    click.finish(out)?;
                }
                out[last_index].push_str(" }");
                out[last_index].push_str(&page.records);
                for size in &page.settles {
                    out[last_index].push_str(&settle_rules(*size));
                }
                Ok(())
            }
        }
    }
}

/// The block the loop is in, plus the `effect` flag. `Flow::of` reads them off
/// the state, and only `route` decides from them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flow {
    /// No block is open. `awaits_body`: the last top-level line was `effect`, which needs a body.
    Idle { awaits_body: bool },
    /// Inside a rule block.
    Rule,
    /// Inside a page. `click`: a `when ... is clicked` block is open.
    Page { click: bool },
}

impl Flow {
    fn of(current: Option<&Current>, awaits_body: bool) -> Flow {
        match current {
            None => Flow::Idle { awaits_body },
            Some(Current::Rule(_)) => Flow::Rule,
            Some(Current::Page { page, .. }) => Flow::Page {
                click: page.click.is_some(),
            },
        }
    }
}

/// A top-level line by its keyword, with the text after the keyword.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Top<'a> {
    From(&'a str),
    Effect(&'a str),
    Settle(&'a str),
    Page(&'a str),
    Header(&'a str),
}

impl<'a> Top<'a> {
    /// Checked in this order; anything else is a block header.
    fn of(trimmed: &'a str) -> Top<'a> {
        if let Some(rest) = trimmed.strip_prefix("from ") {
            Top::From(rest)
        } else if let Some(rest) = trimmed.strip_prefix("effect ") {
            Top::Effect(rest)
        } else if let Some(rest) = trimmed.strip_prefix("use settle for ") {
            Top::Settle(rest)
        } else if let Some(rest) = trimmed.strip_prefix("page ") {
            Top::Page(rest)
        } else {
            Top::Header(trimmed)
        }
    }
}

/// A non-blank line, as the loop's flags see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Line<'a> {
    Top(Top<'a>),
    /// Indented. `deeper`: indented past the open `when` line (false when none is open).
    Body {
        deeper: bool,
    },
}

/// What the loop does with a line. Only `route` produces it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step<'a> {
    /// Close the open block, then handle the line by its kind.
    Top(Top<'a>),
    /// A line in a rule block.
    Rule,
    /// A line in a page. `flush`: close the open `when` block first.
    /// `in_click`: the line belongs to that block.
    Page { flush: bool, in_click: bool },
    /// An indented line with no block open. `after_effect` picks the error.
    Orphan { after_effect: bool },
}

/// The state-transition decision for one line: every branch of the loop is
/// chosen here, from the flags and the line's kind alone.
fn route(flow: Flow, line: Line<'_>) -> Step<'_> {
    match (flow, line) {
        (_, Line::Top(top)) => Step::Top(top),
        (Flow::Idle { awaits_body }, Line::Body { .. }) => Step::Orphan {
            after_effect: awaits_body,
        },
        (Flow::Rule, Line::Body { .. }) => Step::Rule,
        (Flow::Page { click }, Line::Body { deeper }) => {
            let in_click = click && deeper;
            Step::Page {
                flush: click && !in_click,
                in_click,
            }
        }
    }
}

/// Translates simple syntax into contract and page syntax, line for line.
pub fn translate(source: &str) -> Result<String, String> {
    translate_with_decimals(source).map(|(text, _)| text)
}

/// Like [`translate`], also returning the declared decimal places.
pub fn translate_with_decimals(source: &str) -> Result<(String, Decimals), String> {
    let mut decimals = Decimals::default();
    let lines: Vec<&str> = source.lines().collect();
    let mut out: Vec<String> = vec![String::new(); lines.len()];
    let mut current: Option<Current> = None;
    // The last top-level line was `effect`, which has no body yet.
    let mut awaits_body = false;

    for (index, raw) in lines.iter().enumerate() {
        let line_no = index + 1;
        let text = strip_comment(raw);
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let indent = text.len() - text.trim_start().len();
        let line = if text.starts_with(' ') || text.starts_with('\t') {
            let deeper = match current.as_ref() {
                Some(Current::Page { page, .. }) => page
                    .click
                    .as_ref()
                    .is_some_and(|click| indent > click.indent),
                _ => false,
            };
            Line::Body { deeper }
        } else {
            Line::Top(Top::of(trimmed))
        };
        match route(Flow::of(current.as_ref(), awaits_body), line) {
            Step::Top(top) => {
                if let Some(block) = current.take() {
                    block.finish(&mut out, &mut decimals)?;
                }
                // The block this line opens, and whether it is an `effect` line.
                let (next, effect_awaits_body) = match top {
                    Top::From(rest) => {
                        out[index] = import(rest, line_no)?;
                        (None, false)
                    }
                    Top::Effect(rest) => {
                        out[index] = effect(rest, line_no)?;
                        (None, true)
                    }
                    Top::Settle(rest) => {
                        // shortcut: a file may not also have a page using settle (lemmas would repeat).
                        let size = rest
                            .trim()
                            .parse::<usize>()
                            .ok()
                            .filter(|n| (2..=SETTLE_MAX).contains(n))
                            .ok_or(format!(
                                "line {line_no}: write `use settle for N` with N from 2 to {SETTLE_MAX}"
                            ))?;
                        out[index] = settle_rules(size);
                        (None, false)
                    }
                    Top::Page(name) => {
                        let name = name.trim();
                        check_name(name, line_no)?;
                        out[index] = format!("page {name} {{");
                        let page = Current::Page {
                            last_index: index,
                            page: PageInfo {
                                name: name.to_string(),
                                lists: Vec::new(),
                                yes_no: Vec::new(),
                                settles: Vec::new(),
                                texts: Vec::new(),
                                tables: Vec::new(),
                                records: String::new(),
                                values: Vec::new(),
                                click: None,
                            },
                        };
                        (Some(page), false)
                    }
                    Top::Header(whole) => {
                        let header = header(whole, line_no)?;
                        out[index] = header.text;
                        if header.decimals > 0 {
                            decimals.rules.push((header.rule.clone(), header.decimals));
                        }
                        if header.wide {
                            decimals.wide.push(header.rule.clone());
                        }
                        let block = Current::Rule(Block {
                            name: header.rule,
                            labels: Vec::new(),
                            name_line: line_no,
                            rules: Vec::new(),
                            names: Vec::new(),
                            signed: header.signed,
                            decimals: header.decimals,
                            lists: header.lists,
                            promises: Vec::new(),
                            hints: Vec::new(),
                        });
                        (Some(block), false)
                    }
                };
                current = next;
                awaits_body = effect_awaits_body;
            }
            Step::Rule => {
                let Some(Current::Rule(block)) = current.as_mut() else {
                    unreachable!("route sends rule lines only to rule blocks");
                };
                rule_line(block, &mut out, index, trimmed)?;
            }
            Step::Page { flush, in_click } => {
                let Some(Current::Page { last_index, page }) = current.as_mut() else {
                    unreachable!("route sends page lines only to page blocks");
                };
                if flush && let Some(click) = page.click.take() {
                    click.finish(&mut out)?;
                }
                out[index] = page_line(
                    trimmed,
                    Spot {
                        line_no,
                        index,
                        indent,
                        in_click,
                    },
                    page,
                    &mut decimals.states,
                )?;
                *last_index = index;
            }
            Step::Orphan { after_effect } => {
                return Err(if after_effect {
                    format!(
                        "line {line_no}: an `effect` line has no body; put these lines under a rule or page"
                    )
                } else {
                    format!("line {line_no}: expected `name(a, b)` or `page Name` first")
                });
            }
        }
    }

    match current {
        Some(block) => block.finish(&mut out, &mut decimals)?,
        None if out.iter().all(String::is_empty) => {
            return Err("expected `name(a, b)` or `page Name`".to_string());
        }
        None => {}
    }
    Ok((out.join("\n"), decimals))
}

fn rule_line(
    block: &mut Block,
    out: &mut [String],
    index: usize,
    trimmed: &str,
) -> Result<(), String> {
    let line_no = index + 1;
    let ctx = Ctx {
        signed: block.signed,
        decimals: block.decimals,
        lists: &block.lists,
    };
    let expr = |text: &str| -> Result<String, String> {
        let translated =
            substitute_within(&expression(text, line_no, &ctx)?, &block.names, line_no)?;
        // Rules are joined onto the block's last line, so check each here
        // where the line number is still the user's.
        crate::parser::Parser::check_expression(&translated).map_err(|error| {
            let message = user_message(&error)
                .unwrap_or_else(|| format!("`{}` is not a complete expression", text.trim()));
            format!("line {line_no}: {message}")
        })?;
        Ok(translated)
    };
    if let Some((name, value)) = named_value(trimmed) {
        if !block.rules.is_empty() {
            return Err(format!(
                "line {line_no}: put every `name = value` line before the `->` lines"
            ));
        }
        check_name(name, line_no)?;
        if block.names.iter().any(|(known, _)| known == name) {
            return Err(format!("line {line_no}: `{name}` is already set"));
        }
        let value = format!("({})", expr(value)?);
        block.names.push((name.to_string(), value));
    } else if let Some(condition) = trimmed.strip_prefix("need ") {
        if !block.rules.is_empty() {
            return Err(format!(
                "line {line_no}: put every `need` line before the `->` lines"
            ));
        }
        let condition = each_item(condition, &block.lists, line_no)?;
        out[index] = format!("    requires {};", expr(&condition)?);
    } else if let Some(hint) = trimmed.strip_prefix("hint ") {
        // A fact for the Lean proof (`axiom build --lean`, issue #215).
        block.hints.push(expr(hint)?);
    } else if let Some(condition) = trimmed.strip_prefix("promise ") {
        if block.rules.is_empty() {
            return Err(format!(
                "line {line_no}: put `promise` lines after the `->` lines"
            ));
        }
        let condition = answer_as_result(condition);
        block.promises.push(expr(&condition)?);
    } else if let Some((condition, value)) = trimmed.split_once("->") {
        // `->` always has something on its left, so it reads as "if this, the answer is".
        let condition = match condition.trim() {
            "" => {
                let word = if block.rules.is_empty() {
                    "always"
                } else {
                    "else"
                };
                return Err(format!(
                    "line {line_no}: write `{word} -> {}`; `->` needs a condition, `else`, or `always` before it",
                    value.trim()
                ));
            }
            "else" if block.rules.is_empty() => {
                return Err(format!(
                    "line {line_no}: `else` follows other `->` lines; for a rule with one answer write `always -> {}`",
                    value.trim()
                ));
            }
            "always" if !block.rules.is_empty() => {
                return Err(format!(
                    "line {line_no}: `always` is for a rule with one answer; after other `->` lines write `else -> {}`",
                    value.trim()
                ));
            }
            "else" | "always" => None,
            condition => Some(expr(condition)?),
        };
        let value = value.trim();
        let value = if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
            if block.signed || block.decimals > 0 {
                return Err(format!(
                    "line {line_no}: a rule with text answers cannot be negative or have decimals"
                ));
            }
            let label = value[1..value.len() - 1].to_string();
            let position = match block.labels.iter().position(|known| known == &label) {
                Some(position) => position,
                None => {
                    block.labels.push(label);
                    block.labels.len() - 1
                }
            };
            format!("{TEXT_MARK}{position}")
        } else {
            expr(value)?
        };
        // The `->` lines become one `if ... else` chain, a level each: past
        // the limit the rule can never be read, so stop before building it.
        if block.rules.len() >= MAX_EXPR_DEPTH {
            return Err(format!(
                "line {line_no}: a rule may have at most {MAX_EXPR_DEPTH} `->` lines (each adds a level); split it into smaller rules"
            ));
        }
        block.rules.push(Rule {
            index,
            line_no,
            condition,
            value,
        });
    } else {
        return Err(format!(
            "line {line_no}: expected `need ...`, `name = value`, `condition -> value`, `else -> value`, `always -> value`, or `promise ...`"
        ));
    }
    Ok(())
}

/// `answer` (the rule's answer) as the contract's `result`, whole words only.
fn answer_as_result(text: &str) -> String {
    let mut out = String::new();
    let mut word = String::new();
    for c in text.chars().chain(std::iter::once(' ')) {
        if c.is_alphanumeric() || c == '_' {
            word.push(c);
        } else {
            out.push_str(if word == "answer" { "result" } else { &word });
            word.clear();
            out.push(c);
        }
    }
    out.pop();
    out
}

/// Splits `name = value` (a single `=`, not part of `<=` or `>=`).
fn named_value(line: &str) -> Option<(&str, &str)> {
    if line.contains("->") {
        return None;
    }
    let (name, value) = line.split_once('=')?;
    let name = name.trim();
    let simple = !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_');
    (simple && !value.starts_with('=')).then_some((name, value.trim()))
}

/// The most characters one expression may have once its names, `min` and
/// `max` are written out. A name used twice copies its value twice, so a
/// chain of `b = a + a` lines doubles at each line; this stops it early.
pub(crate) const MAX_EXPRESSION_TEXT: usize = 64 * 1024;

/// The parser's "nested too deeply" error for `line_no`. The text rewrites
/// below recurse once per nested call; past [`MAX_EXPR_DEPTH`] levels the
/// parser would refuse the result anyway, so they stop there.
pub(crate) fn nested_too_deeply(line_no: usize) -> String {
    format!("line {line_no}: {}", crate::parser::too_deep())
}

/// How many `(` are still open at the end of `text`; fails on a `)` with no
/// `(`, or once more are open at a time than the parser accepts. The
/// rewrites below recurse once per open `(` level, so this check comes first.
pub(crate) fn paren_depth(text: &str, line_no: usize) -> Result<usize, String> {
    let mut depth = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    for c in text.chars() {
        // A text answer such as `"a)"` holds parentheses that are not,
        // and `\"` inside one does not end it.
        if quoted {
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => quoted = false,
                _ => {}
            }
            continue;
        }
        if c == '"' {
            quoted = true;
            continue;
        }
        match c {
            '(' => depth += 1,
            ')' => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| format!("line {line_no}: `)` has no matching `(`"))?;
            }
            _ => {}
        }
        if depth > crate::parser::MAX_OPEN_PARENS {
            return Err(format!(
                "line {line_no}: this expression has too many parentheses open at once (more than {}); remove extra parentheses, or give parts a name",
                crate::parser::MAX_OPEN_PARENS
            ));
        }
    }
    Ok(depth)
}

pub(crate) fn too_long(line_no: usize) -> String {
    format!(
        "line {line_no}: this expression is too large (more than {MAX_EXPRESSION_TEXT} characters once each name, `min` and `max` is written out in full); split it into smaller rules"
    )
}

/// Replaces whole-word uses of earlier names with their values.
fn substitute(text: &str, names: &[(String, String)]) -> String {
    replace_words(text, names, usize::MAX).unwrap_or_default()
}

/// [`substitute`] for user expressions: fails as soon as the result passes
/// [`MAX_EXPRESSION_TEXT`], before it is built in full.
fn substitute_within(
    text: &str,
    names: &[(String, String)],
    line_no: usize,
) -> Result<String, String> {
    replace_words(text, names, MAX_EXPRESSION_TEXT).ok_or_else(|| too_long(line_no))
}

/// Whole-word replacement; `None` once the output passes `limit` bytes.
fn replace_words(text: &str, names: &[(String, String)], limit: usize) -> Option<String> {
    if names.is_empty() {
        return (text.len() <= limit).then(|| text.to_string());
    }
    let mut out = String::new();
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        match names.iter().find(|(name, _)| name == word) {
            Some((_, value)) => out.push_str(value),
            None => out.push_str(word),
        }
        word.clear();
    };
    for c in text.chars() {
        if c.is_alphanumeric() || c == '_' {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
        if out.len() > limit {
            return None;
        }
    }
    flush(&mut word, &mut out);
    (out.len() <= limit).then_some(out)
}

fn import(rest: &str, line_no: usize) -> Result<String, String> {
    let (file, names) = rest
        .split_once(':')
        .ok_or_else(|| format!("line {line_no}: expected `from file: name, name`"))?;
    let file = file.trim();
    if file.is_empty() || file.contains('"') {
        return Err(format!("line {line_no}: expected a file name after `from`"));
    }
    let names = names_list(names, line_no)?;
    let path = if file.ends_with(".ax") {
        file.to_string()
    } else {
        format!("{file}.ax")
    };
    let path = if path.starts_with("./") || path.starts_with("../") {
        path
    } else {
        format!("./{path}")
    };
    Ok(format!(
        "import {{ {} }} from \"{path}\";",
        names.join(", ")
    ))
}

/// `effect read_count(key: u32) -> u32`: a host effect. Its inputs and answer
/// are typed (`u32`, `i32` or `bool`) because the host's answer is checked
/// against that type only. It is declared as an extern: no proof covers it.
fn effect(rest: &str, line_no: usize) -> Result<String, String> {
    let usage = format!("line {line_no}: write `effect name(key: u32) -> u32`");
    let (signature, answer) = rest.rsplit_once("->").ok_or_else(|| usage.clone())?;
    let (name, inputs) = signature
        .trim()
        .split_once('(')
        .ok_or_else(|| usage.clone())?;
    let inputs = inputs
        .trim()
        .strip_suffix(')')
        .ok_or_else(|| usage.clone())?;
    let name = name.trim();
    check_name(name, line_no)?;
    let answer = effect_type(answer.trim(), line_no)?;
    let mut typed = Vec::new();
    for input in inputs
        .split(',')
        .map(str::trim)
        .filter(|input| !input.is_empty())
    {
        let (input_name, ty) = input.split_once(':').ok_or_else(|| usage.clone())?;
        let input_name = input_name.trim();
        check_name(input_name, line_no)?;
        typed.push(format!(
            "{input_name}: {}",
            effect_type(ty.trim(), line_no)?
        ));
    }
    Ok(format!(
        "export extern fn {name}({}) -> {answer};",
        typed.join(", ")
    ))
}

fn effect_type(text: &str, line_no: usize) -> Result<&str, String> {
    match text {
        "u32" | "i32" | "bool" => Ok(text),
        _ => Err(format!(
            "line {line_no}: an effect takes and answers `u32`, `i32` or `bool`, not `{text}`"
        )),
    }
}

/// Names of a `from` line, each `name` or `name as other`.
fn names_list(text: &str, line_no: usize) -> Result<Vec<String>, String> {
    let items: Vec<Vec<&str>> = text
        .split(',')
        .map(|item| item.split_whitespace().collect::<Vec<_>>())
        .filter(|words| !words.is_empty())
        .collect();
    if items.is_empty() {
        return Err(format!("line {line_no}: expected at least one name"));
    }
    let mut names = Vec::new();
    for words in &items {
        match words.as_slice() {
            [name] => check_name(name, line_no)?,
            [name, "as", other] => {
                check_name(name, line_no)?;
                check_name(other, line_no)?;
            }
            _ => {
                return Err(format!(
                    "line {line_no}: write `name` or `name as other`, not `{}`",
                    words.join(" ")
                ));
            }
        }
        names.push(words.join(" "));
    }
    Ok(names)
}

/// Where a page line is: its line number, output index, indentation, and
/// whether it is inside a `when ... is clicked` block.
struct Spot {
    line_no: usize,
    index: usize,
    indent: usize,
    in_click: bool,
}

fn page_line(
    trimmed: &str,
    spot: Spot,
    page: &mut PageInfo,
    decimals: &mut Vec<(String, String, u32)>,
) -> Result<String, String> {
    let line_no = spot.line_no;
    let (word, rest) = trimmed.split_once(' ').unwrap_or((trimmed, ""));
    let rest = rest.trim();
    let values = page.values.clone();
    let list_names = page.lists.clone();
    let yes_no: Vec<(String, String)> = page
        .yes_no
        .iter()
        .map(|name| (name.clone(), format!("(if {name} {{ 1 }} else {{ 0 }})")))
        .collect();
    let lists = &mut page.lists;
    let mut states =
        |text: &str, persist: bool, line_no: usize, lists: &mut Vec<(String, usize)>| {
            let (text, places) = strip_decimals(text, line_no)?;
            let (line, signed) = states(text, persist, places, line_no, lists)?;
            for state in line.split(" state ").skip(1) {
                let name = state.split(':').next().unwrap_or_default();
                if state.contains(": bool") {
                    page.yes_no.push(name.to_string());
                }
                if state.contains(": text") {
                    page.texts.push(name.to_string());
                }
                page.values.push((name.to_string(), signed, places));
                if places > 0 {
                    decimals.push((page.name.clone(), name.to_string(), places));
                }
            }
            Ok::<_, String>(line)
        };
    // Values that can be negative are calculated in rules.
    let expression = |text: &str, line_no: usize| {
        let (rewritten, _) = rewrite_lists(text, &list_names, None, line_no)?;
        let used: Vec<&(String, bool, u32)> = words(&rewritten)
            .filter_map(|word| values.iter().find(|(name, _, _)| name == word))
            .collect();
        // Values with fewer places are raised to the most places used.
        let places = used.iter().map(|(_, _, places)| *places).max().unwrap_or(0);
        let arithmetic =
            words(&rewritten).any(|word| word == "mod") || rewritten.contains(['+', '-', '*', '/']);
        if arithmetic && used.iter().any(|(_, signed, _)| *signed) {
            return Err(format!(
                "line {line_no}: calculate with values that can be negative in a rule"
            ));
        }
        let ctx = Ctx {
            signed: false,
            decimals: places,
            lists: &list_names,
        };
        substitute_within(&expression(text, line_no, &ctx)?, &yes_no, line_no)
    };
    match word {
        "save" if rest.contains("= table of ") => {
            let (name, columns) = rest.split_once("= table of ").unwrap_or_default();
            let name = name.trim();
            check_name(name, line_no)?;
            let mut fields = Vec::new();
            let mut columns_out = Vec::new();
            for column in columns.split(',').map(str::trim).filter(|c| !c.is_empty()) {
                let items: Vec<String> = match page.lists.iter().find(|(list, _)| list == column) {
                    Some((list, size)) => {
                        (1..=*size).map(|item| format!("{list}_{item}")).collect()
                    }
                    None => vec![column.to_string()],
                };
                for item in items {
                    let ty = if page.yes_no.contains(&item) {
                        "bool"
                    } else if page.texts.contains(&item) {
                        "text"
                    } else {
                        match page.values.iter().find(|(value, _, _)| *value == item) {
                            Some((_, _, places)) if *places > 0 => {
                                return Err(format!(
                                    "line {line_no}: a table cannot hold `{item}`, which has decimals"
                                ));
                            }
                            Some((_, true, _)) => "i32",
                            Some(_) => "number",
                            None => {
                                return Err(format!(
                                    "line {line_no}: `{column}` must be saved above the table"
                                ));
                            }
                        }
                    };
                    fields.push(format!("{item}: {ty};"));
                    columns_out.push(item);
                }
            }
            if fields.is_empty() {
                return Err(format!(
                    "line {line_no}: write `save {name} = table of a, b`"
                ));
            }
            page.records
                .push_str(&format!(" record {name}_row {{ {} }}", fields.join(" ")));
            page.tables.push((name.to_string(), columns_out));
            Ok(format!(
                "    state {name}: list<{name}_row> = []; persist {name};"
            ))
        }
        "show" if page.tables.iter().any(|(table, _)| table == rest) => {
            let (_, columns) = page
                .tables
                .iter()
                .find(|(table, _)| table == rest)
                .expect("the match guard found the table");
            let shows: String = columns.iter().map(|c| format!(" show row.{c};")).collect();
            Ok(format!("    list {rest} as row {{{shows} }}"))
        }
        "save" => states(rest, true, line_no, lists),
        "add" if spot.in_click && rest.contains(" to ") => {
            let (columns, table) = rest.rsplit_once(" to ").unwrap_or_default();
            let table = table.trim();
            let Some((_, known)) = page.tables.iter().find(|(name, _)| name == table) else {
                return Err(format!(
                    "line {line_no}: `{table}` is not a table; write `save {table} = table of ...`"
                ));
            };
            let mut given = Vec::new();
            for column in columns.split(',').map(str::trim) {
                match page.lists.iter().find(|(list, _)| list == column) {
                    Some((list, size)) => {
                        given.extend((1..=*size).map(|item| format!("{list}_{item}")))
                    }
                    None => given.push(column.to_string()),
                }
            }
            if &given != known {
                return Err(format!(
                    "line {line_no}: add the table's columns in order: {}",
                    columns_of(known)
                ));
            }
            let fields: Vec<String> = known.iter().map(|c| format!("{c}: {c}")).collect();
            if let Some(click) = page.click.as_mut() {
                click.sets.push((
                    table.to_string(),
                    format!("__append({table}_row {{ {} }})", fields.join(", ")),
                ));
            }
            Ok(String::new())
        }
        "clear" if spot.in_click && page.tables.iter().any(|(name, _)| name == rest) => {
            if let Some(click) = page.click.as_mut() {
                click.sets.push((rest.to_string(), "__empty()".to_string()));
            }
            Ok(String::new())
        }
        _ if spot.in_click => {
            let (target, value) = trimmed.split_once('=').ok_or_else(|| {
                format!("line {line_no}: expected `name = rule(...)` under `when ... is clicked`")
            })?;
            let target = target.trim();
            check_name(target, line_no)?;
            let value = expression(value.trim(), line_no)?;
            if page.click.is_none() {
                return Ok(String::new());
            }
            // `sends = settle(owe)`: item (i-1)*n+j is what person i sends person j.
            if let Some(args) = value.strip_prefix("settle(") {
                let size = args.split(',').count();
                let fits = lists
                    .iter()
                    .any(|(list, n)| list == target && *n == size * size);
                if !fits {
                    return Err(format!(
                        "line {line_no}: `{target}` needs {} items: one per pair of the {size} people",
                        size * size
                    ));
                }
                if !page.settles.contains(&size) {
                    page.settles.push(size);
                }
                let click = page.click.as_mut().expect("checked above");
                for from in 1..=size {
                    for to in 1..=size {
                        click.sets.push((
                            format!("{target}_{}", (from - 1) * size + to),
                            format!("settle_{size}_{from}_{to}({args}"),
                        ));
                    }
                }
                return Ok(String::new());
            }
            let click = page.click.as_mut().expect("checked above");
            // `balances = to_pay(paid, share)`: a list takes a rule's answer per item.
            match (
                lists.iter().find(|(list, _)| list == target),
                value.split_once('('),
            ) {
                (Some((_, size)), Some((rule, args)))
                    if check_name(rule.trim(), line_no).is_ok() =>
                {
                    for item in 1..=*size {
                        click.sets.push((
                            format!("{target}_{item}"),
                            format!("{}_{item}({args}", rule.trim()),
                        ));
                    }
                }
                _ => click.sets.push((target.to_string(), value)),
            }
            Ok(String::new())
        }
        "ask" => {
            let (label, name) = rest
                .rsplit_once(" for ")
                .filter(|(label, _)| label.starts_with('"'))
                .ok_or_else(|| format!("line {line_no}: write `ask \"Label\" for name`"))?;
            let name = name.trim();
            check_name(name, line_no)?;
            let label = quoted(label.trim(), line_no)?;
            if let Some((_, size)) = lists.iter().find(|(list, _)| list == name) {
                let label = &label[1..label.len() - 1];
                return Ok((1..=*size)
                    .map(|item| format!("    input {name}_{item} placeholder \"{label} {item}\";"))
                    .collect::<Vec<_>>()
                    .join(""));
            }
            Ok(format!("    input {name} placeholder {label};"))
        }
        "show" if rest.starts_with('"') => match split_if(rest) {
            Some((text, condition)) => Ok(format!(
                "    when {} show {};",
                expression(condition, line_no)?,
                quoted(text, line_no)?
            )),
            None => Ok(format!("    show {};", quoted(rest, line_no)?)),
        },
        "show" if split_if(rest).is_some() => Err(format!(
            "line {line_no}: only a text in quotes can be shown with `if`, like `show \"Too high\" if total > 100`"
        )),
        "show" => Ok(format!("    show {};", expression(rest, line_no)?)),
        "button" => Err(format!(
            "line {line_no}: write `when \"Label\" is clicked` and the values to set on the lines below"
        )),
        "when" => {
            let label = rest
                .strip_suffix("is clicked")
                .map(str::trim)
                .filter(|label| label.starts_with('"'))
                .ok_or_else(|| format!("line {line_no}: write `when \"Label\" is clicked`"))?;
            page.click = Some(Click {
                label: quoted(label, line_no)?.to_string(),
                indent: spot.indent,
                index: spot.index,
                line_no,
                sets: Vec::new(),
            });
            Ok(String::new())
        }
        _ if trimmed.contains('=') => states(trimmed, false, line_no, lists),
        _ => Err(format!(
            "line {line_no}: expected `save`, `ask`, `show`, `when`, or `name = 0`"
        )),
    }
}

/// Translates `a, b = 0` (with an optional `can be negative`) into states;
/// also returns whether they can be negative.
fn states(
    text: &str,
    persist: bool,
    places: u32,
    line_no: usize,
    lists: &mut Vec<(String, usize)>,
) -> Result<(String, bool), String> {
    let (text, signed) = match text.strip_suffix("can be negative") {
        Some(rest) => (rest.trim_end(), true),
        None => (text, false),
    };
    let (names, initial) = text
        .split_once('=')
        .ok_or_else(|| format!("line {line_no}: expected `name = 0`"))?;
    let initial = initial.trim();
    let text_value = initial.len() >= 2 && initial.starts_with('"') && initial.ends_with('"');
    if text_value && (signed || places > 0) {
        return Err(format!(
            "line {line_no}: a text value cannot be negative or have decimals"
        ));
    }
    let yes_no = matches!(initial, "yes" | "no");
    if yes_no && (signed || places > 0) {
        return Err(format!(
            "line {line_no}: a yes/no value cannot be negative or have decimals"
        ));
    }
    let initial = if text_value {
        initial.to_string()
    } else if yes_no {
        (if initial == "yes" { "true" } else { "false" }).to_string()
    } else if !initial.is_empty() && initial.chars().all(|c| c.is_ascii_digit() || c == '.') {
        scaled_number(initial, places, line_no)?
    } else {
        return Err(format!(
            "line {line_no}: the starting value must be a number, a text in quotes, yes, or no"
        ));
    };
    let ty = if text_value {
        "text"
    } else if yes_no {
        "bool"
    } else if signed {
        "i32"
    } else {
        "number"
    };
    let mut out = String::from("   ");
    for name in names
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        let items: Vec<String> = match list_param(name, line_no)? {
            Some((list, size)) => {
                lists.push((list.to_string(), size));
                (1..=size).map(|item| format!("{list}_{item}")).collect()
            }
            None => {
                check_name(name, line_no)?;
                vec![name.to_string()]
            }
        };
        for name in items {
            out.push_str(&format!(" state {name}: {ty} = {initial};"));
            if persist {
                out.push_str(&format!(" persist {name};"));
            }
        }
    }
    if out.trim().is_empty() {
        return Err(format!("line {line_no}: expected at least one name"));
    }
    Ok((out, signed))
}

/// The words (names and keywords) of an expression, outside quotes.
fn words(text: &str) -> impl Iterator<Item = &str> {
    let mut in_quotes = false;
    text.split(move |c: char| {
        if c == '"' {
            in_quotes = !in_quotes;
        }
        in_quotes || !(c.is_alphanumeric() || c == '_')
    })
    .filter(|word| !word.is_empty())
}

/// Splits `"text" if condition` at an `if` outside the quotes.
fn split_if(text: &str) -> Option<(&str, &str)> {
    let mut in_quotes = false;
    for (index, c) in text.char_indices() {
        match c {
            '"' => in_quotes = !in_quotes,
            ' ' if !in_quotes && text[index..].starts_with(" if ") => {
                return Some((text[..index].trim(), text[index + 4..].trim()));
            }
            _ => {}
        }
    }
    None
}

fn quoted(text: &str, line_no: usize) -> Result<&str, String> {
    if text.len() >= 2 && text.starts_with('"') && text.ends_with('"') {
        Ok(text)
    } else {
        Err(format!(
            "line {line_no}: put the label in quotes, like \"Price\""
        ))
    }
}

/// Records decimal places on rules and page values, and rescales `*` and `/`
/// in decimal rules: with 2 places, `a * b` is `a * b / 100` and `a / b` is
/// `a * 100 / b`. A call to a rule with other places converts the inputs to
/// its places and the answer back (`/` rounds down when places are dropped).
pub fn apply_decimals(module: &mut crate::ast::Module, decimals: &Decimals) -> Result<(), String> {
    let places_of = |name: &str| {
        decimals
            .rules
            .iter()
            .find(|(rule, _)| rule == name)
            .map_or(0, |(_, places)| *places)
    };
    let local: Vec<String> = module.contracts.iter().map(|c| c.name.clone()).collect();
    let labeled: Vec<String> = decimals
        .labels
        .iter()
        .map(|(rule, _)| rule.clone())
        .collect();
    for contract in &mut module.contracts {
        contract.decimals = places_of(&contract.name);
        contract.wide = decimals.wide.contains(&contract.name);
        contract.labels = decimals
            .labels
            .iter()
            .find(|(rule, _)| rule == &contract.name)
            .map(|(_, labels)| labels.clone())
            .unwrap_or_default();
        let scale = 10u32.pow(contract.decimals);
        for expr in contract
            .requires
            .iter_mut()
            .chain(contract.ensures.iter_mut())
        {
            check_calls(expr, &|callee: &str| {
                if labeled.iter().any(|name| name == callee) {
                    return Err(format!(
                        "{}: {callee} answers with text, which only a page can show",
                        contract.name
                    ));
                }
                Ok(())
            })?;
            if scale > 1 {
                *expr = rescale(expr.clone(), scale);
            }
            *expr = convert_calls(expr.clone(), contract.decimals, &|callee: &str| {
                local
                    .iter()
                    .any(|name| name == callee)
                    .then(|| places_of(callee))
            });
        }
    }
    for page in &mut module.pages {
        for state in &mut page.states {
            state.decimals = decimals
                .states
                .iter()
                .find(|(owner, name, _)| owner == &page.name && name == &state.name)
                .map_or(0, |(_, _, places)| *places);
        }
        // `show price * 2` with 2 places is `price * 200 / 100`; literals were
        // already scaled when the line was translated.
        let places: Vec<(String, u32)> = page
            .states
            .iter()
            .map(|state| (state.name.clone(), state.decimals))
            .collect();
        for element in &mut page.elements {
            let (crate::ast::PageElement::ShowExpr { value: expr }
            | crate::ast::PageElement::WhenShow {
                condition: expr, ..
            }) = element
            else {
                continue;
            };
            let used = idents(expr)
                .into_iter()
                .filter_map(|name| places.iter().find(|(state, _)| state == name))
                .map(|(_, places)| *places)
                .max()
                .unwrap_or(0);
            if used > 0 {
                *expr = lift(rescale(expr.clone(), 10u32.pow(used)), used, &places);
            }
        }
    }
    Ok(())
}

fn idents(expr: &SpecExpr) -> Vec<&str> {
    match expr {
        SpecExpr::Ident(name) => vec![name.as_str()],
        SpecExpr::Binary(_, left, right) => {
            let mut names = idents(left);
            names.extend(idents(right));
            names
        }
        SpecExpr::If(condition, then, otherwise) => {
            let mut names = idents(condition);
            names.extend(idents(then));
            names.extend(idents(otherwise));
            names
        }
        SpecExpr::Call(_, args) => args.iter().flat_map(idents).collect(),
        _ => Vec::new(),
    }
}

fn check_calls(expr: &SpecExpr, check: &dyn Fn(&str) -> Result<(), String>) -> Result<(), String> {
    match expr {
        SpecExpr::Call(callee, args) => {
            check(callee)?;
            for arg in args {
                check_calls(arg, check)?;
            }
        }
        SpecExpr::Binary(_, left, right) => {
            check_calls(left, check)?;
            check_calls(right, check)?;
        }
        SpecExpr::If(condition, then, otherwise) => {
            check_calls(condition, check)?;
            check_calls(then, check)?;
            check_calls(otherwise, check)?;
        }
        _ => {}
    }
    Ok(())
}

/// Moves a value stored with `from` decimal places to `to` places.
fn change_places(expr: SpecExpr, from: u32, to: u32) -> SpecExpr {
    let (op, factor) = match from.cmp(&to) {
        std::cmp::Ordering::Equal => return expr,
        std::cmp::Ordering::Less => (BinaryOp::MulWrap, 10u32.pow(to - from)),
        std::cmp::Ordering::Greater => (BinaryOp::Div, 10u32.pow(from - to)),
    };
    SpecExpr::Binary(
        op,
        Box::new(expr),
        Box::new(SpecExpr::Number(factor.into())),
    )
}

/// Wraps calls to rules with other places: inputs go to the callee's places,
/// the answer comes back to `places`. Runs after [`rescale`].
fn convert_calls(expr: SpecExpr, places: u32, places_of: &dyn Fn(&str) -> Option<u32>) -> SpecExpr {
    let boxed = |expr: SpecExpr| Box::new(convert_calls(expr, places, places_of));
    match expr {
        SpecExpr::Call(callee, args) => {
            let other = places_of(&callee).unwrap_or(places);
            let args = args
                .into_iter()
                .map(|arg| change_places(convert_calls(arg, places, places_of), places, other))
                .collect();
            change_places(SpecExpr::Call(callee, args), other, places)
        }
        SpecExpr::Binary(op, left, right) => SpecExpr::Binary(op, boxed(*left), boxed(*right)),
        SpecExpr::If(condition, then, otherwise) => {
            SpecExpr::If(boxed(*condition), boxed(*then), boxed(*otherwise))
        }
        other => other,
    }
}

/// Raises page values with fewer places to `places`. Runs after [`rescale`].
fn lift(expr: SpecExpr, places: u32, of: &[(String, u32)]) -> SpecExpr {
    let boxed = |expr: SpecExpr| Box::new(lift(expr, places, of));
    match expr {
        SpecExpr::Ident(name) => {
            let own = of
                .iter()
                .find(|(state, _)| *state == name)
                .map_or(places, |(_, own)| *own);
            change_places(SpecExpr::Ident(name), own, places)
        }
        SpecExpr::Binary(op, left, right) => SpecExpr::Binary(op, boxed(*left), boxed(*right)),
        SpecExpr::If(condition, then, otherwise) => {
            SpecExpr::If(boxed(*condition), boxed(*then), boxed(*otherwise))
        }
        SpecExpr::Call(callee, args) => SpecExpr::Call(
            callee,
            args.into_iter().map(|arg| lift(arg, places, of)).collect(),
        ),
        other => other,
    }
}

fn rescale(expr: SpecExpr, scale: u32) -> SpecExpr {
    let boxed = |expr: SpecExpr| Box::new(rescale(expr, scale));
    match expr {
        SpecExpr::Binary(BinaryOp::MulWrap, left, right) => SpecExpr::Binary(
            BinaryOp::Div,
            Box::new(SpecExpr::Binary(
                BinaryOp::MulWrap,
                boxed(*left),
                boxed(*right),
            )),
            Box::new(SpecExpr::Number(scale.into())),
        ),
        SpecExpr::Binary(BinaryOp::Div, left, right) => SpecExpr::Binary(
            BinaryOp::Div,
            Box::new(SpecExpr::Binary(
                BinaryOp::MulWrap,
                boxed(*left),
                Box::new(SpecExpr::Number(scale.into())),
            )),
            boxed(*right),
        ),
        SpecExpr::Binary(op, left, right) => SpecExpr::Binary(op, boxed(*left), boxed(*right)),
        SpecExpr::If(condition, then, otherwise) => {
            SpecExpr::If(boxed(*condition), boxed(*then), boxed(*otherwise))
        }
        SpecExpr::Call(callee, args) => SpecExpr::Call(
            callee,
            args.into_iter().map(|arg| rescale(arg, scale)).collect(),
        ),
        other => other,
    }
}

/// Proves that `+`, `-`, `*`, and `/` stay in range: `0..=u32::MAX`, or the
/// i32 range for `can be negative` rules (u64 and i64 `with big numbers`). Facts come from `need` lines and,
/// inside a rule, from that rule's condition (and the failed conditions of the
/// rules above it).
///
/// `known` holds the answer ranges of rules checked earlier in the file, so
/// `double(x) + 1` can use what `double` returns. The answer range of this
/// rule is returned for the rules after it.
pub fn check_ranges(
    contract: &Contract,
    known: &[(String, i128, i128)],
) -> Result<(i128, i128), String> {
    let limits = crate::word_range(contract.return_type == Type::I32, contract.wide);
    let mut facts = Facts {
        limits,
        calls: known,
        bounds: contract
            .params
            .iter()
            .map(|param| (param.name.clone(), limits.0, limits.1))
            .collect(),
        exprs: Vec::new(),
        order: Vec::new(),
    };
    for requirement in &contract.requires {
        facts.learn(requirement, true);
    }
    let mut answer = limits;
    for ensures in &contract.ensures {
        if let Some(value) = ensures.result_equality() {
            answer = range(value, &facts, &contract.name)?;
            // `promise` lines after it may use the answer's range.
            facts
                .bounds
                .push(("result".to_string(), answer.0, answer.1));
        } else {
            range(ensures, &facts, &contract.name)?;
        }
    }
    Ok(answer)
}

/// What is known about the inputs: value bounds and answers of earlier rules.
#[derive(Clone)]
struct Facts<'a> {
    limits: (i128, i128),
    /// Borrowed: a project's every earlier rule, so copying it for each rule
    /// (and each `if` branch) would cost the square of the rule count.
    calls: &'a [(String, i128, i128)],
    bounds: Vec<(String, i128, i128)>,
    /// Bounds on whole expressions, like `need sum(part) >= 1`.
    exprs: Vec<(SpecExpr, i128, i128)>,
    /// `a <= b` (or `<`) between two inputs: `a`'s top follows `b`'s and
    /// `b`'s bottom follows `a`'s. The `bool` marks strict `<`.
    order: Vec<(String, String, bool)>,
}

impl Facts<'_> {
    /// Records what `expr` being `holds` implies.
    fn learn(&mut self, expr: &SpecExpr, holds: bool) {
        let SpecExpr::Binary(op, left, right) = expr else {
            return;
        };
        match (op, holds) {
            (BinaryOp::And, true) | (BinaryOp::Or, false) => {
                self.learn(left, holds);
                self.learn(right, holds);
                return;
            }
            (BinaryOp::And, false) | (BinaryOp::Or, true) => return,
            _ => {}
        }
        let op = if holds {
            op.clone()
        } else {
            negate(op.clone())
        };
        match (left.as_ref(), right.as_ref()) {
            (SpecExpr::Ident(a), SpecExpr::Ident(b)) => {
                match op {
                    BinaryOp::Le | BinaryOp::Lt => {
                        self.order.push((a.clone(), b.clone(), op == BinaryOp::Lt))
                    }
                    BinaryOp::Ge | BinaryOp::Gt => {
                        self.order.push((b.clone(), a.clone(), op == BinaryOp::Gt))
                    }
                    BinaryOp::Eq => {
                        self.order.push((a.clone(), b.clone(), false));
                        self.order.push((b.clone(), a.clone(), false));
                    }
                    _ => {}
                }
                self.propagate();
            }
            (SpecExpr::Ident(name), number) => {
                if let Some(n) = constant(number) {
                    self.bound(name, op, n);
                }
            }
            (number, SpecExpr::Ident(name)) => {
                if let Some(n) = constant(number) {
                    self.bound(name, flip(op), n);
                }
            }
            (expr, number) => {
                if let Some(n) = constant(number) {
                    self.bound_expr(expr, op, n);
                }
            }
        }
    }

    fn bound_expr(&mut self, expr: &SpecExpr, op: BinaryOp, number: i128) {
        let index = match self.exprs.iter().position(|(known, _, _)| known == expr) {
            Some(index) => index,
            None => {
                self.exprs
                    .push((expr.clone(), self.limits.0, self.limits.1));
                self.exprs.len() - 1
            }
        };
        let entry = &mut self.exprs[index];
        match op {
            BinaryOp::Le => entry.2 = entry.2.min(number),
            BinaryOp::Lt => entry.2 = entry.2.min(number - 1),
            BinaryOp::Ge => entry.1 = entry.1.max(number),
            BinaryOp::Gt => entry.1 = entry.1.max(number + 1),
            _ => {}
        }
    }

    fn bound(&mut self, name: &str, op: BinaryOp, number: i128) {
        self.bound_only(name, op, number);
        self.propagate();
    }

    /// Carries bounds along `order` until nothing changes, so `need used <= days`
    /// and `need days <= 31` give `used <= 31` in either order.
    fn propagate(&mut self) {
        // Each pass moves a bound one step along a chain; inputs are few.
        for _ in 0..=self.order.len() {
            let mut changed = false;
            for (a, b, strict) in self.order.clone() {
                let get = |name: &str| {
                    self.bounds
                        .iter()
                        .find(|(p, _, _)| p == name)
                        .map(|e| (e.1, e.2))
                };
                let (Some((a_low, a_high)), Some((b_low, b_high))) = (get(&a), get(&b)) else {
                    continue;
                };
                let gap = i128::from(strict);
                if b_high - gap < a_high {
                    self.bound_only(&a, BinaryOp::Le, b_high - gap);
                    changed = true;
                }
                if a_low + gap > b_low {
                    self.bound_only(&b, BinaryOp::Ge, a_low + gap);
                    changed = true;
                }
            }
            if !changed {
                return;
            }
        }
    }

    fn bound_only(&mut self, name: &str, op: BinaryOp, number: i128) {
        let Some(entry) = self.bounds.iter_mut().find(|(param, _, _)| param == name) else {
            return;
        };
        match op {
            BinaryOp::Le => entry.2 = entry.2.min(number),
            BinaryOp::Lt => entry.2 = entry.2.min(number - 1),
            BinaryOp::Ge => entry.1 = entry.1.max(number),
            BinaryOp::Gt => entry.1 = entry.1.max(number + 1),
            BinaryOp::Eq => {
                entry.1 = entry.1.max(number);
                entry.2 = entry.2.min(number);
            }
            _ => {}
        }
    }
}

struct Block {
    name: String,
    /// Text answers in order of first use; empty for number rules.
    labels: Vec<String>,
    name_line: usize,
    rules: Vec<Rule>,
    /// `name = value` lines, already translated, in order.
    names: Vec<(String, String)>,
    /// `can be negative` rules use signed numbers.
    signed: bool,
    /// `with N decimals` rules scale every number by 10^N.
    decimals: u32,
    /// List inputs (`prices[3]`) and their sizes.
    lists: Vec<(String, usize)>,
    /// `promise` lines, translated: extra facts the answer must always meet.
    promises: Vec<String>,
    /// `hint` lines, translated: lemmas for the Lean proof (issue #215).
    hints: Vec<String>,
}

/// What an expression may use: signed arithmetic and list names.
struct Ctx<'a> {
    signed: bool,
    decimals: u32,
    lists: &'a [(String, usize)],
}

struct Rule {
    index: usize,
    line_no: usize,
    condition: Option<String>,
    value: String,
}

/// Marks a translated text answer (its position in `Block::labels`).
const TEXT_MARK: &str = "#text:";

impl Block {
    fn finish(mut self, out: &mut [String], decimals: &mut Decimals) -> Result<(), String> {
        let texts = self
            .rules
            .iter()
            .filter(|rule| rule.value.starts_with(TEXT_MARK))
            .count();
        if texts > 0 && texts < self.rules.len() {
            let rule = self
                .rules
                .iter()
                .find(|rule| !rule.value.starts_with(TEXT_MARK))
                .map_or(self.name_line, |rule| rule.line_no);
            return Err(format!(
                "line {rule}: give every `->` line a text answer in quotes, or none"
            ));
        }
        for rule in &mut self.rules {
            if let Some(position) = rule.value.strip_prefix(TEXT_MARK) {
                rule.value = position.to_string();
            }
        }
        if !self.labels.is_empty() {
            decimals
                .labels
                .push((self.name.clone(), self.labels.clone()));
        }
        let Some(last) = self.rules.last() else {
            return Err(format!(
                "line {}: add an answer line, like `always -> value`",
                self.name_line
            ));
        };
        if last.condition.is_some() {
            return Err(format!(
                "line {}: the last line must be `else -> value` (used when no line above matches)",
                last.line_no
            ));
        }
        if let Some(rule) = self.rules[..self.rules.len() - 1]
            .iter()
            .find(|rule| rule.condition.is_none())
        {
            return Err(format!(
                "line {}: the `else` or `always` line must be the last line",
                rule.line_no
            ));
        }
        let mut chain = last.value.clone();
        for rule in self.rules[..self.rules.len() - 1].iter().rev() {
            let condition = rule.condition.as_deref().unwrap_or_default();
            chain = format!("if {condition} {{ {} }} else {{ {chain} }}", rule.value);
        }
        let mut size = None;
        for rule in &self.rules {
            let text = format!(
                "{} {}",
                rule.condition.as_deref().unwrap_or_default(),
                rule.value
            );
            if let Some(n) = item_size(&text, &self.lists, rule.line_no)? {
                if size.is_some_and(|size| size != n) {
                    return Err(format!(
                        "line {}: lists calculated together must have the same size",
                        rule.line_no
                    ));
                }
                size = Some(n);
            }
        }
        let promises: String = self
            .promises
            .iter()
            .map(|p| format!(" ensures {p};"))
            .chain(self.hints.iter().map(|h| format!(" hint {h};")))
            .collect();
        let Some(size) = size else {
            out[last.index] = format!("    ensures result == ({chain});{promises} }}");
            return Ok(());
        };
        if !promises.is_empty() {
            // shortcut: promises only on rules with one answer; add per-item when needed.
            return Err(format!(
                "line {}: `promise` works only in a rule with one answer, not a list",
                self.name_line
            ));
        }
        // An answer per item: rule `name` becomes `name_1` .. `name_N`, each
        // with the same inputs and `need` lines.
        let head = self.name_line - 1;
        let header = out[head].clone();
        let needs: Vec<String> = out[head + 1..last.index]
            .iter()
            .filter(|line| !line.is_empty())
            .cloned()
            .collect();
        let contract = |item: usize| {
            header.replacen(
                &format!("contract {}(", self.name),
                &format!("contract {}_{item}(", self.name),
                1,
            )
        };
        out[head] = contract(1);
        let mut last_line = format!(
            "    ensures result == ({}); }}",
            pick_item(&chain, &self.lists, 1)
        );
        for item in 2..=size {
            last_line.push_str(&format!(
                " {} {} ensures result == ({}); }}",
                contract(item),
                needs.join(" "),
                pick_item(&chain, &self.lists, item)
            ));
        }
        out[last.index] = last_line;
        let places = decimals
            .rules
            .iter()
            .find(|(rule, _)| rule == &self.name)
            .map(|(_, p)| *p);
        let labels = decimals
            .labels
            .iter()
            .find(|(rule, _)| rule == &self.name)
            .map(|(_, l)| l.clone());
        for item in 1..=size {
            let name = format!("{}_{item}", self.name);
            if let Some(places) = places {
                decimals.rules.push((name.clone(), places));
            }
            if let Some(labels) = labels.clone() {
                decimals.labels.push((name, labels));
            }
        }
        Ok(())
    }
}

pub fn strip_comment(line: &str) -> &str {
    let mut in_quotes = false;
    for (index, c) in line.char_indices() {
        match c {
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return &line[..index],
            _ => {}
        }
    }
    line
}

struct Header {
    rule: String,
    text: String,
    signed: bool,
    wide: bool,
    decimals: u32,
    lists: Vec<(String, usize)>,
}

/// Parses `name(a, b)`, `name(prices[3])`, `name(a, b) can be negative`, and
/// `name(a, b) with 2 decimals`, and `name(a, b) with big numbers`.
fn header(line: &str, line_no: usize) -> Result<Header, String> {
    // Hidden `need`s for choice inputs (`crate::types`).
    let (line, needs) = match line.split_once(crate::types::NEED_MARK) {
        Some((line, needs)) => (
            line.trim_end(),
            needs.split(crate::types::NEED_MARK).collect(),
        ),
        None => (line, Vec::new()),
    };
    let needs: String = needs
        .iter()
        .map(|n| format!(" requires {};", n.trim()))
        .collect();
    let (line, decimals) = strip_decimals(line, line_no)?;
    let (line, wide) = match line.strip_suffix("with big numbers") {
        Some(rest) => (rest.trim_end(), true),
        None => (line, false),
    };
    if wide && decimals > 0 {
        // shortcut: decimals scale by 10^N in u32; allow both once scaling is 64-bit.
        return Err(format!(
            "line {line_no}: a rule cannot have both `with big numbers` and decimals yet"
        ));
    }
    let (line, signed) = match line.strip_suffix("can be negative") {
        Some(rest) => (rest.trim_end(), true),
        None => (line, false),
    };
    let (name, rest) = line
        .split_once('(')
        .ok_or_else(|| format!("line {line_no}: expected a name like `price(a, b)`"))?;
    let params = rest.trim().strip_suffix(')').ok_or_else(|| {
        format!("line {line_no}: expected `)` at the end of the name line (or `) can be negative`)")
    })?;
    let name = name.trim();
    check_name(name, line_no)?;
    let ty = if signed { "i32" } else { "u32" };
    let mut typed = Vec::new();
    let mut lists = Vec::new();
    for param in params.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        match list_param(param, line_no)? {
            Some((list, size)) => {
                for item in 1..=size {
                    typed.push(format!("{list}_{item}: {ty}"));
                }
                lists.push((list.to_string(), size));
            }
            None => {
                check_name(param, line_no)?;
                typed.push(format!("{param}: {ty}"));
            }
        }
    }
    Ok(Header {
        rule: name.to_string(),
        text: format!(
            "export contract {name}({}) -> {ty} {{{needs}",
            typed.join(", ")
        ),
        signed,
        wide,
        decimals,
        lists,
    })
}

/// The most decimal places a number may have.
const MAX_DECIMALS: u32 = 6;

/// Strips a trailing `with 2 decimals` (or `with 1 decimal`).
fn strip_decimals(line: &str, line_no: usize) -> Result<(&str, u32), String> {
    let Some(rest) = line
        .strip_suffix("decimals")
        .or_else(|| line.strip_suffix("decimal"))
    else {
        return Ok((line, 0));
    };
    let Some((before, places)) = rest.trim_end().rsplit_once(" with ") else {
        return Ok((line, 0));
    };
    let places = places
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|places| (1..=MAX_DECIMALS).contains(places))
        .ok_or_else(|| {
            format!("line {line_no}: write `with 2 decimals` with 1 to {MAX_DECIMALS} places")
        })?;
    Ok((before.trim_end(), places))
}

/// Reads `12.5` as a whole number times 10^decimals (`1250` for 2 places).
fn scaled_number(text: &str, decimals: u32, line_no: usize) -> Result<String, String> {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    if fraction.len() > decimals as usize {
        return Err(if decimals == 0 {
            format!("line {line_no}: `{text}` has decimals; add `with 2 decimals` to the name line")
        } else {
            format!("line {line_no}: `{text}` has more than {decimals} decimal places")
        });
    }
    if whole.is_empty() || (text.contains('.') && fraction.is_empty()) {
        return Err(format!("line {line_no}: `{text}` is not a number"));
    }
    let digits = format!("{whole}{fraction:0<width$}", width = decimals as usize);
    let value = digits
        .parse::<u64>()
        .map_err(|_| format!("line {line_no}: `{text}` is too large"))?;
    if decimals > 0 && value > u64::from(u32::MAX) {
        return Err(format!("line {line_no}: `{text}` is too large"));
    }
    Ok(value.to_string())
}

/// Reads `prices[3]` as a list of three values.
fn list_param(text: &str, line_no: usize) -> Result<Option<(&str, usize)>, String> {
    let Some((name, size)) = text.split_once('[') else {
        return Ok(None);
    };
    let name = name.trim();
    check_name(name, line_no)?;
    let size = size
        .strip_suffix(']')
        .and_then(|size| size.trim().parse::<usize>().ok())
        .filter(|size| (1..=MAX_LIST).contains(size))
        .ok_or_else(|| {
            format!("line {line_no}: write a list as `{name}[3]` with a size from 1 to {MAX_LIST}")
        })?;
    Ok(Some((name, size)))
}

/// The largest list size; each item becomes one input.
const MAX_LIST: usize = 16;

pub(crate) fn check_name(name: &str, line_no: usize) -> Result<(), String> {
    // Generated code uses `_` names for its own variables (e.g. `_a0`, `_n`).
    if name.starts_with('_') {
        return Err(format!(
            "line {line_no}: `{name}` cannot start with `_`; choose another name"
        ));
    }
    match Lexer::new(name).next_token() {
        Ok(Token::Ident(ident)) if ident == name => Ok(()),
        Ok(Token::Ident(_)) | Err(_) => {
            Err(format!("line {line_no}: `{name}` is not a valid name"))
        }
        Ok(_) => Err(format!(
            "line {line_no}: `{name}` is a reserved word; choose another name"
        )),
    }
}

/// Rewrites simple operators to contract operators.
fn expression(text: &str, line_no: usize, ctx: &Ctx) -> Result<String, String> {
    if text.is_empty() {
        return Err(format!("line {line_no}: missing value"));
    }
    if text.len() > MAX_EXPRESSION_TEXT {
        return Err(too_long(line_no));
    }
    let depth = paren_depth(text, line_no)?;
    if depth > 0 {
        return Err(format!("line {line_no}: a `(` is not closed; add `)`"));
    }
    let text = rewrite_lists(text, ctx.lists, None, line_no)?.0;
    let text = expand_round(&text, ctx.signed, ctx.decimals, line_no)?;
    let text = expand_up(&text, ctx.signed, ctx.decimals, line_no)?;
    let text = expand_negatives(&text, ctx.signed, line_no, 0)?;
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        let next = chars.get(index + 1).copied();
        match c {
            '+' | '*' => {
                out.push(c);
                out.push('%');
            }
            '-' if ctx.signed => out.push_str("-%"),
            '-' => out.push_str("-!"),
            '"' => {
                let close = chars[index + 1..]
                    .iter()
                    .position(|&c| c == '"')
                    .ok_or_else(|| format!("line {line_no}: a `\"` is not closed"))?;
                out.extend(&chars[index..=index + 1 + close]);
                index += 1 + close;
            }
            '!' if next == Some('=') => {
                return Err(format!("line {line_no}: use `is not` to compare"));
            }
            '<' | '>' if next == Some('=') => {
                out.push(c);
                out.push('=');
                index += 1;
            }
            '=' => {
                return Err(format!(
                    "line {line_no}: use `is` to compare (`=` only sets values on pages)"
                ));
            }
            c if c.is_ascii_digit() => {
                let start = index;
                while index + 1 < chars.len()
                    && (chars[index + 1].is_ascii_digit() || chars[index + 1] == '.')
                {
                    index += 1;
                }
                let number: String = chars[start..=index].iter().collect();
                out.push_str(&scaled_number(&number, ctx.decimals, line_no)?);
            }
            '{' | '}' | ';' | '%' | '&' | '|' | '^' => {
                return Err(format!("line {line_no}: `{c}` is not allowed here"));
            }
            c if c.is_alphabetic() || c == '_' => {
                let start = index;
                while index + 1 < chars.len()
                    && (chars[index + 1].is_alphanumeric() || chars[index + 1] == '_')
                {
                    index += 1;
                }
                let word: String = chars[start..=index].iter().collect();
                match word.as_str() {
                    "and" => out.push_str("&&"),
                    "mod" => out.push('%'),
                    "or" => out.push_str("||"),
                    "is" => {
                        let rest: String = chars[index + 1..].iter().collect();
                        let after = rest.trim_start();
                        let skip = rest.len() - after.len();
                        if after.starts_with("not")
                            && !after[3..]
                                .chars()
                                .next()
                                .is_some_and(|c| c.is_alphanumeric() || c == '_')
                        {
                            out.push_str("!=");
                            index += skip + 3;
                        } else {
                            out.push_str("==");
                        }
                    }
                    "not" => {
                        return Err(format!("line {line_no}: write `is not` to compare"));
                    }
                    _ => out.push_str(&word),
                }
            }
            _ => out.push(c),
        }
        index += 1;
    }
    expand_min_max(&out, line_no, 0)
}

/// Rewrites a minus sign in front of a value (`-5`, `-x`, `-(a + b)`) into
/// `(0 - value)`. Only rules that can be negative allow it.
fn expand_negatives(
    text: &str,
    signed: bool,
    line_no: usize,
    nesting: usize,
) -> Result<String, String> {
    let chars: Vec<char> = text.chars().collect();
    negatives_in(&chars, signed, line_no, nesting)
}

/// [`expand_negatives`] on borrowed characters, so nested `-(...)` do not
/// copy the rest of the text at each level.
fn negatives_in(
    chars: &[char],
    signed: bool,
    line_no: usize,
    nesting: usize,
) -> Result<String, String> {
    // Each `-(...)` becomes `(0 - (...))`, one level deeper.
    if nesting > MAX_EXPR_DEPTH {
        return Err(nested_too_deeply(line_no));
    }
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if c != '-' || !starts_value(&out) {
            out.push(c);
            index += 1;
            continue;
        }
        if !signed {
            return Err(format!(
                "line {line_no}: negative numbers need `can be negative` on the name line"
            ));
        }
        let mut start = index + 1;
        while start < chars.len() && chars[start] == ' ' {
            start += 1;
        }
        let mut end = start;
        if end < chars.len() && (chars[end].is_alphanumeric() || chars[end] == '_') {
            while end < chars.len()
                && (chars[end].is_alphanumeric() || chars[end] == '_' || chars[end] == '.')
            {
                end += 1;
            }
        }
        if end < chars.len() && chars[end] == '(' {
            let mut depth = 0;
            while end < chars.len() {
                depth += match chars[end] {
                    '(' => 1,
                    ')' => -1,
                    _ => 0,
                };
                end += 1;
                if depth == 0 {
                    break;
                }
            }
        }
        if end == start {
            return Err(format!("line {line_no}: expected a value after `-`"));
        }
        out.push_str(&format!(
            "(0 - {})",
            negatives_in(&chars[start..end], signed, line_no, nesting + 1)?
        ));
        index = end;
    }
    Ok(out)
}

/// True when a `-` here starts a value instead of subtracting.
fn starts_value(before: &str) -> bool {
    let before = before.trim_end();
    let word = before
        .rsplit(|c: char| !(c.is_alphanumeric() || c == '_'))
        .next()
        .unwrap_or_default();
    match before.chars().last() {
        None => true,
        Some('(' | ',' | '+' | '-' | '*' | '/' | '<' | '>' | '=') => true,
        Some(_) => matches!(word, "and" | "or" | "is" | "not" | "mod"),
    }
}

/// Rewrites list uses: `sum(p)`, `min(p)`, `max(p)`, `count(p)`, `p[2]`, and
/// a bare `p` (all items as call arguments, or item `each` when given).
/// Also reports whether a bare list name was seen.
fn rewrite_lists(
    text: &str,
    lists: &[(String, usize)],
    each: Option<usize>,
    line_no: usize,
) -> Result<(String, bool), String> {
    if lists.is_empty() {
        return Ok((text.to_string(), false));
    }
    let size_of = |name: &str| lists.iter().find(|(list, _)| list == name).map(|(_, n)| *n);
    let items =
        |name: &str, n: usize| -> Vec<String> { (1..=n).map(|i| format!("{name}_{i}")).collect() };
    let mut out = String::new();
    let mut bare = false;
    let mut rest = text;
    while let Some(start) = rest.find(|c: char| c.is_alphanumeric() || c == '_') {
        out.push_str(&rest[..start]);
        let after = &rest[start..];
        let end = after
            .find(|c: char| !(c.is_alphanumeric() || c == '_'))
            .unwrap_or(after.len());
        let word = &after[..end];
        let tail = &after[end..];
        // `sum(prices)` and friends take a whole list.
        if matches!(word, "sum" | "min" | "max" | "count")
            && let Some(inner) = tail.trim_start().strip_prefix('(')
            && let Some(close) = inner.find(')')
            && let Some(n) = size_of(inner[..close].trim())
        {
            let list = inner[..close].trim();
            let names = items(list, n);
            let value = match word {
                "sum" => format!("({})", names.join(" + ")),
                "count" => n.to_string(),
                _ => names
                    .iter()
                    .rev()
                    .cloned()
                    .reduce(|acc, name| format!("{word}({name}, {acc})"))
                    .unwrap_or_default(),
            };
            out.push_str(&value);
            rest = &inner[close + 1..];
            continue;
        }
        let Some(n) = size_of(word) else {
            out.push_str(word);
            rest = tail;
            continue;
        };
        if let Some(index) = tail.strip_prefix('[') {
            let close = index
                .find(']')
                .ok_or_else(|| format!("line {line_no}: `[` needs a closing `]`"))?;
            let item = index[..close]
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|item| (1..=n).contains(item))
                .ok_or_else(|| {
                    format!("line {line_no}: `{word}` has items 1 to {n}; write `{word}[1]`")
                })?;
            out.push_str(&format!("{word}_{item}"));
            rest = &index[close + 1..];
            continue;
        }
        bare = true;
        match each {
            Some(item) if item <= n => out.push_str(&format!("{word}_{item}")),
            Some(_) => {
                return Err(format!(
                    "line {line_no}: lists in one `need` line must have the same size"
                ));
            }
            // A whole list passed to another rule fills its list input;
            // anywhere else it means "for each item" (see `ITEM`).
            None if passes_whole(&out, tail) => out.push_str(&items(word, n).join(", ")),
            None => out.push_str(&format!("{word}{ITEM}")),
        }
        rest = tail;
    }
    out.push_str(rest);
    Ok((out, bare))
}

/// The largest balance `settle` takes, plus or minus.
const SETTLE_LIMIT: u32 = 100_000_000;

/// Most people `settle` takes: sums of up to this many balances of
/// SETTLE_LIMIT stay inside i32, as the Lean proof (infinite integers) assumes.
pub const SETTLE_MAX: usize = 21;

/// Functions `settle_N_i_j`: how much person `i` sends person `j` so every
/// balance (`o_k`, positive = still owes) reaches 0. People who owe pay in
/// order, people owed are paid in order: debtor `i` covers the stretch of
/// total debt from D(i-1) to D(i), creditor `j` the stretch from C(j-1) to
/// C(j), and `i` sends `j` the overlap. Nobody pays more than they owe, and
/// there are at most N - 1 transfers.
fn settle_rules(size: usize) -> String {
    let params: Vec<String> = (1..=size).map(|k| format!("o_{k}: i32")).collect();
    let mut needs: Vec<String> = (1..=size)
        .map(|k| format!("requires o_{k} >= (0 -% {SETTLE_LIMIT}) && o_{k} <= {SETTLE_LIMIT};"))
        .collect();
    // Balances must cancel, or no transfers bring every balance to 0.
    let sum: Vec<String> = (1..=size).map(|k| format!("o_{k}")).collect();
    needs.push(format!("requires ({}) == 0;", sum.join(" +% ")));
    let min = |a: &str, b: &str| format!("(if {a} <= {b} {{ {a} }} else {{ {b} }})");
    let max = |a: &str, b: &str| format!("(if {a} >= {b} {{ {a} }} else {{ {b} }})");
    let total = |upto: usize, owes: bool| -> String {
        if upto == 0 {
            return "0".to_string();
        }
        let parts: Vec<String> = (1..=upto)
            .map(|k| {
                if owes {
                    format!("(if o_{k} > 0 {{ o_{k} }} else {{ 0 }})")
                } else {
                    format!("(if o_{k} < 0 {{ 0 -% o_{k} }} else {{ 0 }})")
                }
            })
            .collect();
        format!("({})", parts.join(" +% "))
    };
    let mut out = String::new();
    for from in 1..=size {
        for to in 1..=size {
            let covered = min(&total(from, true), &total(to, false));
            // Numbers never come first in a comparison, so it stays signed.
            let before = match (from, to) {
                (1, 1) => None,
                (1, _) => Some(total(to - 1, false)),
                (_, 1) => Some(total(from - 1, true)),
                _ => Some(max(&total(from - 1, true), &total(to - 1, false))),
            };
            let overlap = match before {
                None => covered,
                Some(before) => format!("{covered} -% {before}"),
            };
            let amount = format!("(if ({overlap}) > 0 {{ {overlap} }} else {{ 0 }})");
            // Z3 checks only ranges here; proofs/lean/Settle.lean proves this
            // formula (`t` there) brings every balance to 0, given the sum check.
            out.push_str(&format!(
                // The grammar needs one `ensures`; this one costs Z3 nothing.
                " export fn settle_{size}_{from}_{to}({}) -> i32 {{ {} return {}; ensures result == result; }}",
                params.join(", "),
                needs.join(" "),
                amount
            ));
        }
    }
    out
}

/// `paid_1, paid_2, amount` with each list written once: `paid, amount`.
fn columns_of(columns: &[String]) -> String {
    let mut out: Vec<String> = Vec::new();
    for column in columns {
        let base = column
            .rsplit_once('_')
            .filter(|(_, item)| item.parse::<usize>().is_ok())
            .map_or(column.as_str(), |(base, _)| base);
        if !out.iter().any(|known| known == base) {
            out.push(base.to_string());
        }
    }
    out.join(", ")
}

/// Marks a list used item by item (`share - paid`); a rule whose answer uses
/// one becomes one rule per item, with the mark replaced by `_1`, `_2`, ...
const ITEM: &str = "_0";

/// True when a list name stands alone as an argument of a rule call
/// (`total(prices)`), not of `min`, `max`, `up`, or `round`.
fn passes_whole(before: &str, after: &str) -> bool {
    let prev = before.trim_end().chars().last();
    let next = after.trim_start().chars().next();
    if !matches!(prev, Some('(' | ',')) || !matches!(next, Some(')' | ',')) {
        return false;
    }
    let mut depth = 0;
    for (index, c) in before.char_indices().rev() {
        match c {
            ')' => depth += 1,
            '(' if depth > 0 => depth -= 1,
            '(' => {
                let name = before[..index]
                    .trim_end()
                    .rsplit(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .next()
                    .unwrap_or_default();
                return !name.is_empty() && !matches!(name, "min" | "max" | "up" | "round");
            }
            _ => {}
        }
    }
    false
}

/// Replaces each `list_0` mark with item `item` of that list.
fn pick_item(text: &str, lists: &[(String, usize)], item: usize) -> String {
    let marked: Vec<(String, String)> = lists
        .iter()
        .map(|(list, _)| (format!("{list}{ITEM}"), format!("{list}_{item}")))
        .collect();
    substitute(text, &marked)
}

/// The size of the lists a translated line uses item by item, if any.
fn item_size(
    text: &str,
    lists: &[(String, usize)],
    line_no: usize,
) -> Result<Option<usize>, String> {
    let mut size = None;
    for (list, n) in lists {
        if substitute(text, &[(format!("{list}{ITEM}"), String::new())]) != text {
            if size.is_some_and(|size| size != *n) {
                return Err(format!(
                    "line {line_no}: lists calculated together must have the same size"
                ));
            }
            size = Some(*n);
        }
    }
    Ok(size)
}

/// `need prices <= 100` holds for every item: one condition per item.
fn each_item(condition: &str, lists: &[(String, usize)], line_no: usize) -> Result<String, String> {
    let (_, bare) = rewrite_lists(condition, lists, Some(0), line_no).unwrap_or_default();
    if !bare {
        return Ok(condition.to_string());
    }
    let size = lists.iter().map(|(_, n)| *n).max().unwrap_or(1);
    let mut parts = Vec::new();
    for item in 1..=size {
        let (part, _) = rewrite_lists(condition, lists, Some(item), line_no)?;
        parts.push(format!("({part})"));
    }
    Ok(parts.join(" and "))
}

/// Rewrites `round(a / b)` into `(a + b / 2) / b` (rounds half up). With
/// decimals or negatives it rounds the last place from twice the quotient,
/// `d = 2 * a / b`: `(d + 1) / 2`, or `(d + sign(d)) / 2` (half away from 0),
/// where 1 is one unit of the last decimal place.
fn expand_round(text: &str, signed: bool, decimals: u32, line_no: usize) -> Result<String, String> {
    expand_division(text, "round", line_no, &|top, bottom| {
        Ok(if !signed && decimals == 0 {
            format!("((({top}) + ({bottom}) / 2) / ({bottom}))")
        } else {
            let unit = if decimals == 0 {
                "1".to_string()
            } else {
                format!("0.{}1", "0".repeat(decimals as usize - 1))
            };
            let twice = format!("(2 * ({top}) / ({bottom}))");
            if signed {
                format!("(({twice} + max(-{unit}, min({unit}, {twice}))) / 2)")
            } else {
                format!("(({twice} + {unit}) / 2)")
            }
        })
    })
}

/// Rewrites `up(a / b)` into `(a + b - 1) / b` (rounds up).
fn expand_up(text: &str, signed: bool, decimals: u32, line_no: usize) -> Result<String, String> {
    expand_division(text, "up", line_no, &|top, bottom| {
        if signed || decimals > 0 {
            // shortcut: whole numbers that cannot be negative only; add the other forms when a rule needs them.
            return Err(format!(
                "line {line_no}: up works only in rules without `can be negative` or decimals"
            ));
        }
        Ok(format!("((({top}) + ({bottom}) - 1) / ({bottom}))"))
    })
}

/// Replaces each `name(a / b)` with `rewrite(a, b)`, innermost calls first.
fn expand_division(
    text: &str,
    name: &str,
    line_no: usize,
    rewrite: &dyn Fn(&str, &str) -> Result<String, String>,
) -> Result<String, String> {
    divisions_within(text, name, line_no, rewrite, 0)
}

/// [`expand_division`] for `text` inside `nesting` calls. A rewrite writes
/// a part twice (`b` in `(a + b / 2) / b`), so nested calls double the text:
/// each result is checked against [`MAX_EXPRESSION_TEXT`] as it is built.
fn divisions_within(
    text: &str,
    name: &str,
    line_no: usize,
    rewrite: &dyn Fn(&str, &str) -> Result<String, String>,
    nesting: usize,
) -> Result<String, String> {
    if nesting > MAX_EXPR_DEPTH {
        return Err(nested_too_deeply(line_no));
    }
    // Calls side by side are handled in this loop, not by recursing on the
    // rest of the text, so only nesting deepens the stack.
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = find_word_call(rest, name) {
        let (written, call) = rewrite_one_division(rest, start, name, line_no, rewrite, nesting)?;
        out.push_str(&rest[..start]);
        out.push_str(&written);
        if out.len() > MAX_EXPRESSION_TEXT {
            return Err(too_long(line_no));
        }
        rest = &rest[call..];
    }
    out.push_str(rest);
    if out.len() > MAX_EXPRESSION_TEXT {
        return Err(too_long(line_no));
    }
    Ok(out)
}

/// Rewrites the call at `start` in `text`: the rewritten call, and the
/// index just past its `)`.
fn rewrite_one_division(
    text: &str,
    start: usize,
    name: &str,
    line_no: usize,
    rewrite: &dyn Fn(&str, &str) -> Result<String, String>,
    nesting: usize,
) -> Result<(String, usize), String> {
    let open = start + text[start..].find('(').unwrap_or_default();
    let mut depth = 0;
    let mut close = None;
    let mut slash = None;
    for (index, c) in text.char_indices().skip(open) {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(index);
                    break;
                }
            }
            '/' if depth == 1 => slash = Some(index),
            _ => {}
        }
    }
    let (Some(close), Some(slash)) = (close, slash) else {
        return Err(format!(
            "line {line_no}: {name} takes a division, like `{name}(price / 3)`"
        ));
    };
    let top = divisions_within(
        text[open + 1..slash].trim(),
        name,
        line_no,
        rewrite,
        nesting + 1,
    )?;
    let bottom = divisions_within(
        text[slash + 1..close].trim(),
        name,
        line_no,
        rewrite,
        nesting + 1,
    )?;
    Ok((rewrite(&top, &bottom)?, close + 1))
}

/// Finds `name(` where `name` starts a word.
fn find_word_call(text: &str, name: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    (0..text.len()).find(|&index| {
        text[index..].starts_with(name)
            && (index == 0
                || !(bytes[index - 1].is_ascii_alphanumeric() || bytes[index - 1] == b'_'))
            && text[index + name.len()..].trim_start().starts_with('(')
    })
}

/// `min` and `max` nested deeper than this always pass
/// [`MAX_EXPRESSION_TEXT`]: each level writes the one inside it twice.
const MAX_MIN_MAX_NESTING: usize = 16;

/// Rewrites `min(a, b)` and `max(a, b)` into conditionals. `nesting` is how
/// many calls `text` sits inside.
fn expand_min_max(text: &str, line_no: usize, nesting: usize) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(position) = find_call(rest) {
        let (before, call) = rest.split_at(position);
        out.push_str(before);
        let comparison = if call.starts_with("min") { "<=" } else { ">=" };
        let open = call.find('(').unwrap_or_default();
        let mut depth = 0;
        let mut close = None;
        let mut comma = None;
        for (index, c) in call.char_indices().skip(open) {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(index);
                        break;
                    }
                }
                ',' if depth == 1 => {
                    if comma.is_some() {
                        return Err(format!("line {line_no}: min and max take two values"));
                    }
                    comma = Some(index);
                }
                _ => {}
            }
        }
        let (Some(close), Some(comma)) = (close, comma) else {
            return Err(format!(
                "line {line_no}: min and max take two values, like `min(a, b)`"
            ));
        };
        // 2^17 copies of even a one-letter argument pass the limit: stop
        // before descending further, which would rescan the text per level.
        if nesting >= MAX_MIN_MAX_NESTING {
            return Err(too_long(line_no));
        }
        let first = expand_min_max(call[open + 1..comma].trim(), line_no, nesting + 1)?;
        let second = expand_min_max(call[comma + 1..close].trim(), line_no, nesting + 1)?;
        // Each argument is written twice, so nested calls double the text.
        if out.len() + 2 * (first.len() + second.len()) > MAX_EXPRESSION_TEXT {
            return Err(too_long(line_no));
        }
        out.push_str(&format!(
            "(if {first} {comparison} {second} {{ {first} }} else {{ {second} }})"
        ));
        rest = &call[close + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Finds `min(` or `max(` that starts a word.
fn find_call(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    (0..text.len()).find(|&index| {
        (text[index..].starts_with("min") || text[index..].starts_with("max"))
            && (index == 0
                || !(bytes[index - 1].is_ascii_alphanumeric() || bytes[index - 1] == b'_'))
            && text[index + 3..].trim_start().starts_with('(')
    })
}

/// The value of a number expression such as `0 - 5` (a written `-5`).
fn constant(expr: &SpecExpr) -> Option<i128> {
    match expr {
        SpecExpr::Number(n) => Some(i128::from(*n)),
        SpecExpr::Binary(BinaryOp::SubWrap | BinaryOp::SubChecked, left, right) => {
            Some(constant(left)? - constant(right)?)
        }
        SpecExpr::Binary(BinaryOp::AddWrap, left, right) => {
            Some(constant(left)? + constant(right)?)
        }
        SpecExpr::Binary(BinaryOp::MulWrap, left, right) => {
            constant(left)?.checked_mul(constant(right)?)
        }
        SpecExpr::Binary(BinaryOp::Div, left, right) => {
            constant(left)?.checked_div(constant(right)?)
        }
        _ => None,
    }
}

fn negate(op: BinaryOp) -> BinaryOp {
    match op {
        BinaryOp::Lt => BinaryOp::Ge,
        BinaryOp::Le => BinaryOp::Gt,
        BinaryOp::Gt => BinaryOp::Le,
        BinaryOp::Ge => BinaryOp::Lt,
        BinaryOp::Eq => BinaryOp::Ne,
        BinaryOp::Ne => BinaryOp::Eq,
        other => other,
    }
}

fn flip(op: BinaryOp) -> BinaryOp {
    match op {
        BinaryOp::Lt => BinaryOp::Gt,
        BinaryOp::Le => BinaryOp::Ge,
        BinaryOp::Gt => BinaryOp::Lt,
        BinaryOp::Ge => BinaryOp::Le,
        other => other,
    }
}

fn range(expr: &SpecExpr, facts: &Facts, name: &str) -> Result<(i128, i128), String> {
    let (min, max) = facts.limits;
    let fits = |low: i128, high: i128, op: &str| {
        if low < min || high > max {
            Err(out_of_range(name, op, expr, facts))
        } else {
            Ok((low, high))
        }
    };
    Ok(match expr {
        SpecExpr::Number(n) => (i128::from(*n), i128::from(*n)),
        SpecExpr::Ident(ident) => facts
            .bounds
            .iter()
            .find(|(param, _, _)| param == ident)
            .map_or((min, max), |(_, low, high)| (*low, *high)),
        SpecExpr::Call(callee, args) => {
            for arg in args {
                range(arg, facts, name)?;
            }
            facts
                .calls
                .iter()
                .find(|(rule, _, _)| rule == callee)
                .map_or((min, max), |(_, low, high)| (*low, *high))
        }
        SpecExpr::If(condition, then, otherwise) => {
            range(condition, facts, name)?;
            let mut when_true = facts.clone();
            when_true.learn(condition, true);
            let mut when_false = facts.clone();
            when_false.learn(condition, false);
            let (a_low, a_high) = range(then, &when_true, name)?;
            let (b_low, b_high) = range(otherwise, &when_false, name)?;
            (a_low.min(b_low), a_high.max(b_high))
        }
        SpecExpr::Binary(op, left, right) => {
            let (l_low, l_high) = range(left, facts, name)?;
            let (r_low, r_high) = range(right, facts, name)?;
            let known = |(low, high): (i128, i128), side: &SpecExpr| {
                facts
                    .exprs
                    .iter()
                    .find(|(expr, _, _)| expr == side)
                    .map_or((low, high), |(_, l, h)| (low.max(*l), high.min(*h)))
            };
            let (l_low, l_high) = known((l_low, l_high), left);
            let (r_low, r_high) = known((r_low, r_high), right);
            match op {
                BinaryOp::AddWrap => fits(l_low + r_low, l_high + r_high, "+")?,
                BinaryOp::SubWrap => fits(l_low - r_high, l_high - r_low, "-")?,
                BinaryOp::MulWrap => {
                    // Bounds stay within ±2^64, so products fit in i128.
                    let corners = [
                        l_low * r_low,
                        l_low * r_high,
                        l_high * r_low,
                        l_high * r_high,
                    ];
                    let low = corners.iter().min().copied().unwrap_or_default();
                    let high = corners.iter().max().copied().unwrap_or_default();
                    if low < min || high > max {
                        return Err(out_of_range(name, "*", expr, facts));
                    }
                    (low, high)
                }
                BinaryOp::Div | BinaryOp::Rem if min < 0 && (r_low > 0 || r_high < 0) => {
                    if *op == BinaryOp::Rem {
                        let m = r_low.abs().max(r_high.abs()) - 1;
                        let low = if l_low < 0 { l_low.max(-m) } else { 0 };
                        let high = if l_high > 0 { l_high.min(m) } else { 0 };
                        (low, high)
                    } else {
                        let corners = [
                            l_low / r_low,
                            l_low / r_high,
                            l_high / r_low,
                            l_high / r_high,
                        ];
                        let low = corners.iter().min().copied().unwrap_or_default();
                        let high = corners.iter().max().copied().unwrap_or_default();
                        fits(low, high, "/")?
                    }
                }
                BinaryOp::Div | BinaryOp::Rem if r_low <= 0 => {
                    let op = if *op == BinaryOp::Div { "/" } else { "mod" };
                    return Err(format!(
                        "{name}: `{op}` may divide by 0; add a `need` line that keeps the right side at least 1"
                    ));
                }
                BinaryOp::Div => (l_low / r_high, l_high / r_low),
                BinaryOp::Rem => (0, l_high.min(r_high - 1)),
                // `-` must not go below 0. When the bounds alone cannot show
                // that, the verifier proves it (or reports an input that breaks it).
                BinaryOp::SubChecked if l_low >= r_high => (l_low - r_high, l_high - r_low),
                BinaryOp::SubChecked => (0, l_high),
                _ => (0, 1),
            }
        }
        _ => (min, max),
    })
}

fn out_of_range(name: &str, op: &str, expr: &SpecExpr, facts: &Facts) -> String {
    let (min, max) = facts.limits;
    let mut open = Vec::new();
    unbounded_inputs(expr, facts, &mut open);
    let hint = if open.is_empty() {
        "add `need name <= limit` lines for its inputs".to_string()
    } else {
        let lines: Vec<String> = open
            .iter()
            .map(|input| format!("`need {input} <= limit`"))
            .collect();
        format!("add {}", lines.join(", "))
    };
    format!("{name}: `{op}` may go outside {min} to {max}; {hint}")
}

/// Inputs in `expr` that no `need` line keeps away from the number limits.
fn unbounded_inputs(expr: &SpecExpr, facts: &Facts, out: &mut Vec<String>) {
    match expr {
        SpecExpr::Ident(ident) => {
            let open = facts.bounds.iter().any(|(param, low, high)| {
                param == ident
                    && (*high == facts.limits.1 || *low == facts.limits.0 && facts.limits.0 < 0)
            });
            if open && !out.contains(ident) {
                out.push(ident.clone());
            }
        }
        SpecExpr::Binary(_, left, right) => {
            unbounded_inputs(left, facts, out);
            unbounded_inputs(right, facts, out);
        }
        SpecExpr::Call(_, args) => args
            .iter()
            .for_each(|arg| unbounded_inputs(arg, facts, out)),
        SpecExpr::If(condition, then, otherwise) => {
            unbounded_inputs(condition, facts, out);
            unbounded_inputs(then, facts, out);
            unbounded_inputs(otherwise, facts, out);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answer_range_does_not_depend_on_which_side_result_is_on() {
        let module = crate::parse_module("inc(x)\n  need x <= 10\n  always -> x + 1\n").unwrap();
        let mut contract = module.contracts[0].clone();
        assert_eq!(check_ranges(&contract, &[]), Ok((1, 11)));
        for ensures in &mut contract.ensures {
            if let SpecExpr::Binary(BinaryOp::Eq, left, right) = ensures {
                std::mem::swap(left, right);
            }
        }
        assert!(contract.ensures.iter().any(|e| matches!(e, SpecExpr::Binary(BinaryOp::Eq, _, right) if matches!(right.as_ref(), SpecExpr::Ident(name) if name == "result"))));
        assert_eq!(check_ranges(&contract, &[]), Ok((1, 11)));
    }

    const FIT: &str = "# note\nfit_price(price, min, max)\n  need min <= max\n\n  price < min -> min\n  price > max -> max\n  else -> price\n";

    /// M5: `effect` declares a typed host call (an extern), outside every proof.
    #[test]
    fn effect_line_declares_a_typed_extern() {
        let source = format!("effect lookup_price(id: u32, sign: i32) -> bool\n{FIT}");
        let out = translate(&source).unwrap();
        assert!(
            out.starts_with("export extern fn lookup_price(id: u32, sign: i32) -> bool;\n"),
            "{out}"
        );
        let module = crate::parse_module(&source).unwrap();
        let effect = module
            .contracts
            .iter()
            .find(|contract| contract.name == "lookup_price")
            .unwrap();
        assert_eq!(effect.kind, crate::ast::DeclarationKind::Extern);
        assert!(effect.exported);
    }

    /// M5: an effect needs a type on every input and on its answer, and no body.
    #[test]
    fn effect_line_rejects_untyped_text_and_bodies() {
        for (source, message) in [
            (
                "effect lookup(id) -> u32\n",
                "write `effect name(key: u32) -> u32`",
            ),
            ("effect lookup(id: u32) -> text\n", "not `text`"),
            ("effect lookup(id: [u32; 2]) -> u32\n", "not `[u32; 2]`"),
            (
                "effect lookup(id: u32) -> u32\n  always -> 1\n",
                "has no body",
            ),
        ] {
            let error = translate(source).unwrap_err();
            assert!(error.contains(message), "{source}: {error}");
        }
    }

    /// #151: `need used <= days` with `need days <= 31` bounds `used`, in either order.
    #[test]
    fn need_lines_between_inputs_carry_bounds() {
        for needs in [
            "  need used <= days\n  need days >= 28 and days <= 31\n",
            "  need days >= 28 and days <= 31\n  need used <= days\n",
            "  need days >= 28 and days <= 31\n  need days >= used\n",
        ] {
            let src = format!(
                "prorate(price, used, days)\n{needs}  need price <= 10000000\n  always -> price * used / days\n"
            );
            assert!(crate::parse_module(&src).is_ok(), "{needs}");
        }
        // Without a bound on `days`, `used` stays open and the error names it.
        let error = crate::parse_module(
            "prorate(price, used, days)\n  need used <= days\n  need days >= 1\n  need price <= 10000000\n  always -> price * used / days\n",
        )
        .unwrap_err();
        assert!(error.contains("`need used <= limit`"), "{error}");
        assert!(!error.contains("`need price <= limit`"), "{error}");
    }

    #[test]
    fn new_features_reject_misuse() {
        let err = |src: &str| crate::parse_module(src).unwrap_err();
        assert!(err("f(a, b) can be negative\n  always -> a / b\n").contains("divide by 0"));
        assert!(err("f(a)\n  always -> -5\n").contains("can be negative"));
        assert!(err("f(a)\n  a > 1 -> \"A\"\n  else -> 2\n").contains("text answer"));
        assert!(err("f(a) can be negative\n  always -> \"A\"\n").contains("text answers cannot"));
        assert!(err("g(a)\n  always -> \"A\"\n\nf(a)\n  always -> g(a)\n").contains("only a page"));
        assert!(err("page P\n  save a = 0 can be negative\n  show a + 1\n").contains("in a rule"));
        assert!(err("f(a, b) can be negative\n  always -> a + b\n").contains("may go outside"));
        assert!(err("f(a, b)\n  always -> round(a + b)\n").contains("round takes a division"));
        assert!(err("f(a, b)\n  always -> up(a + b)\n").contains("up takes a division"));
        assert!(err("f(a) with 2 decimals\n  always -> up(a / 3)\n").contains("up works only"));
        assert!(err("f(a, b)\n  always -> a mod b\n").contains("divide by 0"));
        assert!(err("f(p[3])\n  always -> p[4]\n").contains("items 1 to 3"));
        assert!(err("f(p[0])\n  always -> 1\n").contains("size from 1"));
        assert!(err("f(a[2], b[3])\n  always -> a + b\n").contains("same size"));
        assert!(err("f(a) with 1 decimal\n  always -> a * 1.25\n").contains("more than 1"));
        assert!(err("page P\n  save a = 0\n  show a if a > 1\n").contains("only a text"));
    }

    #[test]
    fn list_answer_becomes_one_rule_per_item() {
        let out = translate("f(a[2], b[2])\n  need a <= 9\n  always -> a + b + sum(b)\n").unwrap();
        assert!(
            out.contains("contract f_1(a_1: u32, a_2: u32, b_1: u32, b_2: u32)"),
            "{out}"
        );
        assert!(out.contains("contract f_2("), "{out}");
        assert!(
            out.contains("ensures result == (a_2 +% b_2 +% (b_1 +% b_2))"),
            "{out}"
        );
        let page =
            translate("page P\n  save x[2], y[2] = 0\n  when \"Go\" is clicked\n    y = f(x)\n")
                .unwrap();
        assert!(page.contains("updates y_2 with f_2(x_1, x_2)"), "{page}");
    }

    #[test]
    fn tables_keep_rows() {
        let page = translate(
            "page P\n  save a = 0\n  save j[2] = no\n  save t = table of a, j\n  when \"Go\" is clicked\n    add a, j to t\n  when \"New\" is clicked\n    clear t\n  show t\n",
        )
        .unwrap();
        assert!(
            page.contains("state t: list<t_row> = []; persist t;"),
            "{page}"
        );
        assert!(
            page.contains("record t_row { a: number; j_1: bool; j_2: bool; }"),
            "{page}"
        );
        assert!(
            page.contains("updates t with __append(t_row { a: a, j_1: j_1, j_2: j_2 });"),
            "{page}"
        );
        assert!(page.contains("updates t with __empty();"), "{page}");
        assert!(
            page.contains("list t as row { show row.a; show row.j_1; show row.j_2; }"),
            "{page}"
        );
        let err = translate(
            "page P\n  save a, b = 0\n  save t = table of a, b\n  when \"Go\" is clicked\n    add b, a to t\n",
        )
        .unwrap_err();
        assert!(err.contains("columns in order: a, b"), "{err}");
    }

    #[test]
    fn promise_lines_become_ensures() {
        let out =
            translate("f(x)\n  need x <= 10\n  always -> x * 2\n  promise answer >= x\n").unwrap();
        assert!(
            out.contains("ensures result == (x *% 2); ensures result >= x; }"),
            "{out}"
        );
        assert!(translate("f(x)\n  promise answer >= x\n  always -> x\n").is_err());
        assert!(translate("f(a[2])\n  always -> a + 1\n  promise answer >= 1\n").is_err());
        assert_eq!(answer_as_result("answer + answers"), "result + answers");
    }

    #[test]
    fn big_numbers_on_the_name_line() {
        let (_, decimals) =
            translate_with_decimals("f(a) can be negative with big numbers\n  always -> a\n")
                .unwrap();
        assert_eq!(decimals.wide, ["f"]);
        assert!(translate("f(a) with big numbers with 2 decimals\n  always -> a\n").is_err());
    }

    #[test]
    fn settle_checks_that_balances_sum_to_zero() {
        let out = translate("use settle for 2\n").unwrap();
        assert!(out.contains("requires (o_1 +% o_2) == 0;"), "{out}");
    }

    #[test]
    fn names_cannot_start_with_an_underscore() {
        let error = translate("f(_a0)\n  need _a0 <= 10\n  always -> _a0 * 2\n").unwrap_err();
        assert!(error.contains("cannot start with `_`"), "{error}");
    }

    #[test]
    fn settle_in_a_rules_file() {
        let out = translate("use settle for 3\n").unwrap();
        assert!(out.contains("export fn settle_3_3_3("));
        assert!(translate("use settle for 1\n").is_err());
        assert!(translate("use settle for 22\n").is_err());
    }

    #[test]
    fn yes_no_and_settle_on_pages() {
        let page = translate(
            "page P\n  save j[2] = no\n  n = 0\n  when \"Go\" is clicked\n    n = f(j)\n",
        )
        .unwrap();
        assert!(page.contains("state j_1: bool = false;"), "{page}");
        assert!(page.contains("f((if j_1 { 1 } else { 0 })"), "{page}");
        let page = translate(
            "page P\n  o[2], s[4] = 0 can be negative\n  when \"Go\" is clicked\n    s = settle(o)\n",
        )
        .unwrap();
        assert!(
            page.contains("updates s_2 with settle_2_1_2(o_1, o_2)"),
            "{page}"
        );
        assert!(page.contains("fn settle_2_2_1("), "{page}");
        let err = translate(
            "page P\n  o[2], s[3] = 0 can be negative\n  when \"Go\" is clicked\n    s = settle(o)\n",
        )
        .unwrap_err();
        assert!(err.contains("needs 4 items"), "{err}");
    }

    #[test]
    fn number_forms_mix() {
        let out = translate("f(a, b) can be negative\n  need b >= 1\n  always -> round(a / b)\n")
            .unwrap();
        assert!(out.contains("2 *% (a) / (b)"), "{out}");
        let out = translate("f(a) with 2 decimals\n  always -> round(a / 3) + a mod 2\n").unwrap();
        assert!(
            out.contains("+% 1) / 200") && out.contains("% 200"),
            "{out}"
        );
        let module = crate::parse_module(
            "g(a) with 2 decimals\n  need a <= 10\n  always -> a\n\nf(a)\n  need a <= 10\n  always -> g(a)\n",
        )
        .unwrap();
        let answer = format!("{:?}", module.contracts[1].ensures);
        assert!(
            answer.contains("Div") && answer.contains("Number(100)"),
            "{answer}"
        );
        let module = crate::parse_module(
            "page P\n  save a = 0 with 2 decimals\n  save b = 0\n  show a + b\n",
        )
        .unwrap();
        let shown = format!("{:?}", module.pages[0].elements);
        assert!(
            shown.contains("Binary(MulWrap, Ident(\"b\"), Number(100))"),
            "{shown}"
        );
    }

    #[test]
    fn new_features_translate() {
        let module = crate::parse_module(
            "f(p[2]) with 2 decimals\n  need p <= 10\n  always -> sum(p) * 1.5\n",
        )
        .unwrap();
        let contract = &module.contracts[0];
        assert_eq!(contract.decimals, 2);
        assert_eq!(contract.params.len(), 2);
        assert_eq!(contract.requires.len(), 1);
        let module = crate::parse_module(
            "f(x) can be negative\n  need x >= -10\n  x < -5 -> -5\n  else -> -x\n",
        )
        .unwrap();
        assert_eq!(module.contracts[0].requires.len(), 1);
        let module =
            crate::parse_module("g(s)\n  s > 5 -> \"Hi\"\n  s > 2 -> \"Lo\"\n  else -> \"Hi\"\n")
                .unwrap();
        assert_eq!(module.contracts[0].labels, ["Hi", "Lo"]);
        let out = translate("f(a, b) can be negative\n  always -> a - b\n").unwrap();
        assert!(out.contains("-> i32") && out.contains("a -% b"), "{out}");
        let out =
            translate("f(a, b)\n  need b >= 1\n  always -> round(a / b) + a mod b\n").unwrap();
        assert!(out.contains("(((a) +% (b) / 2) / (b)) +% a % b"), "{out}");
        let out = translate(
            "page P\n  save p[2] = 0\n  ask \"Price\" for p\n  show \"Big\" if p[1] > 9\n",
        )
        .unwrap();
        assert!(
            out.contains("input p_1 placeholder \"Price 1\";    input p_2"),
            "{out}"
        );
        assert!(out.contains("when p_1 > 9 show \"Big\";"), "{out}");
    }

    #[test]
    fn named_values_are_inlined() {
        let src = "f(total, used)\n  need used <= total\n  need total <= 1000\n  left = total - used\n  twice = left * 2\n  left is 0 -> 0\n  else -> twice\n";
        let out = translate(src).unwrap();
        assert!(out.contains("(total -! used) == 0"), "{out}");
        assert!(out.contains("((total -! used) *% 2)"), "{out}");
        crate::parse_module(src).unwrap();
        assert!(
            translate("f(x)\n  a = x\n  a = x\n  always -> a\n")
                .unwrap_err()
                .contains("already set")
        );
        assert!(
            translate("f(x)\n  x > 1 -> 1\n  a = x\n  else -> a\n")
                .unwrap_err()
                .contains("before")
        );
        assert!(translate("f(x)\n  x <= 1 -> 1\n  else -> x\n").is_ok());
    }

    #[test]
    fn detects_simple_syntax() {
        assert!(is_simple(FIT));
        assert!(!is_simple(
            "contract f(x: u32) -> u32 {\n ensures result == x;\n}"
        ));
        assert!(!is_simple("import { f } from \"./a.ax\";"));
    }

    #[test]
    fn translates_rules_into_one_ensures_line_for_line() {
        let out = translate(FIT).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(
            lines[1],
            "export contract fit_price(price: u32, min: u32, max: u32) -> u32 {"
        );
        assert_eq!(lines[2], "    requires min <= max;");
        assert!(lines[6].contains(
            "ensures result == (if price < min { min } else { if price > max { max } else { price } });"
        ));
        assert!(lines[6].ends_with("; }"));
        // Line for line, so errors name the user's line.
        assert_eq!(lines.len(), FIT.lines().count());
        crate::parse_module(FIT).unwrap();
    }

    #[test]
    fn rejects_missing_default_and_misplaced_lines() {
        assert!(
            translate("f(x)\n  x > 1 -> 1\n")
                .unwrap_err()
                .contains("last line must be")
        );
        assert!(
            translate("f(x)\n  x > 0 -> 1\n  else -> 2\n  else -> 3\n")
                .unwrap_err()
                .contains("must be the last line")
        );
        // `->` always has a condition, `else`, or `always` on its left.
        assert!(
            translate("f(x)\n  -> x\n")
                .unwrap_err()
                .contains("write `always -> x`")
        );
        assert!(
            translate("f(x)\n  x > 1 -> 1\n  -> x\n")
                .unwrap_err()
                .contains("write `else -> x`")
        );
        assert!(
            translate("f(x)\n  else -> x\n")
                .unwrap_err()
                .contains("always -> x")
        );
        assert!(
            translate("f(x)\n  x > 1 -> 1\n  always -> x\n")
                .unwrap_err()
                .contains("else -> x")
        );
        assert!(
            translate("f(x)\n  always -> x\n  need x <= 1\n")
                .unwrap_err()
                .contains("before")
        );
        assert!(
            translate("f(x)\n  x = 1 -> 1\n  else -> 0\n")
                .unwrap_err()
                .contains("use `is`")
        );
        assert!(
            translate("f(x)\n  x != 1 -> 1\n  else -> 0\n")
                .unwrap_err()
                .contains("is not")
        );
        let out = translate("f(x, y)\n  x is 1 and y is not 2 -> 1\n  else -> 0\n").unwrap();
        assert!(out.contains("if x == 1 && y != 2 { 1 }"), "{out}");
        assert!(
            translate("f(input)\n  always -> 1\n")
                .unwrap_err()
                .contains("reserved")
        );
    }

    #[test]
    fn checks_arithmetic_ranges_from_needs() {
        assert!(
            crate::parse_module("f(a, b)\n  always -> a * b\n")
                .unwrap_err()
                .contains("may go outside")
        );
        crate::parse_module("f(a, b)\n  need a <= 10000\n  need b <= 100\n  always -> a * b\n")
            .unwrap();
        crate::parse_module("f(a, b)\n  need a >= 10\n  need b <= 10\n  always -> a - b\n")
            .unwrap();
        crate::parse_module("f(a, b)\n  a > b -> a - b\n  else -> b - a\n").unwrap();
        crate::parse_module("f(a, b)\n  need a >= b\n  always -> a - b\n").unwrap();
        crate::parse_module("f(a)\n  a > 5 -> a - 5\n  else -> 0\n").unwrap();
        crate::parse_module(
            "p(x, r)\n  need x <= 1000000\n  need r <= 100\n  always -> x * r / 100\n",
        )
        .unwrap();
        assert!(
            crate::parse_module("q(x, d)\n  always -> x / d\n")
                .unwrap_err()
                .contains("divide by 0")
        );
        crate::parse_module("q(x, d)\n  need d >= 1\n  always -> x / d\n").unwrap();
        let out = translate("c(t, lo, hi)\n  always -> max(lo, min(t, hi))\n").unwrap();
        assert!(
            out.contains("(if lo >= (if t <= hi { t } else { hi }) { lo } else { (if t <= hi { t } else { hi }) })"),
            "{out}"
        );
        assert!(
            translate("c(a)\n  always -> min(a)\n")
                .unwrap_err()
                .contains("two values")
        );
        crate::parse_module("c(min, max)\n  always -> min + max * 0\n").unwrap();
        crate::parse_module(
            "d(x)\n  need x <= 10\n  always -> x + x\n\ng(x)\n  need x <= 5\n  always -> d(x) + 1\n",
        )
        .unwrap();
        assert!(
            crate::parse_module("g(x)\n  always -> h(x) + 1\n")
                .unwrap_err()
                .contains("may go outside")
        );
    }

    #[test]
    fn translates_pages_and_imports() {
        let source = "from logic: increment\n\npage Counter\n  save count = 0\n  shown, other = 1 # note\n  ask \"Count #\" for count\n  show count\n  when \"Add\" is clicked\n    count = increment(count + 1)\n";
        assert!(is_simple(source));
        let out = translate(source).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "import { increment } from \"./logic.ax\";");
        assert_eq!(lines[2], "page Counter {");
        assert_eq!(lines[3], "    state count: number = 0; persist count;");
        assert_eq!(
            lines[4],
            "    state shown: number = 1; state other: number = 1;"
        );
        assert_eq!(lines[5], "    input count placeholder \"Count #\";");
        assert_eq!(lines[6], "    show count;");
        assert!(
            translate("page P\n  show a * 2\n")
                .unwrap()
                .contains("show a *% 2;")
        );
        assert!(
            translate("page P\n  show \"Hi\"\n")
                .unwrap()
                .contains("show \"Hi\";")
        );
        assert_eq!(
            lines[7],
            "    button \"Add\" updates count with increment(count +% 1);"
        );
        assert_eq!(lines[8], " }");
        assert_eq!(lines.len(), source.lines().count());
        let module = crate::parse_module(source).unwrap();
        assert_eq!(module.pages[0].persisted, vec!["count".to_string()]);
    }

    #[test]
    fn click_block_sets_several_values_in_order() {
        let source = "page P\n  save a, b = 0\n  when \"Go\" is clicked\n    a = f(a)\n    b = g(a)\n  show b\n";
        let out = translate(source).unwrap();
        assert!(
            out.contains("reducer click_3 { updates a with f(a); updates b with g(a); }    button \"Go\" runs click_3;"),
            "{out}"
        );
        let module = crate::parse_module(source).unwrap();
        assert_eq!(module.pages[0].reducers[0].updates.len(), 2);
        assert!(
            translate("page P\n  when \"Go\" is clicked\n  show 1\n")
                .unwrap_err()
                .contains("values to set")
        );
        assert!(
            translate("page P\n  when Go is clicked\n")
                .unwrap_err()
                .contains("is clicked")
        );
        assert!(
            translate("page P\n  ask x \"X\"\n")
                .unwrap_err()
                .contains("for name")
        );
    }

    #[test]
    fn rejects_bad_page_lines() {
        assert!(
            translate("page P\n  ask x\n")
                .unwrap_err()
                .contains("for name")
        );
        assert!(
            translate("page P\n  button Add -> x = 1\n")
                .unwrap_err()
                .contains("is clicked")
        );
        assert!(
            translate("page P\n  save x = y\n")
                .unwrap_err()
                .contains("must be a number")
        );
        assert!(
            translate("page P\n  hello\n")
                .unwrap_err()
                .contains("expected `save`")
        );
    }

    #[test]
    fn old_syntax_is_not_simple() {
        assert!(!is_simple("import { f } from \"./a.ax\";\npage P {\n}"));
        assert!(!is_simple("page P {\n  state x: number = 0;\n}"));
    }

    #[test]
    fn errors_show_the_source_line() {
        assert!(
            translate("f(x)\n  always -> (x\n")
                .unwrap_err()
                .contains("not closed")
        );
        assert!(
            translate("f(x)\n  always -> x)\n")
                .unwrap_err()
                .contains("no matching")
        );
        let error = crate::parse_module("f(x)\n  x = 1 -> 2\n  else -> 0\n").unwrap_err();
        assert!(error.ends_with("\n  2 |   x = 1 -> 2"), "{error}");
    }

    #[test]
    fn expression_errors_name_the_users_line() {
        let error = crate::parse_module("f(a)\n  a > -> 1\n  else -> a +\n").unwrap_err();
        assert!(
            error.starts_with("line 2: `a >` is not a complete expression"),
            "{error}"
        );
        let error = crate::parse_module("f(a)\n  always -> a $ 2\n").unwrap_err();
        assert!(
            error.starts_with("line 2: Unexpected character: '$'"),
            "{error}"
        );
        // A later rule in the file keeps its own line numbers.
        let source = "f(a)\n  always -> a\n\ng(b)\n  need b + 1\n  always -> b\n";
        let module = crate::parse_module(source).unwrap();
        let error = crate::validate_source(&module.contracts[1], source).unwrap_err();
        assert!(error.starts_with("line 5: type error"), "{error}");
        let error = crate::parse("f(a)\n  need a + 1\n  always -> a\n").unwrap_err();
        assert!(
            error.starts_with("line 2: type error: requires clause must be boolean"),
            "{error}"
        );
    }

    /// The branches of the translation loop, written out by hand: the open
    /// block and the line kind in, the step out.
    #[test]
    fn route_decides_each_line_kind() {
        let flows = [
            Flow::Idle { awaits_body: false },
            Flow::Idle { awaits_body: true },
            Flow::Rule,
            Flow::Page { click: false },
            Flow::Page { click: true },
        ];
        // A top-level line closes whatever is open, from any state.
        for flow in flows {
            for top in [
                Top::From("m: f"),
                Top::Effect("e(k: u32) -> u32"),
                Top::Settle("2"),
                Top::Page("P"),
                Top::Header("f(a)"),
            ] {
                assert_eq!(route(flow, Line::Top(top)), Step::Top(top));
            }
        }
        let body = Line::Body { deeper: false };
        // An indented line with no block is an error; a pending `effect` picks which.
        assert_eq!(
            route(flows[0], body),
            Step::Orphan {
                after_effect: false
            }
        );
        assert_eq!(route(flows[1], body), Step::Orphan { after_effect: true });
        assert_eq!(route(Flow::Rule, body), Step::Rule);
        // No `when` block open: nothing to close, nothing is in a click.
        assert_eq!(
            route(Flow::Page { click: false }, body),
            Step::Page {
                flush: false,
                in_click: false
            }
        );
        // A `when` block is open: a line not indented past it closes it.
        assert_eq!(
            route(Flow::Page { click: true }, body),
            Step::Page {
                flush: true,
                in_click: false
            }
        );
        // A line indented past the `when` line belongs to it.
        assert_eq!(
            route(Flow::Page { click: true }, Line::Body { deeper: true }),
            Step::Page {
                flush: false,
                in_click: true
            }
        );
    }
}
