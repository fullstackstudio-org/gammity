//! A small, tolerant reader for the table literals of Astra Lua scripts.
//!
//! Astra 4 and older were configured with a Lua script:
//!
//! ```lua
//! sat = dvb_tune({ type = "S2", adapter = 0, tp = "11766:H:27500", lnb = "9750:10600:11700" })
//! cam = newcamd({ name = "cam", host = "198.51.100.5", port = 15000, user = "u", pass = "p" })
//! make_channel({ name = "News", input = { "dvb://sat#pnr=101&cam=cam" },
//!                output = { "udp://239.255.1.1:1234" } })
//! ```
//!
//! Nothing is executed. The reader understands statements of the form `[local] name = f(...)`,
//! `f(...)`, `f{...}` and `[local] name = <literal>`, where the arguments are table
//! constructors, strings, numbers, booleans, `nil` and names. Everything else (functions,
//! loops, conditions, string concatenation, ...) is skipped and returned as
//! [`Statement::Skipped`] so the caller can report it.

use std::collections::BTreeMap;

/// One expression the reader understands.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Expr {
    /// `nil`.
    Nil,
    /// `true` / `false`.
    Bool(bool),
    /// A number.
    Num(f64),
    /// A string.
    Str(String),
    /// A table constructor: positional and keyed fields in source order.
    Table(Vec<(Option<String>, Expr)>),
    /// A bare name (a variable).
    Ref(String),
    /// A function call.
    Call(Call),
    /// Something the reader does not evaluate; the text describes it.
    Other(String),
}

/// A function call with its arguments.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Call {
    /// Dotted function name, for example `dvb_tune` or `astra.version`.
    pub(crate) func: String,
    /// The arguments.
    pub(crate) args: Vec<Expr>,
}

/// One top-level statement.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Statement {
    /// `[local] a, b = x, y`.
    Assign {
        line: usize,
        names: Vec<String>,
        values: Vec<Expr>,
    },
    /// `f(...)`.
    Call { line: usize, call: Call },
    /// A statement that was not understood; `what` names it.
    Skipped { line: usize, what: String },
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Name(String),
    Str(String),
    Num(f64),
    Sym(&'static str),
    Eof,
}

#[derive(Debug, Clone)]
struct Token {
    tok: Tok,
    line: usize,
}

/// Errors that stop the tokenizer (an unterminated string or comment).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LexError {
    pub(crate) line: usize,
    pub(crate) message: String,
}

const SYMBOLS: &[&str] = &[
    "...", "..", "==", "~=", "<=", ">=", "::", "//", "<<", ">>", "(", ")", "{", "}", "[", "]", "=",
    ",", ";", ".", ":", "+", "-", "*", "/", "%", "^", "#", "<", ">", "~", "&", "|",
];

