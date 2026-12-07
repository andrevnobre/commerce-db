//! Tokens into a tree, by recursive descent: one function per rule of the
//! grammar (`docs/design.md` §7, *The shape language*), each looking at
//! the next token to decide.
//!
//! The parser knows some SQL it never accepts — joins, `OR`, aggregates,
//! subqueries and the like — and records each as an [`Unsupported`] node
//! instead of stopping at it, so the checker can say why it is refused and
//! what to use instead, rather than the parser calling it a typo.

use crate::ast::{
    Body, Condition, Construct, Fields, Key, Name, Order, Path, Select, Shape, Size, Traverse,
    Unsupported, Value, Values,
};
use crate::lexer::{Symbol, Token, tokens};
use crate::{Error, MAX_DEPTH, MAX_LEN, Span};

/// Parses one `DEFINE SHAPE` statement.
pub fn parse(text: &str) -> Result<Shape> {
    if text.len() > MAX_LEN {
        return Err(Error::new(
            format!(
                "a shape is at most {MAX_LEN} bytes; this one is {}",
                text.len()
            ),
            Span::new(0, 0),
        ));
    }
    let tokens = tokens(text)?;
    let mut parser = Parser {
        text,
        tokens,
        at: 0,
        depth: 0,
        params: Vec::new(),
        unsupported: Vec::new(),
    };
    parser.shape()
}

/// Words that start or end a clause: skipping an unsupported construct
/// stops at one of them.
const CLAUSES: &[&str] = &[
    "where",
    "group",
    "having",
    "order",
    "limit",
    "page",
    "offset",
    "union",
    "intersect",
    "except",
    "join",
    "inner",
    "left",
    "right",
    "full",
    "cross",
    "natural",
];

/// Whether `word` is one of [`CLAUSES`], in any case.
pub(crate) fn is_clause(word: &str) -> bool {
    CLAUSES
        .iter()
        .any(|clause| word.eq_ignore_ascii_case(clause))
}

const JOINS: &[&str] = &["join", "inner", "left", "right", "full", "cross", "natural"];

struct Parser<'a> {
    text: &'a str,
    tokens: Vec<(Token, Span)>,
    at: usize,
    /// Parentheses open around the condition being read.
    depth: usize,
    /// The parameters declared in the header.
    params: Vec<Name>,
    /// Unsupported constructs met, in text order.
    unsupported: Vec<Unsupported>,
}

type Result<T> = std::result::Result<T, Error>;

