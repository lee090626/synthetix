//! Axiom Abstract Syntax Tree (AST) definition

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Type {
    U32,
    I32,
    Bool,
    FixedArray(Box<Type>, usize),
    Text,
    Record(String),
    List(Box<Type>),
    Unknown,
}

impl Type {
    /// How many ABI words a value of this type takes: an array's length, else 1.
    pub fn words(&self) -> usize {
        match self {
            Type::FixedArray(_, length) => *length,
            _ => 1,
        }
    }
}

/// The largest fixed array accepted by the v6.1 proof core.
pub const MAX_VERIFIED_ARRAY_LEN: usize = 16;
pub const MAX_VERIFIED_LOOP_ITERATIONS: u32 = 16;
pub const MAX_VERIFIED_RECURSION_DEPTH: u32 = 16;
/// The tallest expression tree a rule may have, counted after its calls to
/// other rules are inlined. Parsing, checking, proving and every emitter walk
/// expressions recursively; this keeps them inside the 2 MiB stack of the
/// thread `axiom dev` checks files on.
pub const MAX_EXPR_DEPTH: usize = 200;
/// The most nodes one expression may have after its rule calls are inlined.
/// Each call copies the called rule's body, so a rule calling the one before
/// it twice doubles in size; this stops that before any proof starts.
pub const MAX_EXPR_NODES: usize = 20_000;
/// Bump when verified expression, type, or lowering semantics change.
pub const VERIFIED_SEMANTICS_VERSION: &str = "v6.4-wide-words";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Param {
    pub name: String,
    pub ty: Type,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeclarationKind {
    Contract,
    Function,
    Extern,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub line: usize,
    pub column: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BinaryOp {
    AddWrap,    // +%
    SubWrap,    // -%
    SubChecked, // -! (must not go below 0; proven by the verifier)
    MulWrap,    // *%
    Div,        // / (unsigned, rounds down; divisor must be non-zero)
    Rem,        // % (unsigned remainder; divisor must be non-zero)
    Shl,        // <<
    BitAnd,     // &
    BitOr,      // |
    BitXor,     // ^
    Eq,         // ==
    Ne,         // !=
    Lt,         // <
    Le,         // <=
    Gt,         // >
    Ge,         // >=
    And,        // &&
    Or,         // ||
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpecExpr {
    Ident(String),
    Number(u64),
    Bool(bool),
    Text(String),
    List(Vec<SpecExpr>),
    Record {
        name: String,
        fields: Vec<(String, SpecExpr)>,
    },
    Field(Box<SpecExpr>, String),
    Index(Box<SpecExpr>, Box<SpecExpr>),
    ArrayUpdate(Box<SpecExpr>, Box<SpecExpr>, Box<SpecExpr>),
    For {
        index: String,
        start: u32,
        end: u32,
        accumulator: String,
        initial: Box<SpecExpr>,
        invariant: Box<SpecExpr>,
        body: Box<SpecExpr>,
    },
    Binary(BinaryOp, Box<SpecExpr>, Box<SpecExpr>),
    Let(String, Box<SpecExpr>, Box<SpecExpr>),
    If(Box<SpecExpr>, Box<SpecExpr>, Box<SpecExpr>),
    Call(String, Vec<SpecExpr>),
}

impl SpecExpr {
    /// For `result == e` or `e == result`, the other side `e`: the answer this
    /// clause names. The one place that decides which clauses state the answer.
    pub fn result_equality(&self) -> Option<&SpecExpr> {
        let SpecExpr::Binary(BinaryOp::Eq, left, right) = self else {
            return None;
        };
        let is_result = |e: &SpecExpr| matches!(e, SpecExpr::Ident(name) if name == "result");
        if is_result(left) {
            Some(right)
        } else if is_result(right) {
            Some(left)
        } else {
            None
        }
    }

    /// Rebuilds this expression with `f` applied to each direct child, in source
    /// order (left to right; `For` visits initial, invariant, then body). Leaves
    /// are cloned. Stops at the first error.
    pub fn try_map_children<E>(
        &self,
        mut f: impl FnMut(&SpecExpr) -> Result<SpecExpr, E>,
    ) -> Result<SpecExpr, E> {
        let mut boxed = |expr: &SpecExpr| f(expr).map(Box::new);
        Ok(match self {
            SpecExpr::Ident(_) | SpecExpr::Number(_) | SpecExpr::Bool(_) | SpecExpr::Text(_) => {
                self.clone()
            }
            SpecExpr::List(values) => SpecExpr::List(
                values
                    .iter()
                    .map(|value| boxed(value).map(|value| *value))
                    .collect::<Result<_, E>>()?,
            ),
            SpecExpr::Record { name, fields } => SpecExpr::Record {
                name: name.clone(),
                fields: fields
                    .iter()
                    .map(|(field, value)| Ok((field.clone(), *boxed(value)?)))
                    .collect::<Result<_, E>>()?,
            },
            SpecExpr::Field(value, field) => SpecExpr::Field(boxed(value)?, field.clone()),
            SpecExpr::Index(array, index) => SpecExpr::Index(boxed(array)?, boxed(index)?),
            SpecExpr::ArrayUpdate(array, index, value) => {
                SpecExpr::ArrayUpdate(boxed(array)?, boxed(index)?, boxed(value)?)
            }
            SpecExpr::For {
                index,
                start,
                end,
                accumulator,
                initial,
                invariant,
                body,
            } => SpecExpr::For {
                index: index.clone(),
                start: *start,
                end: *end,
                accumulator: accumulator.clone(),
                initial: boxed(initial)?,
                invariant: boxed(invariant)?,
                body: boxed(body)?,
            },
            SpecExpr::Binary(op, lhs, rhs) => {
                SpecExpr::Binary(op.clone(), boxed(lhs)?, boxed(rhs)?)
            }
            SpecExpr::Let(name, value, body) => {
                SpecExpr::Let(name.clone(), boxed(value)?, boxed(body)?)
            }
            SpecExpr::If(condition, then_branch, else_branch) => {
                SpecExpr::If(boxed(condition)?, boxed(then_branch)?, boxed(else_branch)?)
            }
            SpecExpr::Call(name, args) => SpecExpr::Call(
                name.clone(),
                args.iter()
                    .map(|arg| boxed(arg).map(|arg| *arg))
                    .collect::<Result<_, E>>()?,
            ),
        })
    }

    /// The direct children of this expression, in the same order as
    /// [`SpecExpr::try_map_children`]. Does not allocate.
    pub fn children(&self) -> Children<'_> {
        match self {
            SpecExpr::Ident(_) | SpecExpr::Number(_) | SpecExpr::Bool(_) | SpecExpr::Text(_) => {
                Children::Fixed([None, None, None], 0)
            }
            SpecExpr::List(values) | SpecExpr::Call(_, values) => Children::Slice(values.iter()),
            SpecExpr::Record { fields, .. } => Children::Fields(fields.iter()),
            SpecExpr::Field(value, _) => Children::Fixed([Some(value), None, None], 0),
            SpecExpr::Index(a, b) | SpecExpr::Binary(_, a, b) | SpecExpr::Let(_, a, b) => {
                Children::Fixed([Some(a), Some(b), None], 0)
            }
            SpecExpr::ArrayUpdate(a, b, c) | SpecExpr::If(a, b, c) => {
                Children::Fixed([Some(a), Some(b), Some(c)], 0)
            }
            SpecExpr::For {
                initial,
                invariant,
                body,
                ..
            } => Children::Fixed([Some(initial), Some(invariant), Some(body)], 0),
        }
    }

    /// [`SpecExpr::try_map_children`] for a function that cannot fail.
    pub fn map_children(&self, mut f: impl FnMut(&SpecExpr) -> SpecExpr) -> SpecExpr {
        match self.try_map_children(|expr| Ok::<_, std::convert::Infallible>(f(expr))) {
            Ok(expr) => expr,
            Err(never) => match never {},
        }
    }
}

/// Iterator over a [`SpecExpr`]'s direct children; see [`SpecExpr::children`].
pub enum Children<'a> {
    Slice(std::slice::Iter<'a, SpecExpr>),
    Fields(std::slice::Iter<'a, (String, SpecExpr)>),
    Fixed([Option<&'a SpecExpr>; 3], usize),
}

impl<'a> Iterator for Children<'a> {
    type Item = &'a SpecExpr;

    fn next(&mut self) -> Option<&'a SpecExpr> {
        match self {
            Children::Slice(values) => values.next(),
            Children::Fields(fields) => fields.next().map(|(_, value)| value),
            Children::Fixed(items, next) => {
                let item = items.get(*next).copied().flatten();
                *next += 1;
                item
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contract {
    pub kind: DeclarationKind,
    pub exported: bool,
    pub name: String,
    pub params: Vec<Param>,
    pub return_type: Type,
    pub implementation: Option<SpecExpr>,
    pub requires: Vec<SpecExpr>,
    pub ensures: Vec<SpecExpr>,
    pub requires_spans: Vec<Span>,
    pub ensures_spans: Vec<Span>,
    /// Decimal places of every number (`with 2 decimals`); values are stored
    /// as whole numbers times 10^decimals. 0 means whole numbers.
    pub decimals: u32,
    /// Text answers: the rule returns `n` for `labels[n]`. Empty for numbers.
    pub labels: Vec<String>,
    /// 64-bit words (`with big numbers`): `u32`/`i32` values, literals and
    /// arithmetic are 64 bits wide in this contract.
    pub wide: bool,
    /// Set on the core of a rule over lists of any length (`prices[n]`).
    pub list: Option<ListRule>,
    /// `hint mul_div_le(a, b, c)` lines: proven facts the Lean proof uses
    /// (issue #215). Z3 and synthesis ignore them.
    pub hints: Vec<Hint>,
    /// Set on the step of a `repeat` rule (issue #214).
    pub repeat: Option<RepeatRule>,
    /// Inputs that hold a choice (`size: Size`, issue #226): the input's
    /// name and its type. The value is the choice's place, from 0.
    pub choices: Vec<(String, ChoiceType)>,
    /// Set when every answer is a value of one choice (`-> large`): the
    /// answer is that value's place, from 0.
    pub answer_choice: Option<ChoiceType>,
    /// Set on the first field rule of a rule that answers a record
    /// (`quote(a) -> Bill`): one rule per field, called together.
    pub record_answer: Option<RecordAnswer>,
}

impl Contract {
    /// A declaration with only its signature; every clause list is empty and
    /// every option is off. Callers fill in the rest with struct update syntax.
    pub fn new(
        kind: DeclarationKind,
        exported: bool,
        name: String,
        params: Vec<Param>,
        return_type: Type,
    ) -> Self {
        Contract {
            kind,
            exported,
            name,
            params,
            return_type,
            implementation: None,
            requires: Vec::new(),
            ensures: Vec::new(),
            requires_spans: Vec::new(),
            ensures_spans: Vec::new(),
            decimals: 0,
            labels: Vec::new(),
            wide: false,
            list: None,
            hints: Vec::new(),
            repeat: None,
            choices: Vec::new(),
            answer_choice: None,
            record_answer: None,
        }
    }

    /// Each parameter's name and type, in declaration order.
    pub fn named_params(&self) -> Vec<(String, Type)> {
        self.params
            .iter()
            .map(|param| (param.name.clone(), param.ty.clone()))
            .collect()
    }

    /// The choice type input `input` takes, if it takes one.
    pub fn choice_of(&self, input: &str) -> Option<&ChoiceType> {
        self.choices
            .iter()
            .find(|(name, _)| name == input)
            .map(|(_, choice)| choice)
    }

    /// The answer the first `result == e` (or `e == result`) ensures clause names.
    pub fn result_value(&self) -> Option<&SpecExpr> {
        self.ensures.iter().find_map(SpecExpr::result_equality)
    }
}

/// A rule answering a record (`quote(price) -> Bill`): each field is the
/// answer of its own rule (`quote__total`), which takes the same inputs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordAnswer {
    pub name: String,
    pub record: String,
    /// Field name and the rule that answers it, in field order.
    pub fields: Vec<(String, String)>,
}

/// `type Size = small | medium | large` (issue #226).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceType {
    pub name: String,
    /// In order; a value is its place here, from 0.
    pub values: Vec<String>,
}

/// A rule that applies a step a number of times (`repeat years`, issue
/// #214), split into `name__start(inputs)` and `name__step(inputs, value)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepeatRule {
    /// The rule name the user wrote.
    pub name: String,
    /// The start rule's name.
    pub start: String,
    /// Which input is the number of steps.
    pub count: usize,
    /// The `need count <= max` limit.
    pub max: u64,
    /// Set for a rule that calls itself (`f(n - 1)`): the step takes its
    /// place, from 0, as the counted input.
    pub counted: bool,
}

/// A `hint` line: a lemma from `axiom_verify::lean::LEMMAS` and its arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hint {
    pub lemma: String,
    pub args: Vec<SpecExpr>,
}

/// A rule over lists of any length (`cart(prices[n])`, issue #182), split
/// into one item rule per `sum(...)`, `min(...)` or `max(...)` and a core
/// rule. Item rules take every input, with one item of each list; the core
/// takes the inputs that are not lists, then the length, then each result, in
/// `items` order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListRule {
    /// The rule name the user wrote.
    pub name: String,
    /// The inputs in order; `true` marks a list.
    pub params: Vec<(String, bool)>,
    /// Item rules, one per `sum(...)`, `min(...)` or `max(...)`.
    pub items: Vec<String>,
    /// How each item rule's answers are combined, in `items` order.
    pub folds: Vec<Fold>,
    /// The `need n <= max` limit on the length.
    pub max: u64,
    /// The `need n >= least` limit on the length (0 when there is none).
    pub least: u64,
    /// The answer is a list: the core takes every input (one item of each
    /// list) before the length and sums, and runs once per item.
    pub each: bool,
    /// For each item rule, the item rules (indexes into `items`, always plain
    /// `sum(list)`) whose totals it takes after the inputs: `sum(w / sum(w))`.
    /// Those are added up in a first loop, the rest in a second.
    pub uses: Vec<Vec<usize>>,
    /// The core takes `position` (the item's place, from 1) after the length.
    pub position: bool,
}

/// How a list rule combines one item rule's answers over the items.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fold {
    Sum,
    /// Needs at least one item (`need n >= 1`).
    Min,
    Max,
}

impl Fold {
    /// The word the user writes, also the core's input name before its number.
    pub fn word(self) -> &'static str {
        match self {
            Fold::Sum => "sum",
            Fold::Min => "min",
            Fold::Max => "max",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Import {
    /// Names as the other file declares them.
    pub names: Vec<String>,
    /// For each name, the name it has here (`fee as price_fee`), if any.
    pub aliases: Vec<Option<String>>,
    pub path: String,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub name: String,
    pub ty: Type,
    pub initial: SpecExpr,
    /// Decimal places shown and typed for this value (see `Contract::decimals`).
    pub decimals: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordDef {
    pub name: String,
    pub fields: Vec<Param>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reducer {
    pub name: String,
    pub updates: Vec<ReducerUpdate>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReducerUpdate {
    pub state: String,
    pub function: String,
    pub args: Vec<SpecExpr>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Component {
    pub name: String,
    pub elements: Vec<PageElement>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageElement {
    Show {
        state: String,
    },
    ShowExpr {
        value: SpecExpr,
    },
    ShowText {
        text: String,
    },
    WhenShow {
        condition: SpecExpr,
        text: String,
    },
    Button {
        label: String,
        state: String,
        function: String,
        args: Vec<SpecExpr>,
    },
    RunReducer {
        label: String,
        reducer: String,
    },
    Input {
        state: String,
        placeholder: String,
    },
    List {
        state: String,
        item: String,
        elements: Vec<PageElement>,
    },
    Add {
        label: String,
        state: String,
        value: SpecExpr,
    },
    Use {
        name: String,
    },
    /// `show transfers(sends, names)`: one line per non-zero `sends` item,
    /// item (i-1)*n+j reading "name i → name j amount".
    Transfers {
        sends: Vec<String>,
        names: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub name: String,
    pub states: Vec<State>,
    pub persisted: Vec<String>,
    pub reducers: Vec<Reducer>,
    pub elements: Vec<PageElement>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Module {
    pub imports: Vec<Import>,
    pub records: Vec<RecordDef>,
    pub components: Vec<Component>,
    pub contracts: Vec<Contract>,
    pub pages: Vec<Page>,
}

#[cfg(test)]
mod child_traversal_tests {
    use super::*;

    fn ident(name: &str) -> SpecExpr {
        SpecExpr::Ident(name.to_string())
    }

    fn names(exprs: impl Iterator<Item = SpecExpr>) -> Vec<String> {
        exprs
            .map(|expr| match expr {
                SpecExpr::Ident(name) => name,
                other => panic!("unexpected child {other:?}"),
            })
            .collect()
    }

    #[test]
    fn children_and_map_children_visit_in_source_order() {
        let cases = vec![
            (SpecExpr::Number(1), vec![]),
            (SpecExpr::List(vec![ident("a"), ident("b")]), vec!["a", "b"]),
            (
                SpecExpr::Record {
                    name: "R".into(),
                    fields: vec![("x".into(), ident("a")), ("y".into(), ident("b"))],
                },
                vec!["a", "b"],
            ),
            (SpecExpr::Field(Box::new(ident("a")), "f".into()), vec!["a"]),
            (
                SpecExpr::Index(Box::new(ident("a")), Box::new(ident("b"))),
                vec!["a", "b"],
            ),
            (
                SpecExpr::ArrayUpdate(
                    Box::new(ident("a")),
                    Box::new(ident("b")),
                    Box::new(ident("c")),
                ),
                vec!["a", "b", "c"],
            ),
            (
                SpecExpr::For {
                    index: "i".into(),
                    start: 0,
                    end: 3,
                    accumulator: "acc".into(),
                    initial: Box::new(ident("a")),
                    invariant: Box::new(ident("b")),
                    body: Box::new(ident("c")),
                },
                vec!["a", "b", "c"],
            ),
            (
                SpecExpr::Binary(
                    BinaryOp::AddWrap,
                    Box::new(ident("a")),
                    Box::new(ident("b")),
                ),
                vec!["a", "b"],
            ),
            (
                SpecExpr::Let("x".into(), Box::new(ident("a")), Box::new(ident("b"))),
                vec!["a", "b"],
            ),
            (
                SpecExpr::If(
                    Box::new(ident("a")),
                    Box::new(ident("b")),
                    Box::new(ident("c")),
                ),
                vec!["a", "b", "c"],
            ),
            (
                SpecExpr::Call("f".into(), vec![ident("a"), ident("b")]),
                vec!["a", "b"],
            ),
        ];
        for (expr, expected) in cases {
            assert_eq!(names(expr.children().cloned()), expected, "{expr:?}");
            let mut visited = Vec::new();
            let rebuilt = expr.map_children(|child| {
                visited.push(child.clone());
                child.clone()
            });
            assert_eq!(rebuilt, expr);
            assert_eq!(names(visited.into_iter()), expected, "{expr:?}");
        }
    }

    #[test]
    fn try_map_children_stops_at_the_first_error() {
        let expr = SpecExpr::Call("f".into(), vec![ident("a"), ident("b"), ident("c")]);
        let mut seen = Vec::new();
        let result = expr.try_map_children(|child| {
            seen.push(child.clone());
            if *child == ident("b") {
                Err("stop")
            } else {
                Ok(child.clone())
            }
        });
        assert_eq!(result, Err("stop"));
        assert_eq!(names(seen.into_iter()), vec!["a", "b"]);
    }
}