fn lex(src: &str) -> Result<Vec<Token>, LexError> {
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut line = 1;
    let mut out = Vec::new();
    while i < chars.len() {
        let c = chars[i];
        if c == '\n' {
            line += 1;
            i += 1;
            continue;
        }
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        // Comments: `--` to the end of the line, or `--[[ ... ]]` / `--[==[ ... ]==]`.
        if c == '-' && chars.get(i + 1) == Some(&'-') {
            i += 2;
            if let Some(level) = long_bracket_level(&chars, i) {
                let start_line = line;
                let (_, next, lines) = read_long(&chars, i, level).ok_or_else(|| LexError {
                    line: start_line,
                    message: "unterminated block comment".to_owned(),
                })?;
                line += lines;
                i = next;
            } else {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            continue;
        }
        if c == '['
            && let Some(level) = long_bracket_level(&chars, i)
        {
            let start_line = line;
            let (text, next, lines) = read_long(&chars, i, level).ok_or_else(|| LexError {
                line: start_line,
                message: "unterminated long string".to_owned(),
            })?;
            out.push(Token {
                tok: Tok::Str(text),
                line: start_line,
            });
            line += lines;
            i = next;
            continue;
        }
        if c == '"' || c == '\'' {
            let start_line = line;
            let (text, next) = read_quoted(&chars, i).ok_or_else(|| LexError {
                line: start_line,
                message: "unterminated string".to_owned(),
            })?;
            out.push(Token {
                tok: Tok::Str(text),
                line: start_line,
            });
            i = next;
            continue;
        }
        if c.is_ascii_digit() || (c == '.' && chars.get(i + 1).is_some_and(char::is_ascii_digit)) {
            let start = i;
            if c == '0' && matches!(chars.get(i + 1), Some('x' | 'X')) {
                i += 2;
                while i < chars.len() && chars[i].is_ascii_hexdigit() {
                    i += 1;
                }
                let text: String = chars[start + 2..i].iter().collect();
                let n = u64::from_str_radix(&text, 16).unwrap_or(0);
                #[allow(clippy::cast_precision_loss)]
                out.push(Token {
                    tok: Tok::Num(n as f64),
                    line,
                });
                continue;
            }
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric()
                    || chars[i] == '.'
                    || ((chars[i] == '-' || chars[i] == '+') && matches!(chars[i - 1], 'e' | 'E')))
            {
                i += 1;
            }
            let text: String = chars[start..i].iter().collect();
            out.push(Token {
                tok: Tok::Num(text.parse().unwrap_or(f64::NAN)),
                line,
            });
            continue;
        }
        if c.is_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            out.push(Token {
                tok: Tok::Name(chars[start..i].iter().collect()),
                line,
            });
            continue;
        }
        let rest: String = chars[i..chars.len().min(i + 3)].iter().collect();
        if let Some(sym) = SYMBOLS.iter().find(|s| rest.starts_with(**s)) {
            out.push(Token {
                tok: Tok::Sym(sym),
                line,
            });
            i += sym.chars().count();
            continue;
        }
        // An unknown character: keep it as a symbol-less name so the parser skips it.
        out.push(Token {
            tok: Tok::Name(c.to_string()),
            line,
        });
        i += 1;
    }
    out.push(Token {
        tok: Tok::Eof,
        line,
    });
    Ok(out)
}

/// The level of a long bracket `[[` / `[=[` starting at `i`.
fn long_bracket_level(chars: &[char], i: usize) -> Option<usize> {
    if chars.get(i) != Some(&'[') {
        return None;
    }
    let mut j = i + 1;
    while chars.get(j) == Some(&'=') {
        j += 1;
    }
    (chars.get(j) == Some(&'[')).then_some(j - i - 1)
}

/// Reads a long bracket body from `i` (the opening `[`). Returns the text, the index after
/// the closing bracket and the number of newlines.
fn read_long(chars: &[char], i: usize, level: usize) -> Option<(String, usize, usize)> {
    let mut j = i + level + 2;
    // A newline right after the opening bracket is skipped.
    let mut lines = 0;
    if chars.get(j) == Some(&'\n') {
        j += 1;
        lines += 1;
    }
    let start = j;
    while j < chars.len() {
        if chars[j] == ']' {
            let mut k = j + 1;
            let mut eq = 0;
            while chars.get(k) == Some(&'=') {
                eq += 1;
                k += 1;
            }
            if eq == level && chars.get(k) == Some(&']') {
                let text: String = chars[start..j].iter().collect();
                return Some((text, k + 1, lines));
            }
        }
        if chars[j] == '\n' {
            lines += 1;
        }
        j += 1;
    }
    None
}

fn read_quoted(chars: &[char], i: usize) -> Option<(String, usize)> {
    let quote = chars[i];
    let mut out = String::new();
    let mut j = i + 1;
    while j < chars.len() {
        let c = chars[j];
        if c == quote {
            return Some((out, j + 1));
        }
        if c == '\n' {
            return None;
        }
        if c == '\\' {
            j += 1;
            let e = *chars.get(j)?;
            match e {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                'a' | 'b' | 'f' | 'v' => {}
                '0'..='9' => {
                    let mut n = 0u32;
                    let mut k = 0;
                    while k < 3 && chars.get(j).is_some_and(char::is_ascii_digit) {
                        n = n * 10 + chars[j].to_digit(10).unwrap_or(0);
                        j += 1;
                        k += 1;
                    }
                    if let Some(ch) = char::from_u32(n) {
                        out.push(ch);
                    }
                    continue;
                }
                other => out.push(other),
            }
            j += 1;
            continue;
        }
        out.push(c);
        j += 1;
    }
    None
}