impl Parser<'_> {
    // ---- the rules ----

    /// `shape = 'DEFINE' 'SHAPE' name '(' [ name { ',' name } ] ')'
    ///          [ 'DESCRIPTION' string ] 'AS' body [ ';' ]`
    fn shape(&mut self) -> Result<Shape> {
        let start = self.span();
        if !self.eat_word("define") {
            if self.is_word("select") || self.is_word("traverse") {
                return Err(self.error(
                    "a shape is declared, not run: start with \
                     DEFINE SHAPE name (parameters) AS, then the SELECT",
                ));
            }
            return Err(self.expected("DEFINE SHAPE"));
        }
        self.expect_word("shape", "SHAPE after DEFINE")?;
        let name = self.name("the shape's name")?;
        self.expect_symbol(Symbol::LeftParen, "( and the shape's parameters")?;
        if !self.eat_symbol(Symbol::RightParen) {
            loop {
                if let Some((Token::Param(_), span)) = self.peek() {
                    return Err(Error::new(
                        "parameters are declared without $: write category, \
                         then use it as $category",
                        *span,
                    ));
                }
                let param = self.name("a parameter's name")?;
                if self.params.iter().any(|p| p.text == param.text) {
                    return Err(Error::new(
                        format!("parameter {} is declared twice", param.text),
                        param.span,
                    ));
                }
                self.params.push(param);
                if self.eat_symbol(Symbol::RightParen) {
                    break;
                }
                self.expect_symbol(Symbol::Comma, ", or ) after a parameter")?;
            }
        }
        let description = if self.eat_word("description") {
            match self.peek().cloned() {
                Some((Token::Str(text), _)) => {
                    self.at += 1;
                    Some(text)
                }
                _ => return Err(self.expected("a 'quoted' description")),
            }
        } else {
            None
        };
        self.expect_word("as", "AS before the shape's body")?;
        let body = if self.is_word("select") {
            Body::Select(self.select()?)
        } else if self.is_word("traverse") {
            Body::Traverse(self.traverse()?)
        } else {
            return Err(self.expected("SELECT or TRAVERSE"));
        };
        let end = self.previous_span();
        self.eat_symbol(Symbol::Semicolon);
        if let Some((_, span)) = self.peek() {
            let span = *span;
            return Err(if self.is_word("define") {
                Error::new(
                    "one shape at a time: send each DEFINE SHAPE on its own",
                    span,
                )
            } else {
                self.expected("the end of the shape")
            });
        }
        Ok(Shape {
            name,
            params: std::mem::take(&mut self.params),
            description,
            body,
            span: start.to(end),
        })
    }

    /// `select = 'SELECT' fields 'FROM' name { clause }`
    fn select(&mut self) -> Result<Select> {
        self.expect_word("select", "SELECT")?;
        if self.is_word("distinct") {
            let span = self.take_span();
            self.record(Construct::Distinct, span);
        }
        let fields = self.fields()?;
        self.expect_word("from", "FROM, or , and another field")?;
        let from = self.name("what to select from, such as product")?;
        if self.is_symbol(Symbol::Comma) {
            // `FROM a, b` is a join written the old way.
            let start = self.take_span();
            let span = self.skip_clause(start);
            self.record(Construct::Join, span);
        }
        let mut select = Select {
            fields,
            from,
            conditions: Vec::new(),
            order: Vec::new(),
            size: None,
            unsupported: Vec::new(),
        };
        let mut seen_where = false;
        loop {
            if JOINS.iter().any(|word| self.is_word(word)) {
                // `LEFT OUTER JOIN`: every word of the join, then the rest.
                let start = self.take_span();
                while JOINS
                    .iter()
                    .chain(&["outer"])
                    .any(|word| self.is_word(word))
                {
                    self.next();
                }
                let span = self.skip_clause(start);
                self.record(Construct::Join, span);
            } else if self.is_word("where") {
                if seen_where {
                    return Err(self.error("WHERE appears twice: join its conditions with AND"));
                }
                seen_where = true;
                self.next();
                self.conditions(&mut select.conditions)?;
            } else if self.common_clause(&mut select.order, &mut select.size)? {
                // ORDER BY, LIMIT, PAGE and the unsupported ones.
            } else {
                break;
            }
        }
        select.unsupported = std::mem::take(&mut self.unsupported);
        Ok(select)
    }

    /// `traverse = 'TRAVERSE' name 'FROM' value { clause }`
    fn traverse(&mut self) -> Result<Traverse> {
        self.expect_word("traverse", "TRAVERSE")?;
        let edge = self.name("the edge to follow, such as RELATED_TO")?;
        self.expect_word("from", "FROM and the product to start from")?;
        let from = self.value()?;
        let mut order = Vec::new();
        let mut size = None;
        while self.common_clause(&mut order, &mut size)? {}
        if self.is_word("where") {
            return Err(self.error(
                "TRAVERSE takes no WHERE: it shows the products the edge leads \
                 to, in the edge's order",
            ));
        }
        Ok(Traverse {
            edge,
            from,
            order,
            size,
            unsupported: std::mem::take(&mut self.unsupported),
        })
    }

    /// The clauses both bodies share. Says whether it read one.
    fn common_clause(&mut self, order: &mut Vec<Order>, size: &mut Option<Size>) -> Result<bool> {
        if self.is_word("order") {
            if !order.is_empty() {
                return Err(self.error("ORDER BY appears twice: list its keys after one ORDER BY"));
            }
            self.next();
            self.expect_word("by", "BY after ORDER")?;
            self.order(order)?;
        } else if self.is_word("limit") || self.is_word("page") {
            if size.is_some() {
                return Err(self.error("a shape has one LIMIT or one PAGE … SIZE"));
            }
            *size = Some(self.size()?);
        } else if self.is_word("group") {
            let start = self.take_span();
            let span = self.skip_clause(start);
            self.record(Construct::GroupBy, span);
        } else if self.is_word("having") {
            let start = self.take_span();
            let span = self.skip_clause(start);
            self.record(Construct::Having, span);
        } else if self.is_word("offset") {
            let start = self.take_span();
            let span = self.skip_clause(start);
            self.record(Construct::Offset, span);
        } else if let Some(word) = ["union", "intersect", "except"]
            .into_iter()
            .find(|word| self.is_word(word))
        {
            // Everything after it belongs to the other statement.
            let start = self.take_span();
            let mut end = start;
            while let Some((token, span)) = self.peek() {
                if *token == Token::Symbol(Symbol::Semicolon) {
                    break;
                }
                end = *span;
                self.at += 1;
            }
            self.record(Construct::SetOperation(word.to_uppercase()), start.to(end));
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    /// `fields = '*' | field { ',' field }`
    fn fields(&mut self) -> Result<Fields> {
        if self.is_symbol(Symbol::Star) {
            return Ok(Fields::All(self.take_span()));
        }
        let mut paths = Vec::new();
        loop {
            if self.is_word("from") {
                return Err(self.expected("a field, such as product.title, or *"));
            }
            if let Some(function) = self.function_name() {
                let start = self.take_span();
                let mut span = self.skip_parens(start);
                span = self.skip_arithmetic(span);
                span = self.skip_alias(span);
                self.record(Construct::Function(function), span);
            } else {
                let path = self.path("a field, such as product.title")?;
                let mut span = path.span;
                if self.is_arithmetic() {
                    span = self.skip_arithmetic(span);
                    self.record(Construct::Arithmetic, span);
                } else {
                    paths.push(path);
                }
                let alias = self.skip_alias(span);
                if alias.end != span.end {
                    self.record(Construct::Alias, Span::new(span.end, alias.end));
                }
            }
            if !self.eat_symbol(Symbol::Comma) {
                break;
            }
        }
        Ok(Fields::List(paths))
    }

    /// `conditions = term { ('AND' | 'OR') term }`; `OR` is recorded as
    /// unsupported, with the term after it.
    fn conditions(&mut self, out: &mut Vec<Condition>) -> Result<()> {
        self.term(out)?;
        loop {
            if self.eat_word("and") {
                self.term(out)?;
            } else if self.is_word("or") {
                let start = self.take_span();
                let mut ignored = Vec::new();
                self.term(&mut ignored)?;
                let span = start.to(self.previous_span());
                self.record(Construct::Or, span);
            } else {
                return Ok(());
            }
        }
    }

    /// One condition, or several in parentheses.
    fn term(&mut self, out: &mut Vec<Condition>) -> Result<()> {
        if self.is_word("not") {
            let start = self.take_span();
            let mut ignored = Vec::new();
            self.term(&mut ignored)?;
            let span = start.to(self.previous_span());
            self.record(Construct::Not, span);
            return Ok(());
        }
        if self.is_word("exists") {
            let start = self.take_span();
            if !self.is_symbol(Symbol::LeftParen) {
                return Err(self.expected("( after EXISTS"));
            }
            let span = self.skip_parens(start);
            self.record(Construct::Subquery, span);
            return Ok(());
        }
        if self.is_symbol(Symbol::LeftParen) {
            if self
                .word_at(1)
                .is_some_and(|word| word.eq_ignore_ascii_case("select"))
            {
                let start = self.span();
                let span = self.skip_parens(start);
                let span = self.skip_comparison(span);
                self.record(Construct::Subquery, span);
                return Ok(());
            }
            if self.depth == MAX_DEPTH {
                return Err(self.error(format!(
                    "conditions are nested more than {MAX_DEPTH} parentheses deep"
                )));
            }
            self.next();
            self.depth += 1;
            self.conditions(out)?;
            self.depth -= 1;
            self.expect_symbol(Symbol::RightParen, ") to close the (")?;
            return Ok(());
        }
        if self.is_word("purchasable") {
            out.push(Condition::Purchasable(self.take_span()));
            return Ok(());
        }
        if let Some(function) = self.function_name() {
            let start = self.take_span();
            let span = self.skip_parens(start);
            let span = self.skip_comparison(span);
            self.record(Construct::Function(function), span);
            return Ok(());
        }

        let field = self.path("a condition, such as product IN CATEGORY $category")?;
        let start = field.span;
        if field.parts.len() == 1 && field.key.is_none() {
            let entity = field.parts.into_iter().next().expect("one part");
            if self.is_word("in")
                && self
                    .word_at(1)
                    .is_some_and(|w| w.eq_ignore_ascii_case("category"))
            {
                self.next();
                self.next();
                let tree = self.eat_word("tree");
                let category = self.value()?;
                let span = start.to(category.span());
                out.push(Condition::InCategory {
                    entity,
                    tree,
                    category,
                    span,
                });
                return Ok(());
            }
            if self.eat_word("matches") {
                if self.eat_word("text") {
                    let text = self.value()?;
                    let span = start.to(text.span());
                    out.push(Condition::MatchesText { entity, text, span });
                } else {
                    let filters = self.value()?;
                    let span = start.to(filters.span());
                    out.push(Condition::Matches {
                        entity,
                        filters,
                        span,
                    });
                }
                return Ok(());
            }
            let field = Path {
                span: entity.span,
                parts: vec![entity],
                key: None,
            };
            return self.comparison(field, out);
        }
        self.comparison(field, out)
    }

    /// What follows a field in a condition.
    fn comparison(&mut self, field: Path, out: &mut Vec<Condition>) -> Result<()> {
        let start = field.span;
        if self.eat_symbol(Symbol::Equals) {
            let value = self.value()?;
            let span = start.to(value.span());
            out.push(Condition::Equals { field, value, span });
            return Ok(());
        }
        if self.eat_word("in") {
            if self.is_symbol(Symbol::LeftParen)
                && self
                    .word_at(1)
                    .is_some_and(|w| w.eq_ignore_ascii_case("select"))
            {
                let paren = self.span();
                let span = self.skip_parens(paren);
                self.record(Construct::Subquery, start.to(span));
                return Ok(());
            }
            let values = if let Some((Token::Param(_), _)) = self.peek() {
                match self.value()? {
                    Value::Param(name) => Values::Param(name),
                    _ => unreachable!("a parameter token reads as a parameter"),
                }
            } else {
                self.expect_symbol(Symbol::LeftParen, "( and values, or a $parameter, after IN")?;
                let mut values = vec![self.value()?];
                while self.eat_symbol(Symbol::Comma) {
                    values.push(self.value()?);
                }
                self.expect_symbol(Symbol::RightParen, ", or ) in the list of values")?;
                Values::List(values)
            };
            let span = start.to(self.previous_span());
            out.push(Condition::In {
                field,
                values,
                span,
            });
            return Ok(());
        }
        if self.eat_word("between") {
            let low = self.value()?;
            self.expect_word("and", "AND between the two bounds")?;
            let high = self.value()?;
            let span = start.to(high.span());
            out.push(Condition::Between {
                field,
                low,
                high,
                span,
            });
            return Ok(());
        }
        if let Some((Token::Symbol(symbol), _)) = self.peek() {
            let symbol = *symbol;
            if matches!(
                symbol,
                Symbol::Less
                    | Symbol::LessEqual
                    | Symbol::Greater
                    | Symbol::GreaterEqual
                    | Symbol::NotEquals
            ) {
                self.next();
                self.operand()?;
                let span = start.to(self.previous_span());
                self.record(Construct::Comparison(symbol.text().to_owned()), span);
                return Ok(());
            }
        }
        if self.is_word("like") || self.is_word("ilike") {
            self.next();
            self.operand()?;
            let span = start.to(self.previous_span());
            self.record(Construct::Like, span);
            return Ok(());
        }
        if self.is_word("is") {
            self.next();
            self.eat_word("not");
            self.expect_word("null", "NULL after IS")?;
            let span = start.to(self.previous_span());
            self.record(Construct::IsNull, span);
            return Ok(());
        }
        if self.is_word("not") {
            let span = self.skip_condition(start);
            self.record(Construct::Not, span);
            return Ok(());
        }
        if self.is_arithmetic() {
            let span = self.skip_condition(start);
            self.record(Construct::Arithmetic, span);
            return Ok(());
        }
        Err(self.expected(if field.parts.len() == 1 {
            "IN CATEGORY, MATCHES, =, IN or BETWEEN"
        } else {
            "=, IN or BETWEEN after the field"
        }))
    }

    /// `order = key [ 'ASC' | 'DESC' ] { ',' key [ 'ASC' | 'DESC' ] }`
    fn order(&mut self, out: &mut Vec<Order>) -> Result<()> {
        loop {
            let key = if let Some(function) = self.function_name() {
                let start = self.take_span();
                let span = self.skip_parens(start);
                self.record(Construct::Function(function), span);
                None
            } else if self.word_at(0).is_some_and(is_clause) {
                return Err(self.expected("what to order by, such as rank or product.price['EUR']"));
            } else if self.symbol_at(1) == Some(Symbol::Dot) {
                Some(Key::Field(self.path("a field to order by")?))
            } else {
                Some(Key::Word(self.name(
                    "what to order by, such as rank or product.price['EUR']",
                )?))
            };
            let descending = self.eat_word("desc");
            let explicit = descending || self.eat_word("asc");
            if let Some(key) = key {
                let span = match &key {
                    Key::Field(path) => path.span,
                    Key::Word(name) => name.span,
                }
                .to(self.previous_span());
                out.push(Order {
                    key,
                    descending,
                    explicit,
                    span,
                });
            }
            if !self.eat_symbol(Symbol::Comma) {
                return Ok(());
            }
        }
    }

    /// `size = 'LIMIT' value | 'PAGE' value 'SIZE' value`
    fn size(&mut self) -> Result<Size> {
        if self.eat_word("limit") {
            return Ok(Size::Limit(self.value()?));
        }
        self.expect_word("page", "LIMIT or PAGE")?;
        let page = self.value()?;
        self.expect_word("size", "SIZE after the page")?;
        let size = self.value()?;
        Ok(Size::Page { page, size })
    }

    /// `path = name { '.' name } [ '[' value ']' ]`
    fn path(&mut self, what: &str) -> Result<Path> {
        let first = self.name(what)?;
        let start = first.span;
        let mut parts = vec![first];
        while self.eat_symbol(Symbol::Dot) {
            parts.push(self.name("a name after the dot")?);
        }
        let key = if self.eat_symbol(Symbol::LeftBracket) {
            let key = self.value()?;
            self.expect_symbol(Symbol::RightBracket, "] after the key")?;
            Some(key)
        } else {
            None
        };
        Ok(Path {
            parts,
            key,
            span: start.to(self.previous_span()),
        })
    }

    /// `value = parameter | string | number | 'TRUE' | 'FALSE'`
    fn value(&mut self) -> Result<Value> {
        let Some((token, span)) = self.peek().cloned() else {
            return Err(self.expected("a value: a $parameter, a 'string', a number, TRUE or FALSE"));
        };
        let value = match token {
            Token::Param(name) => {
                if !self.params.iter().any(|param| param.text == name) {
                    return Err(Error::new(
                        format!(
                            "${name} is not a parameter of this shape: declare it \
                             in the parentheses after the shape's name"
                        ),
                        span,
                    ));
                }
                Value::Param(Name { text: name, span })
            }
            Token::Str(text) => Value::Str(text, span),
            Token::Number(number) => Value::Number(number, span),
            Token::Symbol(Symbol::Minus) => {
                if let Some((Token::Number(number), end)) = self.tokens.get(self.at + 1).cloned() {
                    self.at += 1;
                    Value::Number(format!("-{number}"), span.to(end))
                } else {
                    return Err(self.expected("a number after -"));
                }
            }
            Token::Word(word) if word.eq_ignore_ascii_case("true") => Value::Bool(true, span),
            Token::Word(word) if word.eq_ignore_ascii_case("false") => Value::Bool(false, span),
            Token::Word(word) if word.eq_ignore_ascii_case("null") => {
                return Err(Error::new(
                    "shapes have no NULL: leave the condition out, or use a $parameter",
                    span,
                ));
            }
            Token::Word(_) => {
                return Err(Error::new(
                    "compare with a value: a $parameter, a 'string' in single \
                     quotes, a number, TRUE or FALSE",
                    span,
                ));
            }
            _ => {
                return Err(
                    self.expected("a value: a $parameter, a 'string', a number, TRUE or FALSE")
                );
            }
        };
        self.at += 1;
        Ok(value)
    }

    /// What a comparison compares with, when only skipping it: a value or
    /// a field.
    fn operand(&mut self) -> Result<()> {
        match self.peek() {
            Some((Token::Word(word), _))
                if !["true", "false", "null"]
                    .iter()
                    .any(|w| word.eq_ignore_ascii_case(w)) =>
            {
                self.path("a value or a field")?;
                Ok(())
            }
            Some((Token::Symbol(Symbol::LeftParen), _)) => {
                let start = self.span();
                self.skip_parens(start);
                Ok(())
            }
            Some((Token::Word(_), _)) => {
                // TRUE, FALSE or NULL: fine to skip.
                self.at += 1;
                Ok(())
            }
            _ => self.value().map(drop),
        }
    }

    /// Any word, as a name: keywords too, so `limit` can name a parameter.
    fn name(&mut self, what: &str) -> Result<Name> {
        match self.peek().cloned() {
            Some((Token::Word(text), span)) => {
                self.at += 1;
                Ok(Name { text, span })
            }
            Some((Token::Str(text), span)) => Err(Error::new(
                format!("names need no quotes: write {text} rather than '{text}'"),
                span,
            )),
            _ => Err(self.expected(what)),
        }
    }

    // ---- skipping what is recorded as unsupported ----

    fn record(&mut self, what: Construct, span: Span) {
        self.unsupported.push(Unsupported {
            what,
            text: self.text[span.start..span.end].to_owned(),
            span,
        });
    }

    /// From `(` to its `)`; returns the span from `start` to it. Counts
    /// parentheses rather than recursing, so depth costs no stack.
    fn skip_parens(&mut self, start: Span) -> Span {
        let mut depth = 0usize;
        let mut end = start;
        while let Some((token, span)) = self.peek() {
            let span = *span;
            match token {
                Token::Symbol(Symbol::LeftParen) => depth += 1,
                Token::Symbol(Symbol::RightParen) => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        self.at += 1;
                        return start.to(span);
                    }
                }
                _ if depth == 0 => return start.to(end),
                _ => {}
            }
            end = span;
            self.at += 1;
        }
        start.to(end)
    }

    /// Up to the next clause keyword, `;` or the end, outside parentheses.
    fn skip_clause(&mut self, start: Span) -> Span {
        self.skip_while(start, |parser| {
            !CLAUSES.iter().any(|word| parser.is_word(word)) && !parser.is_symbol(Symbol::Semicolon)
        })
    }

    /// Up to the end of the current condition.
    fn skip_condition(&mut self, start: Span) -> Span {
        self.skip_while(start, |parser| {
            !CLAUSES.iter().any(|word| parser.is_word(word))
                && !parser.is_word("and")
                && !parser.is_word("or")
                && !parser.is_symbol(Symbol::Semicolon)
                && !parser.is_symbol(Symbol::RightParen)
        })
    }

    fn skip_while(&mut self, start: Span, go_on: impl Fn(&Self) -> bool) -> Span {
        let mut end = start;
        while self.peek().is_some() && go_on(self) {
            if self.is_symbol(Symbol::LeftParen) {
                let paren = self.span();
                end = self.skip_parens(paren);
            } else {
                end = self.take_span();
            }
        }
        start.to(end)
    }

    /// A comparison after a skipped call or subquery: `COUNT(x) > 3`.
    fn skip_comparison(&mut self, span: Span) -> Span {
        if self.is_symbol(Symbol::Equals)
            || self.is_word("in")
            || self.is_word("between")
            || matches!(
                self.peek(),
                Some((
                    Token::Symbol(
                        Symbol::Less
                            | Symbol::LessEqual
                            | Symbol::Greater
                            | Symbol::GreaterEqual
                            | Symbol::NotEquals
                    ),
                    _
                ))
            )
        {
            return self.skip_condition(span);
        }
        span
    }

    fn is_arithmetic(&self) -> bool {
        matches!(
            self.peek(),
            Some((
                Token::Symbol(Symbol::Plus | Symbol::Minus | Symbol::Star | Symbol::Slash),
                _
            ))
        )
    }

    /// Arithmetic after a field: `product.price * 2`.
    fn skip_arithmetic(&mut self, mut span: Span) -> Span {
        while self.is_arithmetic() {
            span = span.to(self.take_span());
            match self.peek() {
                Some((Token::Symbol(Symbol::LeftParen), _)) => {
                    let paren = self.span();
                    span = span.to(self.skip_parens(paren));
                }
                Some(_) => {
                    span = span.to(self.take_span());
                    while self.is_symbol(Symbol::Dot) {
                        self.next();
                        if self.peek().is_some() {
                            span = span.to(self.take_span());
                        }
                    }
                }
                None => break,
            }
        }
        span
    }

    /// `AS alias` after a field.
    fn skip_alias(&mut self, span: Span) -> Span {
        if self.is_word("as") && matches!(self.tokens.get(self.at + 1), Some((Token::Word(_), _))) {
            self.next();
            return span.to(self.take_span());
        }
        span
    }

    /// A word directly followed by `(`, other than a keyword the grammar
    /// gives a parenthesis to: a function call, upper-cased.
    fn function_name(&self) -> Option<String> {
        let word = self.word_at(0)?;
        if self.symbol_at(1) != Some(Symbol::LeftParen) {
            return None;
        }
        Some(word.to_uppercase())
    }

    // ---- tokens ----

    fn peek(&self) -> Option<&(Token, Span)> {
        self.tokens.get(self.at)
    }

    fn next(&mut self) -> Option<(Token, Span)> {
        let token = self.tokens.get(self.at).cloned();
        if token.is_some() {
            self.at += 1;
        }
        token
    }

    /// Takes the next token, returning its span.
    fn take_span(&mut self) -> Span {
        let span = self.span();
        self.at += 1;
        span
    }

    /// The span of the next token, or an empty one at the end.
    fn span(&self) -> Span {
        match self.peek() {
            Some((_, span)) => *span,
            None => Span::new(self.text.len(), self.text.len()),
        }
    }

    fn previous_span(&self) -> Span {
        match self.at.checked_sub(1).and_then(|at| self.tokens.get(at)) {
            Some((_, span)) => *span,
            None => Span::new(0, 0),
        }
    }

    fn word_at(&self, ahead: usize) -> Option<&str> {
        match self.tokens.get(self.at + ahead) {
            Some((Token::Word(word), _)) => Some(word),
            _ => None,
        }
    }

    fn symbol_at(&self, ahead: usize) -> Option<Symbol> {
        match self.tokens.get(self.at + ahead) {
            Some((Token::Symbol(symbol), _)) => Some(*symbol),
            _ => None,
        }
    }

    fn is_word(&self, keyword: &str) -> bool {
        self.word_at(0)
            .is_some_and(|word| word.eq_ignore_ascii_case(keyword))
    }

    fn eat_word(&mut self, keyword: &str) -> bool {
        let found = self.is_word(keyword);
        if found {
            self.at += 1;
        }
        found
    }

    fn expect_word(&mut self, keyword: &str, what: &str) -> Result<()> {
        if self.eat_word(keyword) {
            Ok(())
        } else {
            Err(self.expected(what))
        }
    }

    fn is_symbol(&self, symbol: Symbol) -> bool {
        self.symbol_at(0) == Some(symbol)
    }

    fn eat_symbol(&mut self, symbol: Symbol) -> bool {
        let found = self.is_symbol(symbol);
        if found {
            self.at += 1;
        }
        found
    }

    fn expect_symbol(&mut self, symbol: Symbol, what: &str) -> Result<()> {
        if self.eat_symbol(symbol) {
            Ok(())
        } else {
            Err(self.expected(what))
        }
    }

    // ---- errors ----

    fn error(&self, message: impl Into<String>) -> Error {
        Error::new(message, self.span())
    }

    /// "expected …, found …" at the next token.
    fn expected(&self, what: &str) -> Error {
        let found = match self.peek() {
            None => "the end of the shape".to_owned(),
            Some((token, _)) => describe(token),
        };
        self.error(format!("expected {what}, found {found}"))
    }
}

fn describe(token: &Token) -> String {
    match token {
        Token::Word(word) => word.clone(),
        Token::Param(name) => format!("${name}"),
        Token::Str(text) => format!("the string '{text}'"),
        Token::Number(number) => format!("the number {number}"),
        Token::Symbol(symbol) => symbol.text().to_owned(),
    }
}
