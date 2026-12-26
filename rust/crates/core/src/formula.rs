use calamine::{open_workbook_auto_from_rs, Data, Reader};
use std::collections::{HashMap, HashSet};
use std::io::Cursor;

#[derive(Clone, Debug)]
pub enum Value {
    Number(f64),
    Text(String),
    Bool(bool),
    Error(String),
    Empty,
    Range(Vec<Vec<Value>>),
}

impl Value {
    fn err(code: &str) -> Value {
        Value::Error(code.to_string())
    }
    fn scalar(&self) -> &Value {
        match self {
            Value::Range(rows) => rows
                .first()
                .and_then(|r| r.first())
                .unwrap_or(&Value::Empty),
            _ => self,
        }
    }
    fn is_error(&self) -> bool {
        matches!(self.scalar(), Value::Error(_))
    }
    fn to_number(&self) -> Result<f64, String> {
        match self.scalar() {
            Value::Number(n) => Ok(*n),
            Value::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
            Value::Empty => Ok(0.0),
            Value::Text(s) => {
                let t = s.trim();
                if t.is_empty() {
                    return Ok(0.0);
                }
                t.parse::<f64>()
                    .map_err(|_| "#VALUE!".to_string())
            }
            Value::Error(e) => Err(e.clone()),
            Value::Range(_) => Err("#VALUE!".to_string()),
        }
    }
    fn to_text(&self) -> String {
        match self.scalar() {
            Value::Number(n) => {
                if n.fract() == 0.0 && n.abs() < 1e15 {
                    format!("{}", *n as i64)
                } else {
                    format!("{}", n)
                }
            }
            Value::Text(s) => s.clone(),
            Value::Bool(b) => if *b { "TRUE" } else { "FALSE" }.to_string(),
            Value::Empty => String::new(),
            Value::Error(e) => e.clone(),
            Value::Range(_) => String::new(),
        }
    }
    fn to_bool(&self) -> Result<bool, String> {
        match self.scalar() {
            Value::Bool(b) => Ok(*b),
            Value::Number(n) => Ok(*n != 0.0),
            Value::Empty => Ok(false),
            Value::Text(s) => {
                let t = s.trim();
                if t.eq_ignore_ascii_case("TRUE") {
                    return Ok(true);
                }
                if t.eq_ignore_ascii_case("FALSE") {
                    return Ok(false);
                }
                let n: f64 = t.parse().map_err(|_| "#VALUE!".to_string())?;
                Ok(n != 0.0)
            }
            Value::Error(e) => Err(e.clone()),
            Value::Range(_) => Err("#VALUE!".to_string()),
        }
    }
    pub fn to_display(&self) -> String {
        self.to_text()
    }
}

#[derive(Clone, Debug)]
enum Node {
    Lit(Value),
    Ref(RefNode),
    Name(String),
    Unary(char, Box<Node>),
    Binary(String, Box<Node>, Box<Node>),
    Call(String, Vec<Node>),
}

#[derive(Clone, Debug)]
struct RefNode {
    sheet: Option<String>,
    r1: u32,
    c1: u32,
    r2: u32,
    c2: u32,
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(f64),
    Str(String),
    Quote(String),
    Word(String),
    Err(String),
    Sym(char),
    Op(String),
    End,
}

fn is_word_start(c: char) -> bool {
    c.is_alphabetic() || c == '_' || c == '$' || c == '\\' || (c as u32) >= 0x80
}
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$' || c == '.' || (c as u32) >= 0x80
}