const BLOCK_OPENERS: &[&str] = &["function", "if", "for", "while", "do", "repeat"];

struct Parser {
    toks: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> &Tok {
        &self.toks[self.pos].tok
    }

    fn peek_at(&self, n: usize) -> &Tok {
        let i = (self.pos + n).min(self.toks.len() - 1);
        &self.toks[i].tok
    }

    fn line(&self) -> usize {
        self.toks[self.pos].line
    }

    fn bump(&mut self) -> Tok {
        let t = self.toks[self.pos].tok.clone();
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
        t
    }

    fn eat(&mut self, sym: &str) -> bool {
        if matches!(self.peek(), Tok::Sym(s) if *s == sym) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn is_sym(&self, sym: &str) -> bool {
        matches!(self.peek(), Tok::Sym(s) if *s == sym)
    }

    fn statements(&mut self) -> Vec<Statement> {
        let mut out = Vec::new();
        loop {
            while self.eat(";") {}
            if *self.peek() == Tok::Eof {
                break;
            }
            let line = self.line();
            let start = self.pos;
            match self.statement() {
                Some(s) => out.push(s),
                None => {
                    self.pos = start;
                    let what = self.describe_and_skip();
                    out.push(Statement::Skipped { line, what });
                }
            }
        }
        out
    }

    fn statement(&mut self) -> Option<Statement> {
        let line = self.line();
        if let Tok::Name(n) = self.peek()
            && BLOCK_OPENERS.contains(&n.as_str())
        {
            return None;
        }
        let is_local = matches!(self.peek(), Tok::Name(n) if n == "local");
        if is_local {
            self.bump();
            if matches!(self.peek(), Tok::Name(n) if n == "function") {
                return None;
            }
        }
        // `name[, name] = values` or a call.
        let first = match self.bump() {
            Tok::Name(n) => n,
            _ => return None,
        };
        let mut names = vec![first.clone()];
        let mut dotted = first;
        // Dotted name (only valid as a call target or assignment target).
        while self.is_sym(".") || self.is_sym(":") {
            self.bump();
            match self.bump() {
                Tok::Name(n) => {
                    dotted.push('.');
                    dotted.push_str(&n);
                }
                _ => return None,
            }
        }
        if self.is_sym("(") || self.is_sym("{") || matches!(self.peek(), Tok::Str(_)) {
            let call = self.call_args(dotted)?;
            self.ensure_statement_end(line)?;
            return Some(Statement::Call { line, call });
        }
        if dotted.contains('.') {
            return None;
        }
        while self.eat(",") {
            match self.bump() {
                Tok::Name(n) => names.push(n),
                _ => return None,
            }
        }
        if is_local && !self.is_sym("=") {
            // `local a, b` without values.
            self.ensure_statement_end(line)?;
            return Some(Statement::Assign {
                line,
                names,
                values: Vec::new(),
            });
        }
        if !self.eat("=") {
            return None;
        }
        let mut values = vec![self.expr()?];
        while self.eat(",") {
            values.push(self.expr()?);
        }
        self.ensure_statement_end(line)?;
        Some(Statement::Assign {
            line,
            names,
            values,
        })
    }

    /// The statement must end here: `;`, the end of the file or a token on a later line.
    fn ensure_statement_end(&mut self, _line: usize) -> Option<()> {
        match self.peek() {
            Tok::Eof => Some(()),
            Tok::Sym(";") => Some(()),
            Tok::Name(_) => Some(()),
            _ => None,
        }
    }

    fn call_args(&mut self, func: String) -> Option<Call> {
        let args = if self.eat("(") {
            let mut args = Vec::new();
            if !self.eat(")") {
                args.push(self.expr()?);
                while self.eat(",") {
                    args.push(self.expr()?);
                }
                if !self.eat(")") {
                    return None;
                }
            }
            args
        } else if self.is_sym("{") {
            vec![self.table()?]
        } else if let Tok::Str(s) = self.peek().clone() {
            self.bump();
            vec![Expr::Str(s)]
        } else {
            return None;
        };
        Some(Call { func, args })
    }

    fn expr(&mut self) -> Option<Expr> {
        let e = self.simple_expr()?;
        // Operators are not evaluated: consume the whole expression and describe it.
        if let Tok::Sym(s) = self.peek()
            && matches!(
                *s,
                ".." | "+" | "-" | "*" | "/" | "%" | "^" | "==" | "~=" | "<" | ">" | "<=" | ">="
            )
        {
            let op = *s;
            while let Tok::Sym(s) = self.peek() {
                if matches!(*s, "," | ")" | "}" | ";" | "]") {
                    break;
                }
                self.bump();
                self.simple_expr()?;
            }
            return Some(Expr::Other(format!("an expression with `{op}`")));
        }
        if matches!(self.peek(), Tok::Name(n) if n == "and" || n == "or") {
            while matches!(self.peek(), Tok::Name(n) if n == "and" || n == "or") {
                self.bump();
                self.simple_expr()?;
            }
            return Some(Expr::Other("a logical expression".to_owned()));
        }
        Some(e)
    }

    fn simple_expr(&mut self) -> Option<Expr> {
        match self.peek().clone() {
            Tok::Str(s) => {
                self.bump();
                Some(Expr::Str(s))
            }
            Tok::Num(n) => {
                self.bump();
                Some(Expr::Num(n))
            }
            Tok::Sym("{") => self.table(),
            Tok::Sym("-") => {
                self.bump();
                match self.simple_expr()? {
                    Expr::Num(n) => Some(Expr::Num(-n)),
                    _ => Some(Expr::Other("a negated expression".to_owned())),
                }
            }
            Tok::Sym("(") => {
                self.bump();
                let e = self.expr()?;
                self.eat(")").then_some(e)
            }
            Tok::Name(n) => match n.as_str() {
                "nil" => {
                    self.bump();
                    Some(Expr::Nil)
                }
                "true" => {
                    self.bump();
                    Some(Expr::Bool(true))
                }
                "false" => {
                    self.bump();
                    Some(Expr::Bool(false))
                }
                "not" => {
                    self.bump();
                    self.simple_expr()?;
                    Some(Expr::Other("a `not` expression".to_owned()))
                }
                "function" => None,
                _ => {
                    self.bump();
                    let mut dotted = n;
                    let mut indexed = false;
                    loop {
                        if self.is_sym(".") || self.is_sym(":") {
                            self.bump();
                            match self.bump() {
                                Tok::Name(m) => {
                                    dotted.push('.');
                                    dotted.push_str(&m);
                                }
                                _ => return None,
                            }
                        } else if self.is_sym("[") {
                            self.bump();
                            self.expr()?;
                            if !self.eat("]") {
                                return None;
                            }
                            indexed = true;
                        } else {
                            break;
                        }
                    }
                    if self.is_sym("(") || self.is_sym("{") || matches!(self.peek(), Tok::Str(_)) {
                        let call = self.call_args(dotted)?;
                        return Some(Expr::Call(call));
                    }
                    if indexed {
                        return Some(Expr::Other(format!("an indexed value of `{dotted}`")));
                    }
                    Some(Expr::Ref(dotted))
                }
            },
            _ => None,
        }
    }

    fn table(&mut self) -> Option<Expr> {
        if !self.eat("{") {
            return None;
        }
        let mut fields = Vec::new();
        loop {
            if self.eat("}") {
                return Some(Expr::Table(fields));
            }
            if self.is_sym("[") {
                self.bump();
                let key = self.expr()?;
                if !self.eat("]") || !self.eat("=") {
                    return None;
                }
                let value = self.expr()?;
                let key = match key {
                    Expr::Str(s) => s,
                    Expr::Num(n) => format_num(n),
                    _ => return None,
                };
                fields.push((Some(key), value));
            } else if matches!(self.peek(), Tok::Name(_))
                && matches!(self.peek_at(1), Tok::Sym("="))
            {
                let Tok::Name(key) = self.bump() else {
                    return None;
                };
                self.bump();
                let value = self.expr()?;
                fields.push((Some(key), value));
            } else {
                fields.push((None, self.expr()?));
            }
            if !(self.eat(",") || self.eat(";")) {
                return self.eat("}").then_some(Expr::Table(fields));
            }
        }
    }

    /// Skips a statement the parser does not understand and says what it was. A block
    /// (`function ... end`, `if ... end`, loops) is skipped as a whole; anything else up to
    /// the first token on a later line outside brackets.
    fn describe_and_skip(&mut self) -> String {
        let start_line = self.line();
        let first = match self.peek() {
            Tok::Name(n) => n.clone(),
            Tok::Str(_) => "a string".to_owned(),
            Tok::Num(_) => "a number".to_owned(),
            Tok::Sym(s) => (*s).to_owned(),
            Tok::Eof => String::new(),
        };
        let opener = if first == "local" {
            match self.peek_at(1) {
                Tok::Name(n) if n == "function" => Some("function".to_owned()),
                _ => None,
            }
        } else {
            BLOCK_OPENERS
                .contains(&first.as_str())
                .then(|| first.clone())
        };
        if let Some(kw) = opener {
            let mut depth = 0usize;
            loop {
                match self.bump() {
                    Tok::Eof => break,
                    Tok::Name(n) => match n.as_str() {
                        "function" | "if" | "for" | "while" => depth += 1,
                        "do" if depth == 0 => depth += 1,
                        // `while/for ... do` already counted the loop.
                        "do" => {}
                        "repeat" => depth += 1,
                        "end" | "until" => {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                if n == "until" {
                                    // The condition of `until` runs to the end of the line.
                                    let line = self.line();
                                    while self.line() == line && *self.peek() != Tok::Eof {
                                        self.bump();
                                    }
                                }
                                break;
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            return format!("a `{kw}` block (Lua code is not executed)");
        }
        let mut depth = 0i32;
        loop {
            match self.peek() {
                Tok::Eof => break,
                Tok::Sym("(" | "{" | "[") => depth += 1,
                Tok::Sym(")" | "}" | "]") => depth -= 1,
                _ => {}
            }
            self.bump();
            if depth <= 0 && self.line() > start_line {
                break;
            }
        }
        if first.is_empty() {
            "an unreadable statement".to_owned()
        } else {
            format!("a statement starting with `{first}`")
        }
    }
}

fn format_num(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{n:.0}")
    } else {
        n.to_string()
    }
}

/// Parses a script into statements.
pub(crate) fn parse(src: &str) -> Result<Vec<Statement>, LexError> {
    let toks = lex(src)?;
    let mut parser = Parser { toks, pos: 0 };
    Ok(parser.statements())
}

/// Literal values of simple variables (`local group = "239.1.1.1"`), for resolving
/// references in later statements.
pub(crate) type Vars = BTreeMap<String, Expr>;

/// Converts an expression to JSON. Names are looked up in `vars` (literal values) and
/// otherwise become `{"$ref": "name"}`; expressions that were not evaluated become
/// `{"$unsupported": "..."}`.
pub(crate) fn to_json(expr: &Expr, vars: &Vars) -> serde_json::Value {
    use serde_json::{Map, Value, json};
    match expr {
        Expr::Nil => Value::Null,
        Expr::Bool(b) => Value::Bool(*b),
        Expr::Num(n) => {
            if n.fract() == 0.0 && n.abs() < 9e15 {
                #[allow(clippy::cast_possible_truncation)]
                let i = *n as i64;
                json!(i)
            } else {
                serde_json::Number::from_f64(*n).map_or(Value::Null, Value::Number)
            }
        }
        Expr::Str(s) => Value::String(s.clone()),
        Expr::Ref(name) => match vars.get(name) {
            Some(value) => to_json(value, &Vars::new()),
            None => json!({ "$ref": name }),
        },
        Expr::Call(call) => json!({ "$call": call.func }),
        Expr::Other(what) => json!({ "$unsupported": what }),
        Expr::Table(fields) => {
            if fields.iter().all(|(k, _)| k.is_none()) {
                Value::Array(fields.iter().map(|(_, v)| to_json(v, vars)).collect())
            } else {
                let mut map = Map::new();
                let mut index = 0;
                for (key, value) in fields {
                    let key = key.clone().unwrap_or_else(|| {
                        index += 1;
                        index.to_string()
                    });
                    map.insert(key, to_json(value, vars));
                }
                Value::Object(map)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn calls_assignments_and_tables() {
        let src = r#"
-- a comment
local sat = dvb_tune({ type = "S2", adapter = 0, tp = "11766:H:27500", ["budget"] = true })
cam = newcamd { name = 'cam', port = 0x3A98, key = [[0102]] }
make_channel({
    name = "News", -- trailing comment
    input = { "dvb://sat#pnr=101", },
    output = { "udp://239.255.1.1:1234" };
})
log.set({ debug = false })
"#;
        let statements = parse(src).expect("lexes");
        assert_eq!(statements.len(), 4, "{statements:?}");
        let Statement::Assign {
            names,
            values,
            line,
        } = &statements[0]
        else {
            panic!("{statements:?}")
        };
        assert_eq!(*line, 3);
        assert_eq!(names, &["sat"]);
        let Expr::Call(call) = &values[0] else {
            panic!()
        };
        assert_eq!(call.func, "dvb_tune");
        assert_eq!(
            to_json(&call.args[0], &Vars::new()),
            json!({ "type": "S2", "adapter": 0, "tp": "11766:H:27500", "budget": true })
        );
        let Statement::Assign { values, .. } = &statements[1] else {
            panic!()
        };
        let Expr::Call(call) = &values[0] else {
            panic!()
        };
        assert_eq!(
            to_json(&call.args[0], &Vars::new()),
            json!({ "name": "cam", "port": 15000, "key": "0102" })
        );
        let Statement::Call { call, .. } = &statements[2] else {
            panic!()
        };
        assert_eq!(call.func, "make_channel");
        assert_eq!(
            to_json(&call.args[0], &Vars::new())["input"],
            json!(["dvb://sat#pnr=101"])
        );
        let Statement::Call { call, .. } = &statements[3] else {
            panic!()
        };
        assert_eq!(call.func, "log.set");
    }

    #[test]
    fn code_is_skipped_and_parsing_resumes() {
        let src = r#"
function f(x)
  if x then return 1 end
  for i = 1, 3 do print(i) end
end
for i = 1, 2 do
  make_channel({ name = "x" .. i })
end
a = b + c
make_channel({ name = "after" })
"#;
        let statements = parse(src).expect("lexes");
        let skipped: Vec<_> = statements
            .iter()
            .filter(|s| matches!(s, Statement::Skipped { .. }))
            .collect();
        assert_eq!(skipped.len(), 2, "{statements:?}");
        let Some(Statement::Assign { values, .. }) = statements.get(2) else {
            panic!("{statements:?}")
        };
        assert!(matches!(values[0], Expr::Other(_)));
        assert!(matches!(
            statements.last(),
            Some(Statement::Call { call, .. }) if call.func == "make_channel"
        ));
    }

    #[test]
    fn variables_resolve_to_literals() {
        let statements = parse("local g = \"239.1.1.1\"\nx = { g, other }").expect("lexes");
        let mut vars = Vars::new();
        if let Statement::Assign { names, values, .. } = &statements[0] {
            vars.insert(names[0].clone(), values[0].clone());
        }
        let Statement::Assign { values, .. } = &statements[1] else {
            panic!()
        };
        assert_eq!(
            to_json(&values[0], &vars),
            json!(["239.1.1.1", { "$ref": "other" }])
        );
    }

    #[test]
    fn unterminated_string_is_an_error() {
        let err = parse("a = \"oops\nb = 1").expect_err("fails");
        assert_eq!(err.line, 1);
    }
}