fn lex(s: &str) -> Result<Vec<Tok>, String> {
    let chars: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '"' {
            i += 1;
            let mut v = String::new();
            while i < chars.len() {
                if chars[i] == '"' {
                    if i + 1 < chars.len() && chars[i + 1] == '"' {
                        v.push('"');
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                v.push(chars[i]);
                i += 1;
            }
            out.push(Tok::Str(v));
            continue;
        }
        if c == '\'' {
            i += 1;
            let mut v = String::new();
            while i < chars.len() {
                if chars[i] == '\'' {
                    if i + 1 < chars.len() && chars[i + 1] == '\'' {
                        v.push('\'');
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                v.push(chars[i]);
                i += 1;
            }
            out.push(Tok::Quote(v));
            continue;
        }
        if c == '#' {
            let start = i;
            i += 1;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '/' || chars[i] == '!' || chars[i] == '?') {
                i += 1;
            }
            out.push(Tok::Err(chars[start..i].iter().collect()));
            continue;
        }
        if c.is_ascii_digit() || (c == '.' && i + 1 < chars.len() && chars[i + 1].is_ascii_digit()) {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            if i < chars.len() && chars[i] == '.' {
                i += 1;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if i < chars.len() && (chars[i] == 'e' || chars[i] == 'E') {
                let save = i;
                i += 1;
                if i < chars.len() && (chars[i] == '+' || chars[i] == '-') {
                    i += 1;
                }
                let ds = i;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
                if i == ds {
                    i = save;
                }
            }
            let txt: String = chars[start..i].iter().collect();
            out.push(Tok::Num(txt.parse().map_err(|_| "bad number".to_string())?));
            continue;
        }
        if is_word_start(c) {
            let start = i;
            i += 1;
            while i < chars.len() && is_word_char(chars[i]) {
                i += 1;
            }
            out.push(Tok::Word(chars[start..i].iter().collect()));
            continue;
        }
        if i + 1 < chars.len() {
            let pair = (c, chars[i + 1]);
            let op = match pair {
                ('<', '>') => Some("<>"),
                ('<', '=') => Some("<="),
                ('>', '=') => Some(">="),
                _ => None,
            };
            if let Some(op) = op {
                out.push(Tok::Op(op.to_string()));
                i += 2;
                continue;
            }
        }
        if "+-*/^&=<>%".contains(c) {
            out.push(Tok::Op(c.to_string()));
            i += 1;
            continue;
        }
        out.push(Tok::Sym(c));
        i += 1;
    }
    out.push(Tok::End);
    Ok(out)
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
}

impl Parser {
    fn current(&self) -> &Tok {
        self.toks.get(self.pos).unwrap_or(&Tok::End)
    }
    fn advance(&mut self) {
        if self.pos < self.toks.len() - 1 {
            self.pos += 1;
        }
    }
    fn parse(&mut self) -> Result<Node, String> {
        let n = self.parse_cmp()?;
        if !matches!(self.current(), Tok::End) {
            return Err(format!("unexpected token: {:?}", self.current()));
        }
        Ok(n)
    }
    fn parse_cmp(&mut self) -> Result<Node, String> {
        let mut left = self.parse_concat()?;
        while let Tok::Op(op) = self.current().clone() {
            if !["=", "<>", "<", "<=", ">", ">="].contains(&op.as_str()) {
                break;
            }
            self.advance();
            let right = self.parse_concat()?;
            left = Node::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }
    fn parse_concat(&mut self) -> Result<Node, String> {
        let mut left = self.parse_add()?;
        while matches!(self.current(), Tok::Op(op) if op == "&") {
            self.advance();
            let right = self.parse_add()?;
            left = Node::Binary("&".to_string(), Box::new(left), Box::new(right));
        }
        Ok(left)
    }
    fn parse_add(&mut self) -> Result<Node, String> {
        let mut left = self.parse_mul()?;
        while let Tok::Op(op) = self.current().clone() {
            if op != "+" && op != "-" {
                break;
            }
            self.advance();
            let right = self.parse_mul()?;
            left = Node::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }
    fn parse_mul(&mut self) -> Result<Node, String> {
        let mut left = self.parse_pow()?;
        while let Tok::Op(op) = self.current().clone() {
            if op != "*" && op != "/" {
                break;
            }
            self.advance();
            let right = self.parse_pow()?;
            left = Node::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }
    fn parse_pow(&mut self) -> Result<Node, String> {
        let mut left = self.parse_unary()?;
        while matches!(self.current(), Tok::Op(op) if op == "^") {
            self.advance();
            let right = self.parse_unary()?;
            left = Node::Binary("^".to_string(), Box::new(left), Box::new(right));
        }
        Ok(left)
    }
    fn parse_unary(&mut self) -> Result<Node, String> {
        if let Tok::Op(op) = self.current().clone() {
            if op == "+" || op == "-" {
                self.advance();
                let n = self.parse_unary()?;
                return Ok(Node::Unary(op.chars().next().unwrap(), Box::new(n)));
            }
        }
        let mut n = self.parse_primary()?;
        while matches!(self.current(), Tok::Op(op) if op == "%") {
            self.advance();
            n = Node::Unary('%', Box::new(n));
        }
        Ok(n)
    }
    fn parse_primary(&mut self) -> Result<Node, String> {
        match self.current().clone() {
            Tok::Num(n) => {
                self.advance();
                Ok(Node::Lit(Value::Number(n)))
            }
            Tok::Str(s) => {
                self.advance();
                Ok(Node::Lit(Value::Text(s)))
            }
            Tok::Err(e) => {
                self.advance();
                Ok(Node::Lit(Value::Error(e)))
            }
            Tok::Quote(s) => {
                self.advance();
                if matches!(self.current(), Tok::Sym('!')) {
                    self.advance();
                    return self.parse_ref_after_sheet(Some(s));
                }
                Ok(Node::Lit(Value::Text(s)))
            }
            Tok::Word(w) => {
                self.advance();
                if matches!(self.current(), Tok::Sym('(')) {
                    self.advance();
                    let mut args = Vec::new();
                    if !matches!(self.current(), Tok::Sym(')')) {
                        loop {
                            if matches!(self.current(), Tok::Sym(',')) {
                                args.push(Node::Lit(Value::Empty));
                            } else {
                                args.push(self.parse_cmp()?);
                            }
                            if matches!(self.current(), Tok::Sym(',')) {
                                self.advance();
                                if matches!(self.current(), Tok::Sym(')')) {
                                    args.push(Node::Lit(Value::Empty));
                                    break;
                                }
                                continue;
                            }
                            break;
                        }
                    }
                    if !matches!(self.current(), Tok::Sym(')')) {
                        return Err("expected ')'".to_string());
                    }
                    self.advance();
                    return Ok(Node::Call(w.to_ascii_uppercase(), args));
                }
                if matches!(self.current(), Tok::Sym('!')) {
                    self.advance();
                    return self.parse_ref_after_sheet(Some(w));
                }
                if w.eq_ignore_ascii_case("TRUE") {
                    return Ok(Node::Lit(Value::Bool(true)));
                }
                if w.eq_ignore_ascii_case("FALSE") {
                    return Ok(Node::Lit(Value::Bool(false)));
                }
                if let Some((r, c)) = parse_a1(&w) {
                    return self.finish_ref(None, r, c);
                }
                if let Some(c) = parse_col(&w) {
                    if matches!(self.current(), Tok::Sym(':')) {
                        self.advance();
                        if let Tok::Word(w2) = self.current().clone() {
                            if let Some(c2) = parse_col(&w2) {
                                self.advance();
                                return Ok(Node::Ref(RefNode {
                                    sheet: None,
                                    r1: 0,
                                    c1: c,
                                    r2: 0,
                                    c2,
                                }));
                            }
                        }
                    }
                }
                Ok(Node::Name(w))
            }
            Tok::Sym('(') => {
                self.advance();
                let n = self.parse_cmp()?;
                if !matches!(self.current(), Tok::Sym(')')) {
                    return Err("expected ')'".to_string());
                }
                self.advance();
                Ok(n)
            }
            x => Err(format!("unexpected token: {:?}", x)),
        }
    }
    fn parse_ref_after_sheet(&mut self, sheet: Option<String>) -> Result<Node, String> {
        let w = match self.current().clone() {
            Tok::Word(w) => {
                self.advance();
                w
            }
            x => return Err(format!("expected reference, got {:?}", x)),
        };
        if let Some((r, c)) = parse_a1(&w) {
            return self.finish_ref(sheet, r, c);
        }
        if let Some(c) = parse_col(&w) {
            if matches!(self.current(), Tok::Sym(':')) {
                self.advance();
                if let Tok::Word(w2) = self.current().clone() {
                    if let Some(c2) = parse_col(&w2) {
                        self.advance();
                        return Ok(Node::Ref(RefNode { sheet, r1: 0, c1: c, r2: 0, c2 }));
                    }
                }
            }
        }
        Err(format!("bad reference: {}", w))
    }
    fn finish_ref(&mut self, sheet: Option<String>, r1: u32, c1: u32) -> Result<Node, String> {
        if matches!(self.current(), Tok::Sym(':')) {
            self.advance();
            let w2 = match self.current().clone() {
                Tok::Word(w) => {
                    self.advance();
                    w
                }
                x => return Err(format!("expected range end, got {:?}", x)),
            };
            let (r2, c2) = parse_a1(&w2).ok_or_else(|| format!("bad range end: {}", w2))?;
            return Ok(Node::Ref(RefNode { sheet, r1, c1, r2, c2 }));
        }
        Ok(Node::Ref(RefNode { sheet, r1, c1, r2: r1, c2: c1 }))
    }
}

fn parse_a1(s: &str) -> Option<(u32, u32)> {
    let mut t = s.trim();
    if t.starts_with('$') {
        t = &t[1..];
    }
    let mut col = 0u32;
    let mut i = 0usize;
    let b = t.as_bytes();
    while i < b.len() && b[i].is_ascii_alphabetic() {
        col = col * 26 + (b[i].to_ascii_uppercase() - b'A' + 1) as u32;
        i += 1;
    }
    if col == 0 || i == b.len() {
        return None;
    }
    if b[i] == b'$' {
        i += 1;
    }
    let start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    if i == start || i != b.len() {
        return None;
    }
    let row: u32 = t[start..].parse().ok()?;
    if row == 0 {
        return None;
    }
    Some((row, col))
}

fn parse_col(s: &str) -> Option<u32> {
    let t = s.trim().trim_start_matches('$');
    if t.is_empty() || !t.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let mut col = 0u32;
    for b in t.bytes() {
        col = col * 26 + (b.to_ascii_uppercase() - b'A' + 1) as u32;
    }
    Some(col)
}

#[derive(Clone)]
struct SheetModel {
    cells: HashMap<(u32, u32), Data>,
    formulas: HashMap<(u32, u32), String>,
}

pub struct FormulaBook {
    sheets: HashMap<String, SheetModel>,
    sheet_order: Vec<String>,
    names: HashMap<String, String>,
    cache: HashMap<(String, u32, u32), Value>,
    evaluating: HashSet<(String, u32, u32)>,
}

impl FormulaBook {
    pub fn open(bytes: &[u8]) -> Result<FormulaBook, Box<dyn std::error::Error>> {
        let mut wb = open_workbook_auto_from_rs(Cursor::new(bytes))?;
        let sheet_order = wb.sheet_names();
        let names = wb
            .defined_names()
            .iter()
            .map(|(n, f)| (n.to_ascii_uppercase(), f.clone()))
            .collect();
        let mut sheets = HashMap::new();
        for name in &sheet_order {
            let mut cells = HashMap::new();
            if let Ok(range) = wb.worksheet_range(name) {
                let (r0, c0) = range.start().unwrap_or((0, 0));
                for (rel_r, rel_c, data) in range.cells() {
                    cells.insert((r0 + rel_r as u32, c0 + rel_c as u32), data.clone());
                }
            }
            let mut formulas = HashMap::new();
            if let Ok(fr) = wb.worksheet_formula(name) {
                for (r, c, f) in fr.cells() {
                    if !f.trim().is_empty() {
                        formulas.insert((r as u32, c as u32), f.clone());
                    }
                }
            }
            sheets.insert(name.to_ascii_lowercase(), SheetModel { cells, formulas });
        }
        Ok(FormulaBook {
            sheets,
            sheet_order,
            names,
            cache: HashMap::new(),
            evaluating: HashSet::new(),
        })
    }

    pub fn eval(&mut self, sheet: Option<&str>, expression: &str) -> Result<Value, String> {
        let mut sheet_name = sheet
            .map(|s| s.to_string())
            .or_else(|| self.sheet_order.first().cloned())
            .unwrap_or_else(|| "Sheet1".to_string());
        if let Some(real) = self
            .sheets
            .keys()
            .find(|k| k.eq_ignore_ascii_case(&sheet_name))
        {
            sheet_name = real.clone();
        }
        let expr = expression.trim().trim_start_matches('=');
        if expr.is_empty() {
            return Err("empty expression".to_string());
        }
        let mut parser = Parser {
            toks: lex(expr)?,
            pos: 0,
        };
        let node = parser.parse()?;
        self.eval_node(&node, &sheet_name)
    }

    fn normalize_sheet(&self, sheet: &str) -> String {
        self.sheets
            .keys()
            .find(|k| k.eq_ignore_ascii_case(sheet))
            .cloned()
            .unwrap_or_else(|| sheet.to_ascii_lowercase())
    }

    fn eval_node(&mut self, node: &Node, sheet: &str) -> Result<Value, String> {
        match node {
            Node::Lit(v) => Ok(v.clone()),
            Node::Ref(r) => {
                let sh = r
                    .sheet
                    .as_deref()
                    .map(|s| self.normalize_sheet(s))
                    .unwrap_or_else(|| sheet.to_string());
                if !self.sheets.contains_key(&sh) {
                    return Ok(Value::err("#REF!"));
                }
                if r.r1 == r.r2 && r.c1 == r.c2 && r.r1 != 0 && r.c1 != 0 {
                    return Ok(self.get_cell(&sh, r.r1 - 1, r.c1 - 1));
                }
                let rr1 = if r.r1 == 0 { None } else { Some(r.r1 - 1) };
                let cc1 = if r.c1 == 0 { None } else { Some(r.c1 - 1) };
                let rr2 = if r.r2 == 0 { None } else { Some(r.r2 - 1) };
                let cc2 = if r.c2 == 0 { None } else { Some(r.c2 - 1) };
                Ok(self.get_range(&sh, rr1, cc1, rr2, cc2))
            }
            Node::Name(n) => {
                let key = n.to_ascii_uppercase();
                if let Some(formula) = self.names.get(&key).cloned() {
                    let text = formula.trim().trim_start_matches('=').to_string();
                    if let Ok(mut p) = lex(&text).map(|t| Parser { toks: t, pos: 0 }) {
                        if let Ok(ast) = p.parse() {
                            return self.eval_node(&ast, sheet);
                        }
                    }
                }
                Ok(Value::err("#NAME?"))
            }
            Node::Unary(op, arg) => {
                let v = self.eval_node(arg, sheet)?;
                if v.is_error() {
                    return Ok(v);
                }
                match op {
                    '+' => Ok(v),
                    '-' => Ok(Value::Number(-v.to_number()?)),
                    '%' => Ok(Value::Number(v.to_number()? / 100.0)),
                    _ => Ok(Value::err("#VALUE!")),
                }
            }
            Node::Binary(op, left, right) => {
                let a = self.eval_node(left, sheet)?;
                if a.is_error() {
                    return Ok(a);
                }
                let b = self.eval_node(right, sheet)?;
                if b.is_error() {
                    return Ok(b);
                }
                if op == "&" {
                    return Ok(Value::Text(format!("{}{}", a.to_text(), b.to_text())));
                }
                if ["=", "<>", "<", "<=", ">", ">="].contains(&op.as_str()) {
                    let cmp = compare_values(&a, &b);
                    let r = match op.as_str() {
                        "=" => cmp == 0,
                        "<>" => cmp != 0,
                        "<" => cmp < 0,
                        "<=" => cmp <= 0,
                        ">" => cmp > 0,
                        _ => cmp >= 0,
                    };
                    return Ok(Value::Bool(r));
                }
                let x = a.to_number()?;
                let y = b.to_number()?;
                let r = match op.as_str() {
                    "+" => x + y,
                    "-" => x - y,
                    "*" => x * y,
                    "/" => {
                        if y == 0.0 {
                            return Ok(Value::err("#DIV/0!"));
                        }
                        x / y
                    }
                    "^" => x.powf(y),
                    _ => return Ok(Value::err("#VALUE!")),
                };
                Ok(Value::Number(r))
            }
            Node::Call(name, args) => self.eval_call(name, args, sheet),
        }
    }

    fn get_cell(&mut self, sheet: &str, row: u32, col: u32) -> Value {
        let key = (sheet.to_string(), row, col);
        if let Some(v) = self.cache.get(&key) {
            return v.clone();
        }
        let model = match self.sheets.get(sheet) {
            Some(s) => s,
            None => return Value::err("#REF!"),
        };
        let formula = model.formulas.get(&(row, col)).cloned();
        let data = model.cells.get(&(row, col)).cloned();
        let has_cache = data
            .as_ref()
            .map(|d| !matches!(d, Data::Empty))
            .unwrap_or(false);

        if let Some(f) = formula {
            if !has_cache {
                if !self.evaluating.insert(key.clone()) {
                    return Value::err("#REF!");
                }
                let res = {
                    let text = f.trim().trim_start_matches('=').to_string();
                    let parsed = lex(&text).and_then(|t| {
                        let mut p = Parser { toks: t, pos: 0 };
                        p.parse()
                    });
                    match parsed {
                        Ok(ast) => self.eval_node(&ast, sheet).unwrap_or_else(|e| Value::err(&e)),
                        Err(_) => Value::err("#NAME?"),
                    }
                };
                self.evaluating.remove(&key);
                self.cache.insert(key, res.clone());
                return res;
            }
        }

        let v = match data {
            Some(d) => data_to_value(&d),
            None => Value::Empty,
        };
        self.cache.insert(key, v.clone());
        v
    }

    fn get_range(
        &mut self,
        sheet: &str,
        r1: Option<u32>,
        c1: Option<u32>,
        r2: Option<u32>,
        c2: Option<u32>,
    ) -> Value {
        let mut max_r = 0u32;
        let mut max_c = 0u32;
        if let Some(m) = self.sheets.get(sheet) {
            for (r, c) in m.cells.keys() {
                max_r = max_r.max(*r);
                max_c = max_c.max(*c);
            }
            for (r, c) in m.formulas.keys() {
                max_r = max_r.max(*r);
                max_c = max_c.max(*c);
            }
        }
        let r1 = r1.unwrap_or(0);
        let c1 = c1.unwrap_or(0);
        let r2 = r2.unwrap_or(max_r);
        let c2 = c2.unwrap_or(max_c);
        let mut rows = Vec::new();
        for r in r1..=r2 {
            let mut row = Vec::new();
            for c in c1..=c2 {
                row.push(self.get_cell(sheet, r, c));
            }
            rows.push(row);
        }
        Value::Range(rows)
    }

    fn eval_call(&mut self, name: &str, args: &[Node], sheet: &str) -> Result<Value, String> {
        let fn_name = name.trim_start_matches("_XLFN.").to_ascii_uppercase();
        if fn_name == "IF" {
            if args.len() < 2 {
                return Ok(Value::err("#VALUE!"));
            }
            let cond = self.eval_node(&args[0], sheet)?;
            if cond.is_error() {
                return Ok(cond);
            }
            if cond.to_bool()? {
                return self.eval_node(&args[1], sheet);
            }
            return if args.len() >= 3 {
                self.eval_node(&args[2], sheet)
            } else {
                Ok(Value::Bool(false))
            };
        }
        if fn_name == "IFERROR" {
            if args.len() < 2 {
                return Ok(Value::err("#VALUE!"));
            }
            let v = self.eval_node(&args[0], sheet)?;
            if v.is_error() {
                return self.eval_node(&args[1], sheet);
            }
            return Ok(v);
        }

        let mut vals = Vec::new();
        for a in args {
            vals.push(self.eval_node(a, sheet)?);
        }
        if vals.iter().any(|v| v.is_error()) {
            for v in &vals {
                if v.is_error() {
                    return Ok(v.clone());
                }
            }
        }
        let flat = flatten_values(&vals);

        match fn_name.as_str() {
            "SUM" | "AVERAGE" | "MIN" | "MAX" | "COUNT" | "COUNTA" => {
                let nums: Vec<f64> = flat.iter().filter_map(|v| v.to_number().ok()).collect();
                match fn_name.as_str() {
                    "SUM" => Ok(Value::Number(nums.iter().sum())),
                    "AVERAGE" => {
                        if nums.is_empty() {
                            Ok(Value::err("#DIV/0!"))
                        } else {
                            Ok(Value::Number(nums.iter().sum::<f64>() / nums.len() as f64))
                        }
                    }
                    "MIN" => Ok(Value::Number(if nums.is_empty() { 0.0 } else { nums.iter().cloned().fold(f64::INFINITY, f64::min) })),
                    "MAX" => Ok(Value::Number(if nums.is_empty() { 0.0 } else { nums.iter().cloned().fold(f64::NEG_INFINITY, f64::max) })),
                    "COUNT" => Ok(Value::Number(nums.len() as f64)),
                    _ => Ok(Value::Number(flat.iter().filter(|v| !matches!(v, Value::Empty)).count() as f64)),
                }
            }
            "AND" | "OR" => {
                let mut any = false;
                let mut acc = fn_name == "AND";
                for v in &flat {
                    if matches!(v, Value::Empty) {
                        continue;
                    }
                    any = true;
                    let b = v.to_bool()?;
                    acc = if fn_name == "AND" { acc && b } else { acc || b };
                }
                if !any {
                    return Ok(Value::err("#VALUE!"));
                }
                Ok(Value::Bool(acc))
            }
            "NOT" => Ok(Value::Bool(!vals.first().cloned().unwrap_or(Value::Empty).to_bool()?)),
            "ABS" => Ok(Value::Number(vals.first().cloned().unwrap_or(Value::Empty).to_number()?.abs())),
            "INT" => Ok(Value::Number(vals.first().cloned().unwrap_or(Value::Empty).to_number()?.floor())),
            "SQRT" => {
                let x = vals.first().cloned().unwrap_or(Value::Empty).to_number()?;
                if x < 0.0 { Ok(Value::err("#NUM!")) } else { Ok(Value::Number(x.sqrt())) }
            }
            "MOD" | "POWER" => {
                if vals.len() < 2 {
                    return Ok(Value::err("#VALUE!"));
                }
                let a = vals[0].to_number()?;
                let b = vals[1].to_number()?;
                if fn_name == "POWER" {
                    Ok(Value::Number(a.powf(b)))
                } else if b == 0.0 {
                    Ok(Value::err("#DIV/0!"))
                } else {
                    Ok(Value::Number(a - b * (a / b).floor()))
                }
            }
            "ROUND" | "ROUNDUP" | "ROUNDDOWN" => {
                if vals.len() < 2 {
                    return Ok(Value::err("#VALUE!"));
                }
                let x = vals[0].to_number()?;
                let d = vals[1].to_number()? as i32;
                let f = 10f64.powi(d);
                let s = x * f;
                let r = if fn_name == "ROUND" {
                    s.round()
                } else if fn_name == "ROUNDUP" {
                    if s >= 0.0 { s.ceil() } else { s.floor() }
                } else if s >= 0.0 { s.floor() } else { s.ceil() };
                Ok(Value::Number(r / f))
            }
            "LEN" | "TRIM" | "UPPER" | "LOWER" | "VALUE" => {
                let s = vals.first().cloned().unwrap_or(Value::Empty).to_text();
                match fn_name.as_str() {
                    "LEN" => Ok(Value::Number(s.chars().count() as f64)),
                    "TRIM" => Ok(Value::Text(s.split_whitespace().collect::<Vec<_>>().join(" "))),
                    "UPPER" => Ok(Value::Text(s.to_uppercase())),
                    "LOWER" => Ok(Value::Text(s.to_lowercase())),
                    _ => s.trim().parse::<f64>().map(Value::Number).map_err(|_| "#VALUE!".to_string()),
                }
            }
            "LEFT" | "RIGHT" | "MID" => {
                let s = vals.first().cloned().unwrap_or(Value::Empty).to_text();
                let chars: Vec<char> = s.chars().collect();
                if fn_name == "MID" {
                    if vals.len() < 3 {
                        return Ok(Value::err("#VALUE!"));
                    }
                    let start_f = vals[1].to_number()?;
                    let len_f = vals[2].to_number()?;
                    if start_f < 1.0 || len_f < 0.0 {
                        return Ok(Value::err("#VALUE!"));
                    }
                    let start = start_f as usize;
                    let len = len_f as usize;
                    let start = start - 1;
                    let end = (start + len).min(chars.len());
                    if start >= chars.len() {
                        return Ok(Value::Text(String::new()));
                    }
                    return Ok(Value::Text(chars[start..end].iter().collect()));
                }
                let n = if vals.len() >= 2 { vals[1].to_number()? as usize } else { 1 };
                if n > chars.len() {
                    return Ok(Value::Text(s));
                }
                if fn_name == "LEFT" {
                    Ok(Value::Text(chars[..n].iter().collect()))
                } else {
                    Ok(Value::Text(chars[chars.len() - n..].iter().collect()))
                }
            }
            "CONCATENATE" => Ok(Value::Text(vals.iter().map(|v| v.to_text()).collect::<String>())),
            "TRUE" => Ok(Value::Bool(true)),
            "FALSE" => Ok(Value::Bool(false)),
            "NA" => Ok(Value::err("#N/A")),
            "PI" => Ok(Value::Number(std::f64::consts::PI)),
            "ISBLANK" | "ISNUMBER" | "ISTEXT" | "ISERROR" | "ISNA" => {
                let v = vals.first().cloned().unwrap_or(Value::Empty).scalar().clone();
                Ok(Value::Bool(match fn_name.as_str() {
                    "ISBLANK" => matches!(v, Value::Empty),
                    "ISNUMBER" => matches!(v, Value::Number(_)),
                    "ISTEXT" => matches!(v, Value::Text(_)),
                    "ISERROR" => matches!(v, Value::Error(_)),
                    _ => matches!(v, Value::Error(ref e) if e == "#N/A"),
                }))
            }
            "ROWS" => {
                let n = match vals.first() {
                    Some(Value::Range(rows)) => rows.len(),
                    Some(_) => 1,
                    None => 0,
                };
                Ok(Value::Number(n as f64))
            }
            "COLUMNS" => {
                let n = match vals.first() {
                    Some(Value::Range(rows)) => rows.first().map(|r| r.len()).unwrap_or(0),
                    Some(_) => 1,
                    None => 0,
                };
                Ok(Value::Number(n as f64))
            }
            "INDEX" => {
                if vals.len() < 2 {
                    return Ok(Value::err("#VALUE!"));
                }
                let row = vals[1].to_number()? as usize;
                let col = if vals.len() >= 3 { vals[2].to_number()? as usize } else { 1 };
                match &vals[0] {
                    Value::Range(rows) => {
                        if row == 0 || col == 0 {
                            return Ok(Value::err("#VALUE!"));
                        }
                        let r = match rows.get(row - 1) {
                            Some(r) => r,
                            None => return Ok(Value::err("#REF!")),
                        };
                        Ok(r.get(col - 1).cloned().unwrap_or_else(|| Value::err("#REF!")))
                    }
                    v if row == 1 && col == 1 => Ok(v.clone()),
                    _ => Ok(Value::err("#REF!")),
                }
            }
            "MATCH" => {
                if vals.len() < 2 {
                    return Ok(Value::err("#VALUE!"));
                }
                let lookup = vals[0].to_scalar();
                let list = match &vals[1] {
                    Value::Range(_) => flatten_values(std::slice::from_ref(&vals[1])),
                    _ => vec![vals[1].clone()],
                };
                let match_type = if vals.len() >= 3 { vals[2].to_number()? } else { 1.0 };
                let mut found: Option<usize> = None;
                for (idx, v) in list.iter().enumerate() {
                    let cmp = compare_values(v, &lookup);
                    if cmp == 0 {
                        found = Some(idx + 1);
                        break;
                    }
                    if match_type > 0.0 && cmp < 0 {
                        found = Some(idx + 1);
                    } else if match_type < 0.0 && cmp > 0 {
                        found = Some(idx + 1);
                    }
                }
                match found {
                    Some(v) => Ok(Value::Number(v as f64)),
                    None => Ok(Value::err("#N/A")),
                }
            }
            "DATE" => {
                if vals.len() < 3 {
                    return Ok(Value::err("#VALUE!"));
                }
                let y = vals[0].to_number()? as i64;
                let m = vals[1].to_number()? as i64;
                let d = vals[2].to_number()? as i64;
                let (y, m) = {
                    let mut y = y;
                    let mut m = m;
                    if m < 1 {
                        let delta = (1 - m + 11) / 12;
                        y -= delta;
                        m += delta * 12;
                    }
                    let delta = (m - 1) / 12;
                    y += delta;
                    m -= delta * 12;
                    (y, m)
                };
                let base = days_from_civil(y, m, 1) + (d - 1);
                let serial = base - days_from_civil(1899, 12, 31);
                let serial = if serial >= 60 { serial + 1 } else { serial };
                Ok(Value::Number(serial as f64))
            }
            "YEAR" | "MONTH" | "DAY" => {
                let serial = vals.first().cloned().unwrap_or(Value::Empty).to_number()?.floor() as i64;
                let (y, m, d) = serial_to_ymd(serial);
                Ok(Value::Number(match fn_name.as_str() {
                    "YEAR" => y,
                    "MONTH" => m,
                    _ => d,
                } as f64))
            }
            "SUBSTITUTE" => {
                if vals.len() < 3 {
                    return Ok(Value::err("#VALUE!"));
                }
                let text = vals[0].to_text();
                let old = vals[1].to_text();
                let new = vals[2].to_text();
                if old.is_empty() {
                    return Ok(Value::Text(text));
                }
                if vals.len() >= 4 {
                    let nth = vals[3].to_number()? as usize;
                    if nth == 0 {
                        return Ok(Value::err("#VALUE!"));
                    }
                    let mut out = String::new();
                    let mut rest = text.as_str();
                    let mut seen = 0usize;
                    while let Some(pos) = rest.find(&old) {
                        if seen + 1 == nth {
                            out.push_str(&rest[..pos]);
                            out.push_str(&new);
                            out.push_str(&rest[pos + old.len()..]);
                            return Ok(Value::Text(out));
                        }
                        out.push_str(&rest[..pos + old.len()]);
                        rest = &rest[pos + old.len()..];
                        seen += 1;
                    }
                    return Ok(Value::Text(text));
                }
                Ok(Value::Text(text.replace(&old, &new)))
            }
            "REPLACE" => {
                if vals.len() < 4 {
                    return Ok(Value::err("#VALUE!"));
                }
                let chars: Vec<char> = vals[0].to_text().chars().collect();
                let start_f = vals[1].to_number()?;
                let count_f = vals[2].to_number()?;
                let new = vals[3].to_text();
                if start_f < 1.0 || count_f < 0.0 {
                    return Ok(Value::err("#VALUE!"));
                }
                let start = (start_f as usize).saturating_sub(1);
                let count = count_f as usize;
                let mut out = String::new();
                if start < chars.len() {
                    out.extend(chars[..start].iter());
                    out.push_str(&new);
                    let end = (start + count).min(chars.len());
                    out.extend(chars[end..].iter());
                } else {
                    out.extend(chars.iter());
                    out.push_str(&new);
                }
                Ok(Value::Text(out))
            }
            "VLOOKUP" => {
                if vals.len() < 4 {
                    return Ok(Value::err("#VALUE!"));
                }
                let lookup = vals[0].to_scalar();
                let table = match &vals[1] {
                    Value::Range(rows) => rows,
                    _ => return Ok(Value::err("#VALUE!")),
                };
                let col_index = vals[2].to_number()? as usize;
                let approx = vals[3].to_bool()?;
                if col_index == 0 || table.iter().any(|r| col_index > r.len()) {
                    return Ok(Value::err("#REF!"));
                }
                let mut found: Option<Value> = None;
                for row in table {
                    if row.is_empty() {
                        continue;
                    }
                    if compare_values(&row[0], &lookup) == 0 {
                        found = Some(row[col_index - 1].clone());
                        break;
                    }
                    if approx && compare_values(&row[0], &lookup) < 0 {
                        found = Some(row[col_index - 1].clone());
                    }
                }
                found.ok_or_else(|| "#N/A".to_string()).map(Ok).unwrap_or_else(|e| Ok(Value::err(&e)))
            }
            _ => Ok(Value::err("#UNIMPLEMENT!")),
        }
    }
}

impl Value {
    fn to_scalar(&self) -> Value {
        self.scalar().clone()
    }
}

fn flatten_values(vals: &[Value]) -> Vec<Value> {
    let mut out = Vec::new();
    for v in vals {
        match v {
            Value::Range(rows) => {
                for r in rows {
                    for c in r {
                        out.push(c.clone());
                    }
                }
            }
            _ => out.push(v.clone()),
        }
    }
    out
}

fn data_to_value(d: &Data) -> Value {
    match d {
        Data::Empty => Value::Empty,
        Data::String(s) => Value::Text(s.clone()),
        Data::Int(i) => Value::Number(*i as f64),
        Data::Float(f) => Value::Number(*f),
        Data::Bool(b) => Value::Bool(*b),
        Data::DateTime(dt) => Value::Number(dt.as_f64()),
        Data::DateTimeIso(s) => Value::Text(s.clone()),
        Data::DurationIso(s) => Value::Text(s.clone()),
        Data::Error(e) => Value::Error(format!("{:?}", e)),
    }
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = m + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + if m <= 2 { 1 } else { 0 }, m, d)
}

fn serial_to_ymd(serial: i64) -> (i64, i64, i64) {
    let mut days = serial;
    if days > 60 {
        days -= 1;
    }
    let z = days + days_from_civil(1899, 12, 31);
    civil_from_days(z)
}

fn compare_values(a: &Value, b: &Value) -> i32 {
    let a = a.scalar();
    let b = b.scalar();
    if let (Value::Text(x), Value::Text(y)) = (a, b) {
        return match x.to_lowercase().cmp(&y.to_lowercase()) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        };
    }
    if let (Ok(x), Ok(y)) = (a.to_number(), b.to_number()) {
        return if x < y { -1 } else if x > y { 1 } else { 0 };
    }
    match a.to_text().to_lowercase().cmp(&b.to_text().to_lowercase()) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

pub fn eval_formula(
    bytes: &[u8],
    sheet: Option<&str>,
    expression: &str,
) -> Result<String, String> {
    let mut book = FormulaBook::open(bytes).map_err(|e| e.to_string())?;
    let v = book.eval(sheet, expression)?;
    if let Value::Range(rows) = &v {
        return Ok(rows
            .first()
            .and_then(|r| r.first())
            .map(|x| x.to_display())
            .unwrap_or_default());
    }
    Ok(v.to_display())
}


#[cfg(test)]
mod tests {
    use super::*;

    fn eval(expr: &str) -> String {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/eval.xlsx"
        ))
        .expect("fixture");
        eval_formula(&bytes, Some("Data"), expr).expect("eval")
    }

    #[test]
    fn evaluates_arithmetic_and_ranges() {
        assert_eq!(eval("=A1+A2"), "3");
        assert_eq!(eval("=SUM(A1:A3)"), "6");
        assert_eq!(eval("=AVERAGE(A1:A3)"), "2");
        assert_eq!(eval("=IF(A1>0,\"yes\",\"no\")"), "yes");
        assert_eq!(eval("=IFERROR(1/0,\"err\")"), "err");
        assert_eq!(eval("=ROUND(1.2345,2)"), "1.23");
    }

    #[test]
    fn evaluates_sheet_refs_and_functions() {
        assert_eq!(eval("=Other!A1"), "10");
        assert_eq!(eval("=VLOOKUP(2,A1:B3,2,FALSE)"), "World");
        assert_eq!(eval("=CONCATENATE(B1,\" \",B2)"), "Hello World");
        assert_eq!(eval("=LEN(B1)"), "5");
        assert_eq!(eval("=YEAR(DATE(2024,1,15))"), "2024");
        assert_eq!(eval("=MONTH(DATE(2024,1,15))"), "1");
        assert_eq!(eval("=DAY(DATE(2024,1,15))"), "15");
        assert_eq!(eval("=INDEX(A1:B3,2,2)"), "World");
        assert_eq!(eval("=MATCH(2,A1:A3,0)"), "2");
        assert_eq!(eval("=ROWS(A1:A3)"), "3");
        assert_eq!(eval("=COLUMNS(A1:B3)"), "2");
        assert_eq!(eval("=SUBSTITUTE(\"a-b-c\",\"-\",\"+\")"), "a+b+c");
        assert_eq!(eval("=REPLACE(\"abcdef\",2,3,\"X\")"), "aXef");
    }

    #[test]
    fn reports_parse_and_unknown_function_errors() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/eval.xlsx"
        ))
        .expect("fixture");
        assert!(eval_formula(&bytes, Some("Data"), "=A1+").is_err());
        let v = FormulaBook::open(&bytes)
            .unwrap()
            .eval(Some("Data"), "=NOPE(1)")
            .unwrap();
        assert!(matches!(v, Value::Error(e) if e == "#UNIMPLEMENT!"));
    }
}
