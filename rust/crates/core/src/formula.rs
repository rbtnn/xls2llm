use calamine::{open_workbook_auto_from_rs, Data, Reader};

use crate::cellref::{parse_a1, parse_col, parse_row};
use crate::error::Error;
use std::collections::{HashMap, HashSet};
use std::io::Cursor;

/// 参照が解決できないことを表す内部エラーコード。表示は `#REF!`。
///
/// セルに格納されたエラー値（`#REF!` を含む）とは区別し、集計関数が無視して
/// よいセルのエラー値と、伝播すべき参照エラーを見分けるために使う。
const BROKEN_REF: &str = "#REF!\u{1}";
/// 定義名が解決できない（`#NAME?`）。
const BROKEN_NAME: &str = "#NAME?\u{1}";
/// 交差の重なりが無い（`#NULL!`）。
const BROKEN_NULL: &str = "#NULL!\u{1}";
/// 参照式が参照として解決できない（`#VALUE!`）。
const BROKEN_VALUE: &str = "#VALUE!\u{1}";

/// 内部の参照エラーコードか（セルのエラー値と区別して伝播する）。
fn is_ref_error_code(code: &str) -> bool {
    code.ends_with('\u{1}')
}

/// セルに格納する値として、参照エラーを通常のエラーコードに直す。
fn normalize_cell_value(v: Value) -> Value {
    match v {
        Value::Error(e) if is_ref_error_code(&e) => Value::Error(display_code(&e).to_string()),
        other => other,
    }
}

/// 内部エラーコードを表示用のコードにする（末尾の `\u{1}` を落とす）。
fn display_code(code: &str) -> &str {
    code.strip_suffix('\u{1}').unwrap_or(code)
}

/// 数式の入れ子（パーサ・評価）の上限。
const MAX_FORMULA_DEPTH: usize = 256;
/// 1 つの数式のトークン数の上限（AST の大きさと破棄時の深さを抑える）。
const MAX_FORMULA_TOKENS: usize = 4096;
/// 1 つの数式の文字数の上限。
const MAX_FORMULA_CHARS: usize = 32_768;
/// 1 つの範囲で展開するセル数の上限。
const MAX_RANGE_CELLS: u64 = 1_000_000;
/// 1 回の評価全体で展開するセル数の上限（複数範囲の合計）。
const MAX_EVAL_CELLS: u64 = 2_000_000;
/// 評価制限（深さ・セル予算の超過）を表す内部エラー。
///
/// Excel のエラー値（`#VALUE!` など）とは区別し、`IFERROR` などで捕捉させず、
/// セルのキャッシュにも残さない。
const LIMIT_ERROR: &str = "formula evaluation limit exceeded";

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
        matches!(self, Value::Error(_))
    }
    /// スカラー（範囲なら左上）がエラーならそのコードを返す。
    fn scalar_error(&self) -> Option<String> {
        match self.scalar() {
            Value::Error(e) => Some(e.clone()),
            _ => None,
        }
    }
    fn to_number(&self) -> Result<f64, String> {
        match self.scalar() {
            Value::Number(n) => {
                if n.is_finite() {
                    Ok(*n)
                } else {
                    Err("#NUM!".to_string())
                }
            }
            Value::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
            Value::Empty => Ok(0.0),
            Value::Text(s) => {
                let t = s.trim();
                if t.is_empty() {
                    return Ok(0.0);
                }
                let n: f64 = t.parse().map_err(|_| "#VALUE!".to_string())?;
                if n.is_finite() {
                    Ok(n)
                } else {
                    Err("#NUM!".to_string())
                }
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
            Value::Error(e) => display_code(e).to_string(),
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
    /// 解決できない参照（外部ブック参照・不明なテーブル参照）。
    BrokenRef,
    /// 配列定数 `{1,2;3,4}`（行 × 列）。
    Array(Vec<Vec<Node>>),
    Ref(RefNode),
    Name(String),
    Unary(char, Box<Node>),
    Binary(String, Box<Node>, Box<Node>),
    Call(String, Vec<Node>),
    /// 参照の和集合 `A1:A3,C1:C3`（括弧内・トップレベルのみ）。
    Union(Vec<Node>),
    /// 参照の交差 `A1:C3 B2:D4`（空白区切り）。
    Intersect(Box<Node>, Box<Node>),
}

impl Drop for Node {
    fn drop(&mut self) {
        // 深い AST（長い二項演算の連鎖など）でもスタックを消費しないよう、
        // 子を明示的なスタックに移して反復的に破棄する。
        let mut stack: Vec<Node> = Vec::new();
        take_children(self, &mut stack);
        while let Some(mut node) = stack.pop() {
            take_children(&mut node, &mut stack);
        }
    }
}

/// `node` の子を `out` に移し、`node` を葉に置き換える。
fn take_children(node: &mut Node, out: &mut Vec<Node>) {
    match node {
        Node::Unary(_, child) => out.push(std::mem::replace(&mut **child, Node::Lit(Value::Empty))),
        Node::Binary(_, left, right) => {
            out.push(std::mem::replace(&mut **left, Node::Lit(Value::Empty)));
            out.push(std::mem::replace(&mut **right, Node::Lit(Value::Empty)));
        }
        Node::Call(_, args) => out.append(args),
        Node::Array(rows) => {
            for row in rows {
                out.append(row);
            }
        }
        Node::Union(items) => out.append(items),
        Node::Intersect(left, right) => {
            out.push(std::mem::replace(&mut **left, Node::Lit(Value::Empty)));
            out.push(std::mem::replace(&mut **right, Node::Lit(Value::Empty)));
        }
        _ => {}
    }
}

#[derive(Clone, Debug)]
struct RefNode {
    sheet: Option<String>,
    /// 3D 参照 `Sheet1:Sheet3!A1` の終了シート。
    sheet2: Option<String>,
    r1: u32,
    c1: u32,
    r2: u32,
    c2: u32,
}

impl RefNode {
    /// 端点を正規化した参照（`A3:A1` → `A1:A3`、`2:1` → `1:2`）。
    fn new(
        sheet: Option<String>,
        sheet2: Option<String>,
        r1: u32,
        c1: u32,
        r2: u32,
        c2: u32,
    ) -> RefNode {
        let (r1, r2) = norm_axis(r1, r2);
        let (c1, c2) = norm_axis(c1, c2);
        RefNode {
            sheet,
            sheet2,
            r1,
            c1,
            r2,
            c2,
        }
    }
}

/// 範囲の端点を小さい順に並べる（0 は無制限なので入れ替えない）。
fn norm_axis(a: u32, b: u32) -> (u32, u32) {
    if a == 0 || b == 0 || a <= b {
        (a, b)
    } else {
        (b, a)
    }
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

/// 字句解析の結果。`spaced[i]` はトークン i の直前に空白があったか（交差演算子の判定に使う）。
#[derive(Debug)]
struct Tokens {
    toks: Vec<Tok>,
    spaced: Vec<bool>,
}

fn lex(s: &str) -> Result<Tokens, String> {
    if s.len() > MAX_FORMULA_CHARS {
        return Err(LIMIT_ERROR.to_string());
    }
    let chars: Vec<char> = s.chars().collect();
    let mut out: Vec<Tok> = Vec::new();
    let mut spaced: Vec<bool> = Vec::new();
    let mut i = 0usize;
    let mut had_space = false;
    // 各トークンを、直前の空白有無と一緒に積む。
    macro_rules! push_tok {
        ($t:expr) => {{
            let is_spaced = had_space;
            had_space = false;
            out.push($t);
            spaced.push(is_spaced);
        }};
    }
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            had_space = true;
            i += 1;
            continue;
        }
        // End トークンは数えない（実トークンが MAX_FORMULA_TOKENS 個まで）。
        if out.len() >= MAX_FORMULA_TOKENS {
            return Err(LIMIT_ERROR.to_string());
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
            push_tok!(Tok::Str(v));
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
            push_tok!(Tok::Quote(v));
            continue;
        }
        if c == '#' {
            let start = i;
            i += 1;
            while i < chars.len()
                && (chars[i].is_alphanumeric()
                    || chars[i] == '/'
                    || chars[i] == '!'
                    || chars[i] == '?')
            {
                i += 1;
            }
            push_tok!(Tok::Err(chars[start..i].iter().collect()));
            continue;
        }
        if c.is_ascii_digit() || (c == '.' && i + 1 < chars.len() && chars[i + 1].is_ascii_digit())
        {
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
            push_tok!(Tok::Num(txt.parse().map_err(|_| "bad number".to_string())?));
            continue;
        }
        if is_word_start(c) {
            let start = i;
            i += 1;
            while i < chars.len() && is_word_char(chars[i]) {
                i += 1;
            }
            push_tok!(Tok::Word(chars[start..i].iter().collect()));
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
                push_tok!(Tok::Op(op.to_string()));
                i += 2;
                continue;
            }
        }
        if "+-*/^&=<>%".contains(c) {
            push_tok!(Tok::Op(c.to_string()));
            i += 1;
            continue;
        }
        push_tok!(Tok::Sym(c));
        i += 1;
    }
    out.push(Tok::End);
    spaced.push(false);
    Ok(Tokens { toks: out, spaced })
}

struct Parser {
    toks: Vec<Tok>,
    spaced: Vec<bool>,
    pos: usize,
    depth: usize,
    /// 関数引数や配列要素の中では `,` が区切りなので、和集合として扱わない。
    comma_is_separator: bool,
}

impl Parser {
    fn new(tokens: Tokens) -> Parser {
        Parser {
            toks: tokens.toks,
            spaced: tokens.spaced,
            pos: 0,
            depth: 0,
            comma_is_separator: false,
        }
    }
    /// 現在のトークンの直前に空白があったか。
    fn current_spaced(&self) -> bool {
        self.spaced.get(self.pos).copied().unwrap_or(false)
    }
    fn current(&self) -> &Tok {
        self.toks.get(self.pos).unwrap_or(&Tok::End)
    }
    fn advance(&mut self) {
        if self.pos < self.toks.len() - 1 {
            self.pos += 1;
        }
    }
    fn parse(&mut self) -> Result<Node, String> {
        if self.toks.len().saturating_sub(1) > MAX_FORMULA_TOKENS {
            return Err(LIMIT_ERROR.to_string());
        }
        // トップレベルでは `,` を参照の和集合（複数エリアの名前定義など）として扱う。
        self.comma_is_separator = false;
        let n = self.parse_cmp()?;
        if !matches!(self.current(), Tok::End) {
            return Err(format!("unexpected token: {:?}", self.current()));
        }
        Ok(n)
    }
    /// 参照演算子（交差 = 空白、和集合 = カンマ）。算術より高い優先順位で解析する。
    fn parse_reference(&mut self) -> Result<Node, String> {
        let first = self.parse_intersect()?;
        if self.comma_is_separator || !matches!(self.current(), Tok::Sym(',')) {
            return Ok(first);
        }
        let mut items = vec![first];
        while matches!(self.current(), Tok::Sym(',')) {
            self.advance();
            items.push(self.parse_intersect()?);
        }
        // 入れ子の和集合 `(A1,(A2,A3))` は平坦化する。
        let mut flat: Vec<Node> = Vec::new();
        for n in items {
            match &n {
                Node::Union(inner) => flat.extend(inner.iter().cloned()),
                _ => flat.push(n),
            }
        }
        // 和集合は参照（セル・範囲・交差・名前）だけを受け付ける。
        if flat.iter().any(|n| !is_reference_node(n)) {
            return Err("union requires references".to_string());
        }
        Ok(Node::Union(flat))
    }
    /// 交差演算子: 空白で区切られた参照 `A1:C3 B2:D4`。
    fn parse_intersect(&mut self) -> Result<Node, String> {
        let mut n = self.parse_primary()?;
        while self.current_spaced() && self.starts_reference() {
            let rhs = self.parse_primary()?;
            if !is_reference_node(&n) || !is_reference_node(&rhs) {
                return Err("intersection requires references".to_string());
            }
            n = Node::Intersect(Box::new(n), Box::new(rhs));
        }
        Ok(n)
    }
    fn parse_cmp(&mut self) -> Result<Node, String> {
        if self.depth >= MAX_FORMULA_DEPTH {
            return Err(LIMIT_ERROR.to_string());
        }
        self.depth += 1;
        let result = self.parse_cmp_inner();
        self.depth -= 1;
        result
    }
    fn parse_cmp_inner(&mut self) -> Result<Node, String> {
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
        // 前置演算子（+ - @）は再帰せずに集めてから組み立てる。
        let mut prefixes: Vec<char> = Vec::new();
        loop {
            match self.current().clone() {
                Tok::Op(op) if op == "+" || op == "-" => {
                    self.advance();
                    prefixes.push(op.chars().next().unwrap());
                }
                Tok::Sym('@') => {
                    self.advance();
                    prefixes.push('@');
                }
                _ => break,
            }
        }
        let mut n = self.parse_percent()?;
        for op in prefixes.into_iter().rev() {
            n = Node::Unary(op, Box::new(n));
        }
        Ok(n)
    }
    /// 後置 `%`（参照演算子より低い優先順位）。
    fn parse_percent(&mut self) -> Result<Node, String> {
        let mut n = self.parse_reference()?;
        while matches!(self.current(), Tok::Op(op) if op == "%") {
            self.advance();
            n = Node::Unary('%', Box::new(n));
        }
        Ok(n)
    }
    /// 現在のトークンが参照の開始（セル/列/シート参照）か。
    fn starts_reference(&self) -> bool {
        match self.current() {
            Tok::Word(w) => {
                parse_a1(w).is_some()
                    || parse_col(w).is_some()
                    || matches!(
                        self.toks.get(self.pos + 1),
                        Some(Tok::Sym('!')) | Some(Tok::Sym(':'))
                    )
                    // 定義名も交差の右辺候補（参照かどうかは解決時に判定する）。
                    || (!w.eq_ignore_ascii_case("TRUE")
                        && !w.eq_ignore_ascii_case("FALSE")
                        && !matches!(self.toks.get(self.pos + 1), Some(Tok::Sym('('))))
            }
            Tok::Quote(_) => matches!(self.toks.get(self.pos + 1), Some(Tok::Sym('!'))),
            // 全行参照 `2:2`
            Tok::Num(_) => {
                self.row_number_at(self.pos).is_some()
                    && matches!(self.toks.get(self.pos + 1), Some(Tok::Sym(':')))
                    && self.row_number_at(self.pos + 2).is_some()
            }
            // 空白区切りの `(参照)` も交差の右辺になる
            Tok::Sym('(') => true,
            // 外部ブック参照（未解決参照として #REF! になる）
            Tok::Sym('[') => true,
            _ => false,
        }
    }
    fn parse_primary(&mut self) -> Result<Node, String> {
        match self.current().clone() {
            Tok::Num(n) => {
                self.advance();
                // 全行参照 `2:2`（`2:$2` も）。
                let full_row = row_number(n).and_then(|r1| {
                    if matches!(self.current(), Tok::Sym(':')) {
                        self.row_number_at(self.pos + 1).map(|r2| (r1, r2))
                    } else {
                        None
                    }
                });
                if let Some((r1, r2)) = full_row {
                    self.advance();
                    self.advance();
                    return Ok(Node::Ref(RefNode::new(None, None, r1, 0, r2, 0)));
                }
                if n.is_finite() {
                    Ok(Node::Lit(Value::Number(n)))
                } else {
                    Ok(Node::Lit(Value::err("#NUM!")))
                }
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
                    let (first, second) = split_sheet_range(&s);
                    return self.parse_ref_after_sheet(Some(first), second);
                }
                Ok(Node::Lit(Value::Text(s)))
            }
            Tok::Word(w) => {
                self.advance();
                if matches!(self.current(), Tok::Sym('('))
                    && (!self.current_spaced() || is_known_function(&w.to_ascii_uppercase()))
                {
                    self.advance();
                    let mut args = Vec::new();
                    let saved_sep = self.comma_is_separator;
                    self.comma_is_separator = true;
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
                    self.comma_is_separator = saved_sep;
                    if !matches!(self.current(), Tok::Sym(')')) {
                        return Err("expected ')'".to_string());
                    }
                    self.advance();
                    return Ok(Node::Call(w.to_ascii_uppercase(), args));
                }
                if matches!(self.current(), Tok::Sym('!')) {
                    self.advance();
                    return self.parse_ref_after_sheet(Some(w), None);
                }
                // 構造化参照（テーブル）: `Table1[列名]`。テーブル定義は読まないので #REF!。
                // 空白を挟んだ `[` は外部ブック参照（交差の右辺など）なので消費しない。
                if matches!(self.current(), Tok::Sym('[')) && !self.current_spaced() {
                    self.skip_brackets()?;
                    while matches!(self.current(), Tok::Sym('[')) {
                        self.skip_brackets()?;
                    }
                    return Ok(Node::BrokenRef);
                }
                // 3D 参照: `Sheet1:Sheet3!A1`
                if let Some(end_sheet) = self.three_d_sheet_end() {
                    self.advance(); // ':'
                    self.advance(); // 終了シート名
                    self.advance(); // '!'
                    return self.parse_ref_after_sheet(Some(w), Some(end_sheet));
                }
                if w.eq_ignore_ascii_case("TRUE") {
                    return Ok(Node::Lit(Value::Bool(true)));
                }
                if w.eq_ignore_ascii_case("FALSE") {
                    return Ok(Node::Lit(Value::Bool(false)));
                }
                if let Some((r, c)) = parse_a1(&w) {
                    return self.finish_ref(None, None, r, c);
                }
                if let Some(c) = parse_col(&w) {
                    if matches!(self.current(), Tok::Sym(':')) {
                        self.advance();
                        if let Tok::Word(w2) = self.current().clone() {
                            if let Some(c2) = parse_col(&w2) {
                                self.advance();
                                return Ok(Node::Ref(RefNode::new(None, None, 0, c, 0, c2)));
                            }
                        }
                    }
                }
                // 全行参照 `$2:$2`
                if let Some(r) = parse_row(&w) {
                    if matches!(self.current(), Tok::Sym(':')) {
                        return self.finish_row_ref(None, None, r);
                    }
                }
                Ok(Node::Name(w))
            }
            Tok::Sym('{') => {
                self.advance();
                if matches!(self.current(), Tok::Sym('}')) {
                    return Err("empty array".to_string());
                }
                let mut rows: Vec<Vec<Node>> = Vec::new();
                let mut row: Vec<Node> = Vec::new();
                let saved_sep = self.comma_is_separator;
                self.comma_is_separator = true;
                loop {
                    row.push(self.parse_cmp()?);
                    match self.current() {
                        Tok::Sym(',') => {
                            self.advance();
                        }
                        Tok::Sym(';') => {
                            self.advance();
                            rows.push(std::mem::take(&mut row));
                        }
                        Tok::Sym('}') => {
                            self.advance();
                            rows.push(row);
                            break;
                        }
                        x => return Err(format!("unexpected token in array: {:?}", x)),
                    }
                }
                self.comma_is_separator = saved_sep;
                let width = rows.first().map(|r| r.len()).unwrap_or(0);
                if width == 0 || rows.iter().any(|r| r.len() != width) {
                    return Err("array rows must have the same length".to_string());
                }
                Ok(Node::Array(rows))
            }
            // 外部ブック参照: `[Book1.xlsx]Sheet1!A1` / `[1]Sheet1!A1` / `[Book]Name`
            Tok::Sym('[') => self.parse_external_ref(),
            Tok::Sym('(') => {
                self.advance();
                let saved_sep = self.comma_is_separator;
                self.comma_is_separator = false;
                let n = self.parse_cmp()?;
                self.comma_is_separator = saved_sep;
                if !matches!(self.current(), Tok::Sym(')')) {
                    return Err("expected ')'".to_string());
                }
                self.advance();
                Ok(n)
            }
            x => Err(format!("unexpected token: {:?}", x)),
        }
    }
    /// 位置 `idx` のトークンが行番号（`2` または `$2`）なら数値にする。
    fn row_number_at(&self, idx: usize) -> Option<u32> {
        match self.toks.get(idx) {
            Some(Tok::Num(m)) => row_number(*m),
            Some(Tok::Word(w)) => parse_row(w),
            _ => None,
        }
    }
    /// `Sheet!2:2` のような全行参照の `:行` を読み取る（現在位置は `:`）。
    fn finish_row_ref(
        &mut self,
        sheet: Option<String>,
        sheet2: Option<String>,
        r1: u32,
    ) -> Result<Node, String> {
        if !matches!(self.current(), Tok::Sym(':')) {
            return Err(format!("bad reference: {}", r1));
        }
        let r2 = self
            .row_number_at(self.pos + 1)
            .ok_or_else(|| "expected range end".to_string())?;
        self.advance();
        self.advance();
        Ok(Node::Ref(RefNode::new(sheet, sheet2, r1, 0, r2, 0)))
    }
    /// 現在位置が `: シート2 !` なら終了シート名を返す。
    fn three_d_sheet_end(&self) -> Option<String> {
        if !matches!(self.toks.get(self.pos), Some(Tok::Sym(':'))) {
            return None;
        }
        let end = match self.toks.get(self.pos + 1) {
            Some(Tok::Word(w)) => w.clone(),
            _ => return None,
        };
        if matches!(self.toks.get(self.pos + 2), Some(Tok::Sym('!'))) {
            Some(end)
        } else {
            None
        }
    }
    /// `[...]` を入れ子も含めて読み飛ばす（現在位置は `[`）。
    fn skip_brackets(&mut self) -> Result<(), String> {
        if !matches!(self.current(), Tok::Sym('[')) {
            return Err("expected '['".to_string());
        }
        let mut depth = 0usize;
        loop {
            match self.current() {
                Tok::Sym('[') => {
                    depth += 1;
                    self.advance();
                }
                Tok::Sym(']') => {
                    depth -= 1;
                    self.advance();
                    if depth == 0 {
                        return Ok(());
                    }
                }
                Tok::End => return Err("unterminated '['".to_string()),
                _ => self.advance(),
            }
        }
    }
    /// 外部ブック参照を読み飛ばして `#REF!` にする（外部ブックは読めないため）。
    fn parse_external_ref(&mut self) -> Result<Node, String> {
        self.skip_brackets()?;
        let has_bang = matches!(self.current(), Tok::Word(_) | Tok::Quote(_))
            && matches!(self.toks.get(self.pos + 1), Some(Tok::Sym('!')));
        if has_bang {
            self.advance();
            self.advance();
            self.skip_reference_tail()?;
        } else if matches!(self.current(), Tok::Word(_)) {
            // 外部ブックの定義名 `[Book]Name`
            self.advance();
        }
        Ok(Node::BrokenRef)
    }
    fn skip_reference_tail(&mut self) -> Result<(), String> {
        // セル参照・列参照・全行参照（`2:2`）・エラー参照を受け付ける。
        let is_ref_tok = |t: &Tok| matches!(t, Tok::Word(_) | Tok::Num(_) | Tok::Err(_));
        if !is_ref_tok(&self.current().clone()) {
            return Err(format!("expected reference, got {:?}", self.current()));
        }
        self.advance();
        if matches!(self.current(), Tok::Sym(':')) {
            self.advance();
            if is_ref_tok(&self.current().clone()) {
                self.advance();
            }
        }
        Ok(())
    }
    fn parse_ref_after_sheet(
        &mut self,
        sheet: Option<String>,
        sheet2: Option<String>,
    ) -> Result<Node, String> {
        // `Sheet!2:2` の全行参照。
        if let Some(r) = self.row_number_at(self.pos) {
            if matches!(self.toks.get(self.pos + 1), Some(Tok::Sym(':'))) {
                self.advance();
                return self.finish_row_ref(sheet, sheet2, r);
            }
        }
        let w = match self.current().clone() {
            Tok::Word(w) => {
                self.advance();
                w
            }
            Tok::Err(e) => {
                self.advance();
                return Ok(Node::Lit(Value::Error(e)));
            }
            x => return Err(format!("expected reference, got {:?}", x)),
        };
        if let Some((r, c)) = parse_a1(&w) {
            return self.finish_ref(sheet, sheet2, r, c);
        }
        if let Some(c) = parse_col(&w) {
            if matches!(self.current(), Tok::Sym(':')) {
                self.advance();
                if let Tok::Word(w2) = self.current().clone() {
                    if let Some(c2) = parse_col(&w2) {
                        self.advance();
                        return Ok(Node::Ref(RefNode::new(sheet, sheet2, 0, c, 0, c2)));
                    }
                }
            }
        }
        Err(format!("bad reference: {}", w))
    }
    fn finish_ref(
        &mut self,
        sheet: Option<String>,
        sheet2: Option<String>,
        r1: u32,
        c1: u32,
    ) -> Result<Node, String> {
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
            return Ok(Node::Ref(RefNode::new(sheet, sheet2, r1, c1, r2, c2)));
        }
        Ok(Node::Ref(RefNode::new(sheet, sheet2, r1, c1, r1, c1)))
    }
}

/// 0 は無制限（全行・全列）を表す。1 始まりの範囲に直す。
fn axis_bounds(lo: u32, hi: u32) -> Option<(u32, u32)> {
    if lo == 0 && hi == 0 {
        None
    } else {
        Some((lo.max(1), if hi == 0 { u32::MAX } else { hi }))
    }
}

/// 交差演算の結果。
#[derive(Clone)]
enum AreaResult {
    /// 参照として解決できた。
    Area(RefNode),
    /// 重なりが無い（`#NULL!`）。
    Empty,
    /// 存在しないシートなど無効な参照（`#REF!`）。
    InvalidRef,
    /// 参照ではない（動的な値）。
    NotRef,
}

/// 軸の交差。外側 `None` = 交差なし、内側 `None` = 無制限。
fn intersect_axis(a: Option<(u32, u32)>, b: Option<(u32, u32)>) -> Option<Option<(u32, u32)>> {
    match (a, b) {
        (Some(x), Some(y)) => {
            let lo = x.0.max(y.0);
            let hi = x.1.min(y.1);
            if lo > hi {
                None
            } else {
                Some(Some((lo, hi)))
            }
        }
        (Some(x), None) => Some(Some(x)),
        (None, Some(y)) => Some(Some(y)),
        (None, None) => Some(None),
    }
}

/// 参照演算子の対象になれるノードか（セル参照・交差・和集合・名前）。
/// 関数名と `(` の間に空白があっても呼び出しとして扱う既知の関数か。
/// （`SUM (1)` は呼び出し、`A1 (A1)` は交差として扱う）
fn is_known_function(name: &str) -> bool {
    let n = name.trim_start_matches("_XLFN.");
    matches!(
        n,
        "SUM"
            | "AVERAGE"
            | "MIN"
            | "MAX"
            | "COUNT"
            | "COUNTA"
            | "PRODUCT"
            | "MEDIAN"
            | "STDEV"
            | "STDEV.S"
            | "STDEV.P"
            | "VAR"
            | "VAR.S"
            | "VAR.P"
            | "SUMPRODUCT"
            | "COUNTBLANK"
            | "SUMIF"
            | "SUMIFS"
            | "COUNTIF"
            | "COUNTIFS"
            | "AVERAGEIF"
            | "AVERAGEIFS"
            | "AND"
            | "OR"
            | "NOT"
            | "ABS"
            | "INT"
            | "SQRT"
            | "MOD"
            | "POWER"
            | "ROUND"
            | "ROUNDUP"
            | "ROUNDDOWN"
            | "TRUNC"
            | "SIGN"
            | "EXP"
            | "LN"
            | "LOG"
            | "LOG10"
            | "LEN"
            | "TRIM"
            | "UPPER"
            | "LOWER"
            | "VALUE"
            | "LEFT"
            | "RIGHT"
            | "MID"
            | "CONCATENATE"
            | "SUBSTITUTE"
            | "REPLACE"
            | "TEXT"
            | "CONCAT"
            | "TEXTJOIN"
            | "FIND"
            | "SEARCH"
            | "EXACT"
            | "ISBLANK"
            | "ISNUMBER"
            | "ISTEXT"
            | "ISERROR"
            | "ISNA"
            | "ROWS"
            | "COLUMNS"
            | "INDEX"
            | "MATCH"
            | "VLOOKUP"
            | "HLOOKUP"
            | "DATE"
            | "YEAR"
            | "MONTH"
            | "DAY"
            | "TIME"
            | "HOUR"
            | "MINUTE"
            | "SECOND"
            | "WEEKDAY"
            | "TODAY"
            | "NOW"
            | "TRUE"
            | "FALSE"
            | "NA"
            | "PI"
            | "IF"
            | "IFERROR"
            | "IFNA"
            | "IFS"
            | "SWITCH"
            | "CHOOSE"
            | "ROW"
            | "COLUMN"
    )
}

/// 数値を 1 始まりの行番号（1..=1,048,576 の整数）に変換する。
fn row_number(n: f64) -> Option<u32> {
    if n.is_finite() && n.fract() == 0.0 && (1.0..=1_048_576.0).contains(&n) {
        Some(n as u32)
    } else {
        None
    }
}

fn is_reference_node(node: &Node) -> bool {
    matches!(
        node,
        Node::Ref(_) | Node::Union(_) | Node::Intersect(_, _) | Node::Name(_) | Node::BrokenRef
    )
}

/// `'Sheet 1:Sheet 3'` のような 3D 参照のシート名を 2 つに分ける。
fn split_sheet_range(s: &str) -> (String, Option<String>) {
    match s.split_once(':') {
        Some((first, second)) => (first.to_string(), Some(second.to_string())),
        None => (s.to_string(), None),
    }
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
    /// 評価中の数式セルの位置（`@` の暗黙的交差に使う）。
    anchor: Option<(u32, u32)>,
    /// 評価中の定義名（循環参照の検出）。
    evaluating_names: HashSet<String>,
    /// eval_node の入れ子の深さ。
    depth: usize,
    /// 参照解決（`node_area`）の結果キャッシュ（定義名の再解決を避ける）。
    area_cache: HashMap<(String, String), AreaResult>,
    /// この評価で展開したセル数の累計。
    expanded_cells: u64,
    /// 1 回の評価で展開できるセル数の上限（テストで小さくできる）。
    max_eval_cells: u64,
}

impl FormulaBook {
    pub fn open(bytes: &[u8]) -> Result<FormulaBook, Error> {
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
                // `Range::cells()` は範囲の開始位置からの相対座標を返す。
                let (fr0, fc0) = fr.start().unwrap_or((0, 0));
                for (rel_r, rel_c, f) in fr.cells() {
                    if !f.trim().is_empty() {
                        formulas.insert((fr0 + rel_r as u32, fc0 + rel_c as u32), f.clone());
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
            anchor: None,
            evaluating_names: HashSet::new(),
            area_cache: HashMap::new(),
            depth: 0,
            expanded_cells: 0,
            max_eval_cells: MAX_EVAL_CELLS,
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
        let mut parser = Parser::new(lex(expr)?);
        let node = parser.parse()?;
        self.anchor = None;
        self.depth = 0;
        self.expanded_cells = 0;
        self.area_cache.clear();
        let value = self.eval_node(&node, &sheet_name)?;
        // 公開境界では内部の参照エラーコードを通常の `#REF!` に正規化する。
        Ok(match value {
            Value::Range(rows) => Value::Range(
                rows.into_iter()
                    .map(|r| r.into_iter().map(normalize_cell_value).collect())
                    .collect(),
            ),
            other => normalize_cell_value(other),
        })
    }

    /// 定義名が参照（セル・範囲）に解決されるか。定数の定義名は `false`。
    ///
    /// 値の評価と同じく、別名の連鎖を循環検出と深さ上限付きでたどる。
    fn name_is_reference(&self, name: &str) -> Result<bool, String> {
        let mut current = name.to_ascii_uppercase();
        let mut visited: HashSet<String> = HashSet::new();
        for _ in 0..MAX_FORMULA_DEPTH {
            if !visited.insert(current.clone()) {
                return Ok(false);
            }
            let Some(formula) = self.names.get(&current) else {
                return Ok(false);
            };
            let text = formula.trim().trim_start_matches('=');
            let toks = match lex(text) {
                Ok(t) => t,
                Err(e) if e == LIMIT_ERROR => return Err(e),
                Err(_) => return Ok(false),
            };
            let ast = match Parser::new(toks).parse() {
                Ok(a) => a,
                Err(e) if e == LIMIT_ERROR => return Err(e),
                Err(_) => return Ok(false),
            };
            match &ast {
                Node::Ref(_) | Node::Union(_) | Node::Intersect(_, _) => return Ok(true),
                Node::Name(inner) => current = inner.to_ascii_uppercase(),
                _ => return Ok(false),
            }
        }
        // 別名の連鎖が深さ上限を超えた
        Err(LIMIT_ERROR.to_string())
    }

    /// 展開するセル数を累計予算に加える（上限超過は評価制限エラー）。
    fn charge_cells(&mut self, cells: u64) -> Result<(), String> {
        charge(&mut self.expanded_cells, cells, self.max_eval_cells)
    }

    fn normalize_sheet(&self, sheet: &str) -> String {
        self.sheets
            .keys()
            .find(|k| k.eq_ignore_ascii_case(sheet))
            .cloned()
            .unwrap_or_else(|| sheet.to_ascii_lowercase())
    }

    fn eval_node(&mut self, node: &Node, sheet: &str) -> Result<Value, String> {
        if self.depth >= MAX_FORMULA_DEPTH {
            return Err(LIMIT_ERROR.to_string());
        }
        self.depth += 1;
        let result = self.eval_node_inner(node, sheet);
        self.depth -= 1;
        excel_or_ok(result)
    }

    fn eval_node_inner(&mut self, node: &Node, sheet: &str) -> Result<Value, String> {
        match node {
            Node::Lit(v) => Ok(v.clone()),
            Node::BrokenRef => Ok(Value::err(BROKEN_REF)),
            Node::Ref(r) => {
                if let Some(end_sheet) = r.sheet2.as_deref() {
                    let start_sheet = r.sheet.as_deref().unwrap_or(sheet);
                    return self.get_3d_range(start_sheet, end_sheet, r.r1, r.c1, r.r2, r.c2);
                }
                let sh = r
                    .sheet
                    .as_deref()
                    .map(|s| self.normalize_sheet(s))
                    .unwrap_or_else(|| sheet.to_string());
                if !self.sheets.contains_key(&sh) {
                    return Ok(Value::err(BROKEN_REF));
                }
                if r.r1 == r.r2 && r.c1 == r.c2 && r.r1 != 0 && r.c1 != 0 {
                    return self.get_cell(&sh, r.r1 - 1, r.c1 - 1);
                }
                let rr1 = if r.r1 == 0 { None } else { Some(r.r1 - 1) };
                let cc1 = if r.c1 == 0 { None } else { Some(r.c1 - 1) };
                let rr2 = if r.r2 == 0 { None } else { Some(r.r2 - 1) };
                let cc2 = if r.c2 == 0 { None } else { Some(r.c2 - 1) };
                self.get_range(&sh, rr1, cc1, rr2, cc2)
            }
            Node::Name(n) => {
                let key = n.to_ascii_uppercase();
                if !self.evaluating_names.insert(key.clone()) {
                    // 定義名の循環参照
                    return Ok(Value::err(BROKEN_REF));
                }
                let result = match self.names.get(&key).cloned() {
                    Some(formula) => {
                        let text = formula.trim().trim_start_matches('=').to_string();
                        let parsed = lex(&text).and_then(|toks| Parser::new(toks).parse());
                        match parsed {
                            Ok(Node::Lit(Value::Error(ref code))) if code == "#REF!" => {
                                // 壊れた定義名（`=#REF!`）は参照エラーとして扱う。
                                Ok(Value::err(BROKEN_REF))
                            }
                            Ok(ast) => self.eval_node(&ast, sheet),
                            Err(e) if e == LIMIT_ERROR => Err(e),
                            Err(_) => Ok(Value::err(BROKEN_NAME)),
                        }
                    }
                    None => Ok(Value::err(BROKEN_NAME)),
                };
                self.evaluating_names.remove(&key);
                result
            }
            Node::Array(rows) => {
                let cells: u64 = rows.iter().map(|r| r.len() as u64).sum();
                self.charge_cells(cells)?;
                let mut out = Vec::new();
                for row in rows {
                    let mut values = Vec::new();
                    for node in row {
                        let v = self.eval_node(node, sheet)?;
                        values.push(v.scalar().clone());
                    }
                    out.push(values);
                }
                Ok(Value::Range(out))
            }
            Node::Unary(op, arg) => {
                if *op == '@' {
                    if let Node::Ref(r) = &**arg {
                        return self.implicit_intersection(r, sheet);
                    }
                    let v = self.eval_node(arg, sheet)?;
                    // 配列値（配列定数など）への `@` は左上の要素を返す。
                    return Ok(match v {
                        Value::Range(rows) => rows
                            .first()
                            .and_then(|r| r.first())
                            .cloned()
                            .unwrap_or(Value::Empty),
                        other => other,
                    });
                }
                let v = self.eval_node(arg, sheet)?;
                if v.is_error() {
                    return Ok(v);
                }
                if let Value::Range(rows) = &v {
                    let cells: u64 = rows.iter().map(|r| r.len() as u64).sum();
                    self.charge_cells(cells)?;
                    return Ok(unary_elementwise(*op, &v));
                }
                unary_scalar(*op, &v)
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
                if matches!(a, Value::Range(_)) || matches!(b, Value::Range(_)) {
                    // 結果のセル数を確保前に予算へ計上する。
                    let cells = elementwise_cells(&a, &b)?;
                    self.charge_cells(cells)?;
                    return binary_elementwise(op, &a, &b);
                }
                binary_scalar(op, &a, &b)
            }
            Node::Call(name, args) => self.eval_call(name, args, sheet),
            Node::Union(items) => {
                let mut rows: Vec<Vec<Value>> = Vec::new();
                for item in items {
                    // まず参照として解決できるかを確認する（参照先セルのエラー値は
                    // 範囲の要素として保持し、参照自体のエラーだけを返す）。
                    match self.node_area(item, sheet)? {
                        AreaResult::Area(_) => {}
                        AreaResult::InvalidRef => return Ok(Value::err(BROKEN_REF)),
                        AreaResult::Empty => return Ok(Value::err(BROKEN_NULL)),
                        AreaResult::NotRef => {
                            // 複数エリアの定義名はその範囲を連結する。
                            // 参照でない値はエラーだけを伝播し、それ以外は #VALUE!。
                            let union_name = match item {
                                Node::Name(n) => self.name_is_reference(n)?,
                                _ => false,
                            };
                            let v = self.eval_node(item, sheet)?;
                            if union_name {
                                match v {
                                    Value::Range(part) => {
                                        let cells: u64 = part.iter().map(|r| r.len() as u64).sum();
                                        self.charge_cells(cells)?;
                                        rows.extend(part);
                                        continue;
                                    }
                                    Value::Error(e) => return Ok(Value::err(&e)),
                                    _ => return Ok(Value::err(BROKEN_VALUE)),
                                }
                            }
                            if let Some(code) = v.scalar_error() {
                                return Ok(Value::err(&code));
                            }
                            return Ok(Value::err(BROKEN_VALUE));
                        }
                    }
                    let v = self.eval_node(item, sheet)?;
                    match v {
                        Value::Range(part) => {
                            let cells: u64 = part.iter().map(|r| r.len() as u64).sum();
                            self.charge_cells(cells)?;
                            rows.extend(part);
                        }
                        other => {
                            self.charge_cells(1)?;
                            rows.push(vec![other]);
                        }
                    }
                }
                Ok(Value::Range(rows))
            }
            Node::Intersect(a, b) => match self.intersect_nodes(a, b, sheet)? {
                AreaResult::Area(r) => self.eval_node(&Node::Ref(r), sheet),
                AreaResult::Empty => Ok(Value::err(BROKEN_NULL)),
                AreaResult::InvalidRef => Ok(Value::err(BROKEN_REF)),
                AreaResult::NotRef => {
                    // 参照以外（動的な範囲）は位置情報がないので #VALUE!。
                    // 引数のエラーは先に伝播する。
                    let va = self.eval_node(a, sheet)?;
                    if let Some(code) = va.scalar_error() {
                        return Ok(Value::err(&code));
                    }
                    let vb = self.eval_node(b, sheet)?;
                    if let Some(code) = vb.scalar_error() {
                        return Ok(Value::err(&code));
                    }
                    Ok(Value::err(BROKEN_VALUE))
                }
            },
        }
    }

    /// 交差の左辺・右辺を参照として解決して矩形の交差を求める。
    fn intersect_nodes(&mut self, a: &Node, b: &Node, sheet: &str) -> Result<AreaResult, String> {
        // 両辺を先に解決し、無効参照を重なり無しより優先する。
        let ra = self.node_area(a, sheet)?;
        let rb = self.node_area(b, sheet)?;
        if matches!(ra, AreaResult::InvalidRef) || matches!(rb, AreaResult::InvalidRef) {
            return Ok(AreaResult::InvalidRef);
        }
        // 存在しないシートを指す参照も無効参照（重なりを計算する前に調べる）。
        for r in [&ra, &rb] {
            if let AreaResult::Area(r) = r {
                if r.sheet2.is_none() {
                    let sh = r
                        .sheet
                        .as_deref()
                        .map(|s| self.normalize_sheet(s))
                        .unwrap_or_else(|| sheet.to_string());
                    if !self.sheets.contains_key(&sh) {
                        return Ok(AreaResult::InvalidRef);
                    }
                }
            }
        }
        if matches!(ra, AreaResult::NotRef) || matches!(rb, AreaResult::NotRef) {
            return Ok(AreaResult::NotRef);
        }
        let (ra, rb) = match (ra, rb) {
            (AreaResult::Area(ra), AreaResult::Area(rb)) => (ra, rb),
            _ => return Ok(AreaResult::Empty),
        };
        if ra.sheet2.is_some() || rb.sheet2.is_some() {
            return Ok(AreaResult::NotRef);
        }
        let sh_a = ra
            .sheet
            .as_deref()
            .map(|s| self.normalize_sheet(s))
            .unwrap_or_else(|| sheet.to_string());
        let sh_b = rb
            .sheet
            .as_deref()
            .map(|s| self.normalize_sheet(s))
            .unwrap_or_else(|| sheet.to_string());
        // 存在しないシートは #NULL! より先に #REF! にする。
        if !self.sheets.contains_key(&sh_a) || !self.sheets.contains_key(&sh_b) {
            return Ok(AreaResult::InvalidRef);
        }
        if sh_a != sh_b {
            return Ok(AreaResult::Empty);
        }
        let rows = match intersect_axis(axis_bounds(ra.r1, ra.r2), axis_bounds(rb.r1, rb.r2)) {
            Some(v) => v,
            None => return Ok(AreaResult::Empty),
        };
        let cols = match intersect_axis(axis_bounds(ra.c1, ra.c2), axis_bounds(rb.c1, rb.c2)) {
            Some(v) => v,
            None => return Ok(AreaResult::Empty),
        };
        let (r1, r2) = rows.unwrap_or((0, 0));
        let (c1, c2) = cols.unwrap_or((0, 0));
        Ok(AreaResult::Area(RefNode {
            sheet: ra.sheet.clone(),
            sheet2: None,
            r1,
            c1,
            r2,
            c2,
        }))
    }

    /// ノードを参照（セル・範囲・交差の連鎖）として解決する。
    fn node_area(&mut self, node: &Node, sheet: &str) -> Result<AreaResult, String> {
        // 参照解決も eval_node と同じ深さ上限を共有する（長い連鎖でのスタック消費を防ぐ）。
        if self.depth >= MAX_FORMULA_DEPTH {
            return Err(LIMIT_ERROR.to_string());
        }
        // 参照解決の 1 ステップを予算に計上する（定義名の指数的な再解決を止める）。
        self.charge_cells(1)?;
        self.depth += 1;
        let result = self.node_area_inner(node, sheet);
        self.depth -= 1;
        result
    }

    fn node_area_inner(&mut self, node: &Node, sheet: &str) -> Result<AreaResult, String> {
        match node {
            Node::Ref(r) => {
                // 存在しないシート（3D 参照は両端）を指す参照は無効参照。
                // セルのエラー値と区別するため、セルを読む前に確定させる。
                if let Some(end) = r.sheet2.as_deref() {
                    let start = r.sheet.as_deref().unwrap_or(sheet);
                    let known = |name: &str| {
                        self.sheet_order
                            .iter()
                            .any(|s| s.eq_ignore_ascii_case(name))
                    };
                    if !known(start) || !known(end) {
                        return Ok(AreaResult::InvalidRef);
                    }
                } else {
                    let sh = r
                        .sheet
                        .as_deref()
                        .map(|s| self.normalize_sheet(s))
                        .unwrap_or_else(|| sheet.to_string());
                    if !self.sheets.contains_key(&sh) {
                        return Ok(AreaResult::InvalidRef);
                    }
                }
                Ok(AreaResult::Area(r.clone()))
            }
            Node::BrokenRef => Ok(AreaResult::InvalidRef),
            Node::Intersect(a, b) => self.intersect_nodes(a, b, sheet),
            Node::Name(n) => {
                let key = n.to_ascii_uppercase();
                let cache_key = (key.clone(), sheet.to_string());
                if let Some(hit) = self.area_cache.get(&cache_key) {
                    return Ok(hit.clone());
                }
                if !self.evaluating_names.insert(key.clone()) {
                    return Ok(AreaResult::NotRef);
                }
                let result = match self.names.get(&key).cloned() {
                    Some(formula) => {
                        let text = formula.trim().trim_start_matches('=').to_string();
                        let parsed = lex(&text).and_then(|toks| Parser::new(toks).parse());
                        match parsed {
                            Ok(ast) => self.node_area(&ast, sheet),
                            // 構文エラーは参照ではない扱い、制限エラーは伝播する。
                            Err(e) if e == LIMIT_ERROR => Err(e),
                            Err(_) => Ok(AreaResult::NotRef),
                        }
                    }
                    None => Ok(AreaResult::NotRef),
                };
                self.evaluating_names.remove(&key);
                if let Ok(area) = &result {
                    self.area_cache.insert(cache_key, area.clone());
                }
                result
            }
            _ => Ok(AreaResult::NotRef),
        }
    }

    fn get_cell(&mut self, sheet: &str, row: u32, col: u32) -> Result<Value, String> {
        let key = (sheet.to_string(), row, col);
        if let Some(v) = self.cache.get(&key) {
            return Ok(v.clone());
        }
        let model = match self.sheets.get(sheet) {
            Some(s) => s,
            None => return Ok(Value::err(BROKEN_REF)),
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
                    return Ok(Value::err("#REF!"));
                }
                let saved_anchor = self.anchor;
                self.anchor = Some((row, col));
                let parsed =
                    lex(f.trim().trim_start_matches('=')).and_then(|t| Parser::new(t).parse());
                let res = match parsed {
                    Ok(ast) => self.eval_node(&ast, sheet),
                    // 評価制限（トークン数・深さ・予算）は参照先からも伝播させる。
                    Err(e) if e == LIMIT_ERROR => Err(e),
                    Err(_) => Ok(Value::err("#NAME?")),
                };
                self.anchor = saved_anchor;
                self.evaluating.remove(&key);
                // 評価制限は結果をキャッシュせずに呼び出し元へ返す。
                return match res {
                    Ok(value) => {
                        // セルの値は常にスカラー（範囲なら左上）。入れ子の Range を作らない。
                        // 参照エラーはセルのエラー値（#REF!）として保存する。
                        let value = normalize_cell_value(value.scalar().clone());
                        self.cache.insert(key, value.clone());
                        Ok(value)
                    }
                    Err(e) => Err(e),
                };
            }
        }

        let v = match data {
            Some(d) => data_to_value(&d),
            None => Value::Empty,
        };
        let v = normalize_cell_value(v);
        self.cache.insert(key, v.clone());
        Ok(v)
    }

    /// シートで使われている最大の (行, 列)（0 始まり）。空なら (0, 0)。
    fn used_max(&self, sheet: &str) -> (u32, u32) {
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
        (max_r, max_c)
    }

    /// ノードが参照なら論理的な (行数, 列数) を返す（全列・全行参照はシート全体の寸法）。
    fn node_logical_shape(
        &mut self,
        node: &Node,
        sheet: &str,
    ) -> Result<Option<(u64, u64)>, String> {
        match self.node_area(node, sheet)? {
            AreaResult::Area(r) => {
                if r.sheet2.is_some() {
                    return Ok(None);
                }
                let rows = if r.r1 == 0 || r.r2 == 0 {
                    1_048_576u64
                } else {
                    (r.r1.max(r.r2) - r.r1.min(r.r2) + 1) as u64
                };
                let cols = if r.c1 == 0 || r.c2 == 0 {
                    16_384u64
                } else {
                    (r.c1.max(r.c2) - r.c1.min(r.c2) + 1) as u64
                };
                Ok(Some((rows, cols)))
            }
            _ => Ok(None),
        }
    }

    /// `ROWS` / `COLUMNS` 用の論理形状。`INDEX` の行 0・列 0 や配列定数にも対応する。
    /// 形状だけを求めるので、配列要素のエラーは伝播させない。
    fn node_shape(&mut self, node: &Node, sheet: &str) -> Result<Option<(u64, u64)>, String> {
        // 形状探索も eval_node と同じ深さ上限を共有する（定義名をまたいだ連鎖で
        // スタックを消費し尽くさないようにする）。
        if self.depth >= MAX_FORMULA_DEPTH {
            return Err(LIMIT_ERROR.to_string());
        }
        self.depth += 1;
        let result = self.node_shape_inner(node, sheet);
        self.depth -= 1;
        result
    }

    fn node_shape_inner(&mut self, node: &Node, sheet: &str) -> Result<Option<(u64, u64)>, String> {
        match node {
            Node::Array(rows) => Ok(Some((
                rows.len() as u64,
                rows.first().map(|r| r.len()).unwrap_or(0) as u64,
            ))),
            Node::Union(items) => {
                let mut total_rows = 0u64;
                let mut cols: Option<u64> = None;
                for item in items {
                    match self.node_shape(item, sheet)? {
                        Some((r, c)) => {
                            // 幅が揃わない和集合は矩形として扱わない（INDEX などで
                            // 座標が欠けるため、通常の評価経路に任せる）。
                            match cols {
                                None => cols = Some(c),
                                Some(prev) if prev != c => return Ok(None),
                                _ => {}
                            }
                            total_rows = total_rows.saturating_add(r);
                        }
                        None => return Ok(None),
                    }
                }
                Ok(cols.map(|c| (total_rows, c)))
            }
            Node::Call(name, args) => {
                let fn_name = name.trim_start_matches("_XLFN.").to_ascii_uppercase();
                if fn_name != "INDEX" || args.len() < 2 {
                    return Ok(None);
                }
                let Some((base_rows, base_cols)) = self.node_shape(&args[0], sheet)? else {
                    return Ok(None);
                };
                // 添字の評価は 1 回だけにする。複雑な式は形状探索では評価せず、
                // 通常の評価経路に任せる（予算の二重消費を避ける）。
                let cheap = |n: &Node| match n {
                    Node::Lit(_) => true,
                    Node::Ref(r) => r.r1 == r.r2 && r.c1 == r.c2 && r.r1 != 0 && r.c1 != 0,
                    _ => false,
                };
                if !cheap(&args[1]) || (args.len() >= 3 && !cheap(&args[2])) {
                    return Ok(None);
                }
                let row_f = self.eval_node(&args[1], sheet)?.to_number()?;
                let col_f = if args.len() >= 3 {
                    self.eval_node(&args[2], sheet)?.to_number()?
                } else {
                    1.0
                };
                if !row_f.is_finite() || !col_f.is_finite() || row_f < 0.0 || col_f < 0.0 {
                    return Ok(None);
                }
                let (row, col) = (row_f as u64, col_f as u64);
                // 範囲外の座標は通常の評価経路（#REF!）に任せる。
                if row > base_rows || col > base_cols {
                    return Ok(None);
                }
                Ok(Some(match (row == 0, col == 0) {
                    (true, true) => (base_rows, base_cols),
                    // 行 0 は列全体（base_cols 列 × base_rows 行のうち指定列）
                    (true, false) => (base_rows, 1),
                    // 列 0 は行全体
                    (false, true) => (1, base_cols),
                    (false, false) => (1, 1),
                }))
            }
            _ => self.node_logical_shape(node, sheet),
        }
    }

    fn get_range(
        &mut self,
        sheet: &str,
        r1: Option<u32>,
        c1: Option<u32>,
        r2: Option<u32>,
        c2: Option<u32>,
    ) -> Result<Value, String> {
        let (max_r, max_c) = self.used_max(sheet);
        let r1 = r1.unwrap_or(0);
        let c1 = c1.unwrap_or(0);
        let r2 = r2.unwrap_or(max_r);
        let c2 = c2.unwrap_or(max_c);
        if r2 < r1 || c2 < c1 {
            return Ok(Value::Range(Vec::new()));
        }
        let cells = (r2 - r1 + 1) as u64 * (c2 - c1 + 1) as u64;
        if cells > MAX_RANGE_CELLS {
            return Err(LIMIT_ERROR.to_string());
        }
        // 複数の範囲を同時に評価しても膨らまないよう、評価全体で累計する。
        self.charge_cells(cells)?;
        let mut rows = Vec::new();
        for r in r1..=r2 {
            let mut row = Vec::new();
            for c in c1..=c2 {
                row.push(self.get_cell(sheet, r, c)?);
            }
            rows.push(row);
        }
        Ok(Value::Range(rows))
    }

    /// 3D 参照 `Sheet1:Sheet3!A1:B2`。指定シート間のセルを 1 つの範囲にまとめる。
    fn get_3d_range(
        &mut self,
        sheet1: &str,
        sheet2: &str,
        r1: u32,
        c1: u32,
        r2: u32,
        c2: u32,
    ) -> Result<Value, String> {
        let i1 = self
            .sheet_order
            .iter()
            .position(|s| s.eq_ignore_ascii_case(sheet1));
        let i2 = self
            .sheet_order
            .iter()
            .position(|s| s.eq_ignore_ascii_case(sheet2));
        let (Some(i1), Some(i2)) = (i1, i2) else {
            return Ok(Value::err(BROKEN_REF));
        };
        let (lo, hi) = if i1 <= i2 { (i1, i2) } else { (i2, i1) };
        let names: Vec<String> = self.sheet_order[lo..=hi].to_vec();
        let rr1 = if r1 == 0 { None } else { Some(r1 - 1) };
        let cc1 = if c1 == 0 { None } else { Some(c1 - 1) };
        let rr2 = if r2 == 0 { None } else { Some(r2 - 1) };
        let cc2 = if c2 == 0 { None } else { Some(c2 - 1) };
        let mut rows: Vec<Vec<Value>> = Vec::new();
        for name in names {
            let key = name.to_ascii_lowercase();
            if !self.sheets.contains_key(&key) {
                return Ok(Value::err(BROKEN_REF));
            }
            // 各シートの展開は get_range が累計予算に数える。
            match self.get_range(&key, rr1, cc1, rr2, cc2)? {
                Value::Range(part) => rows.extend(part),
                _ => return Ok(Value::err(BROKEN_REF)),
            }
        }
        Ok(Value::Range(rows))
    }

    /// `@範囲` の暗黙的交差。数式セルの位置（アンカー）と交差する行・列の値を返す。
    fn implicit_intersection(&mut self, r: &RefNode, sheet: &str) -> Result<Value, String> {
        let sh = r
            .sheet
            .as_deref()
            .map(|s| self.normalize_sheet(s))
            .unwrap_or_else(|| sheet.to_string());
        if !self.sheets.contains_key(&sh) {
            return Ok(Value::err(BROKEN_REF));
        }
        if r.r1 != 0 && r.r1 == r.r2 && r.c1 != 0 && r.c1 == r.c2 {
            return self.get_cell(&sh, r.r1 - 1, r.c1 - 1);
        }
        let Some((anchor_row, anchor_col)) = self.anchor else {
            return Ok(Value::err("#VALUE!"));
        };
        let (row, col) = (anchor_row + 1, anchor_col + 1);
        if r.r1 != 0 && r.r1 == r.r2 {
            // 1 行の範囲 → アンカーの列で交差する
            let c1 = r.c1.max(1);
            let c2 = if r.c2 == 0 { u32::MAX } else { r.c2 };
            if col >= c1 && col <= c2 {
                return self.get_cell(&sh, r.r1 - 1, col - 1);
            }
            return Ok(Value::err("#VALUE!"));
        }
        if r.c1 != 0 && r.c1 == r.c2 {
            // 1 列の範囲 → アンカーの行で交差する
            let r1 = r.r1.max(1);
            let r2 = if r.r2 == 0 { u32::MAX } else { r.r2 };
            if row >= r1 && row <= r2 {
                return self.get_cell(&sh, row - 1, r.c1 - 1);
            }
            return Ok(Value::err("#VALUE!"));
        }
        Ok(Value::err("#VALUE!"))
    }

    fn eval_call(&mut self, name: &str, args: &[Node], sheet: &str) -> Result<Value, String> {
        let fn_name = name.trim_start_matches("_XLFN.").to_ascii_uppercase();
        if fn_name == "IF" {
            if args.len() < 2 {
                return Ok(Value::err("#VALUE!"));
            }
            let cond = self.eval_node(&args[0], sheet)?;
            if let Some(code) = cond.scalar_error() {
                return Ok(Value::err(&code));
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
        if fn_name == "IFERROR" || fn_name == "IFNA" {
            if args.len() < 2 {
                return Ok(Value::err("#VALUE!"));
            }
            let only_na = fn_name == "IFNA";
            let v = self.eval_node(&args[0], sheet)?;
            let is_target = |c: &Value| match c {
                Value::Error(e) => !only_na || e == "#N/A",
                _ => false,
            };
            if let Value::Range(rows) = &v {
                // 配列は対象のエラー要素だけを代替値に置き換える。
                if !rows.iter().any(|r| r.iter().any(is_target)) {
                    return Ok(v);
                }
                let fallback = self.eval_node(&args[1], sheet)?;
                // 1x1 の範囲はスカラー代替値として扱う。
                let fallback_scalar = match &fallback {
                    Value::Range(fb) if fb.len() == 1 && fb.first().map(|r| r.len()) == Some(1) => {
                        Some(fb[0][0].scalar().clone())
                    }
                    Value::Range(_) => None,
                    other => Some(other.scalar().clone()),
                };
                let same_shape = matches!(&fallback, Value::Range(fb)
                    if fb.len() == rows.len()
                        && fb.iter().zip(rows).all(|(x, y)| x.len() == y.len()));
                if fallback_scalar.is_none() && !same_shape {
                    return Ok(Value::err("#N/A"));
                }
                // 実際に作る結果のセル数だけを、確保前に課金する。
                let cells: u64 = rows.iter().map(|r| r.len() as u64).sum();
                self.charge_cells(cells)?;
                let mapped: Vec<Vec<Value>> = match (&fallback, &fallback_scalar) {
                    (_, Some(fb)) => rows
                        .iter()
                        .map(|r| {
                            r.iter()
                                .map(|c| if is_target(c) { fb.clone() } else { c.clone() })
                                .collect()
                        })
                        .collect(),
                    (Value::Range(fb), None) => rows
                        .iter()
                        .zip(fb)
                        .map(|(r, f)| {
                            r.iter()
                                .zip(f)
                                .map(|(c, fv)| {
                                    if is_target(c) {
                                        fv.scalar().clone()
                                    } else {
                                        c.clone()
                                    }
                                })
                                .collect()
                        })
                        .collect(),
                    _ => return Ok(Value::err("#N/A")),
                };
                return Ok(Value::Range(mapped));
            }
            if let Some(code) = v.scalar_error() {
                if is_target(&Value::Error(code.clone())) {
                    return self.eval_node(&args[1], sheet);
                }
                return Ok(Value::err(&code));
            }
            return Ok(v);
        }
        if fn_name == "IFS" {
            if args.len() < 2 || !args.len().is_multiple_of(2) {
                return Ok(Value::err("#VALUE!"));
            }
            for pair in args.chunks(2) {
                let cond = self.eval_node(&pair[0], sheet)?;
                if let Some(code) = cond.scalar_error() {
                    return Ok(Value::err(&code));
                }
                if cond.to_bool()? {
                    return self.eval_node(&pair[1], sheet);
                }
            }
            return Ok(Value::err("#N/A"));
        }
        if fn_name == "SWITCH" {
            if args.len() < 3 {
                return Ok(Value::err("#VALUE!"));
            }
            let expr = self.eval_node(&args[0], sheet)?;
            if let Some(code) = expr.scalar_error() {
                return Ok(Value::err(&code));
            }
            let rest = &args[1..];
            let pairs = rest.len() / 2;
            for i in 0..pairs {
                let case = self.eval_node(&rest[i * 2], sheet)?;
                if let Some(code) = case.scalar_error() {
                    return Ok(Value::err(&code));
                }
                if compare_values(&case, &expr) == 0 {
                    return self.eval_node(&rest[i * 2 + 1], sheet);
                }
            }
            if rest.len() % 2 == 1 {
                return self.eval_node(&rest[rest.len() - 1], sheet);
            }
            return Ok(Value::err("#N/A"));
        }
        if fn_name == "CHOOSE" {
            if args.len() < 2 {
                return Ok(Value::err("#VALUE!"));
            }
            let idx = self.eval_node(&args[0], sheet)?;
            if let Some(code) = idx.scalar_error() {
                return Ok(Value::err(&code));
            }
            let n = idx.to_number()?;
            if !n.is_finite() || n < 1.0 {
                return Ok(Value::err("#VALUE!"));
            }
            let n = n.trunc() as usize;
            return match args.get(n) {
                Some(node) => self.eval_node(node, sheet),
                None => Ok(Value::err("#VALUE!")),
            };
        }
        if fn_name == "ROW" || fn_name == "COLUMN" {
            let is_row = fn_name == "ROW";
            if args.is_empty() {
                return Ok(match self.anchor {
                    Some((r, c)) => Value::Number(if is_row {
                        (r + 1) as f64
                    } else {
                        (c + 1) as f64
                    }),
                    None => Value::err("#VALUE!"),
                });
            }
            match self.node_area(&args[0], sheet)? {
                AreaResult::Area(r) => {
                    let sh = r
                        .sheet
                        .as_deref()
                        .map(|s| self.normalize_sheet(s))
                        .unwrap_or_else(|| sheet.to_string());
                    if !self.sheets.contains_key(&sh) {
                        return Ok(Value::err("#REF!"));
                    }
                    let n = if is_row {
                        if r.r1 == 0 {
                            1
                        } else {
                            r.r1
                        }
                    } else if r.c1 == 0 {
                        1
                    } else {
                        r.c1
                    };
                    return Ok(Value::Number(n as f64));
                }
                AreaResult::Empty => return Ok(Value::err(BROKEN_NULL)),
                AreaResult::InvalidRef => return Ok(Value::err(BROKEN_REF)),
                // 参照以外（動的な範囲）は位置情報がないので #VALUE!。
                // 引数そのもののエラー（`ROW(#REF!)` など）は先に伝播する。
                AreaResult::NotRef => {
                    let v = self.eval_node(&args[0], sheet)?;
                    if let Some(code) = v.scalar_error() {
                        return Ok(Value::err(&code));
                    }
                    return Ok(Value::err(BROKEN_VALUE));
                }
            }
        }

        // COUNTBLANK は空白を数えるため、全列・全行参照の未使用セルも空白として
        // 数える。論理的なセル数が上限を超える場合は評価制限エラーにする。
        if fn_name == "COUNTBLANK" && args.len() == 1 {
            if let Some((rows, cols)) = self.node_shape(&args[0], sheet)? {
                let logical = rows.saturating_mul(cols);
                // 論理セル数を予算に計上する（予算外なら評価制限エラー）。
                self.charge_cells(logical)?;
                let v = self.eval_node(&args[0], sheet)?;
                let is_blank = |c: &Value| {
                    matches!(c.scalar(), Value::Empty)
                        || matches!(c.scalar(), Value::Text(t) if t.is_empty())
                };
                let mut non_blank = 0u64;
                match &v {
                    Value::Range(rows_v) => {
                        for r in rows_v {
                            for c in r {
                                if !is_blank(c) {
                                    non_blank += 1;
                                }
                            }
                        }
                    }
                    // エラーセルは空白ではない（COUNTBLANK は 0 を返す）。
                    other => {
                        if !is_blank(other) {
                            non_blank += 1;
                        }
                    }
                }
                return Ok(Value::Number(logical.saturating_sub(non_blank) as f64));
            }
        }

        // ROWS / COLUMNS は参照の論理的な寸法を返す（全列・全行参照を実体化しない）。
        if fn_name == "ROWS" || fn_name == "COLUMNS" {
            if args.len() != 1 {
                return Ok(Value::err("#VALUE!"));
            }
            if let Some((rows, cols)) = self.node_shape(&args[0], sheet)? {
                let n = if fn_name == "ROWS" { rows } else { cols };
                return Ok(Value::Number(n as f64));
            }
            let v = self.eval_node(&args[0], sheet)?;
            let n = match &v {
                Value::Range(r) => {
                    if fn_name == "ROWS" {
                        r.len()
                    } else {
                        r.first().map(|x| x.len()).unwrap_or(0)
                    }
                }
                other => {
                    // 配列・範囲の形状は要素のエラーより先に決まる。
                    if let Some(code) = other.scalar_error() {
                        return Ok(Value::err(&code));
                    }
                    1
                }
            };
            return Ok(Value::Number(n as f64));
        }

        // SUMIF / AVERAGEIF の対象範囲が参照なら、条件範囲と同じ形状に左上から展開する。
        // 形状は論理的な寸法（全列・全行参照はシート全体）で比べる。
        if (fn_name == "SUMIF" || fn_name == "AVERAGEIF") && args.len() >= 3 {
            let crit_shape = self.node_shape(&args[0], sheet)?;
            if let AreaResult::Area(r) = self.node_area(&args[2], sheet)? {
                if r.sheet2.is_none() {
                    let target_shape = self.node_shape(&args[2], sheet)?;
                    // 論理形状が同じなら対象範囲をそのまま使う（C:C と C:C など）。
                    if crit_shape.is_some() && crit_shape != target_shape {
                        let (rows, cols) = crit_shape.unwrap_or((1, 1));
                        let sh = r
                            .sheet
                            .as_deref()
                            .map(|s| self.normalize_sheet(s))
                            .unwrap_or_else(|| sheet.to_string());
                        // 未使用セルは空白なので、対象シートの使用済み範囲までで足りる。
                        let (used_r, used_c) = self.used_max(&sh);
                        let rows = rows.min(used_r as u64 + 1).max(1) as u32;
                        let cols = cols.min(used_c as u64 + 1).max(1) as u32;
                        // 全列参照（C:C）や全行参照は 1 行目・1 列目から展開する。
                        let (r1, r2) = if r.r1 == 0 {
                            (1, rows)
                        } else {
                            (r.r1, r.r1.saturating_add(rows - 1))
                        };
                        let (c1, c2) = if r.c1 == 0 {
                            (1, cols)
                        } else {
                            (r.c1, r.c1.saturating_add(cols - 1))
                        };
                        let expanded = RefNode {
                            sheet: r.sheet.clone(),
                            sheet2: None,
                            r1,
                            c1,
                            r2,
                            c2,
                        };
                        let crit_range = self.eval_node(&args[0], sheet)?;
                        let crit = self.eval_node(&args[1], sheet)?;
                        if let Some(code) = crit.scalar_error() {
                            return Ok(Value::err(&code));
                        }
                        let target = self.eval_node(&Node::Ref(expanded), sheet)?;
                        let vals2 = vec![crit_range, crit, target];
                        let shapes2 = vec![crit_shape, None, crit_shape];
                        return conditional(
                            &fn_name,
                            &vals2,
                            &shapes2,
                            &mut self.expanded_cells,
                            self.max_eval_cells,
                        );
                    }
                }
            }
        }

        let mut vals = Vec::new();
        for a in args {
            vals.push(self.eval_node(a, sheet)?);
        }
        // 集計・論理関数は範囲内のエラーを自前で扱う（COUNT/COUNTA は無視、
        // SUM/AVERAGE/MIN/MAX/AND/OR は Value::Error として返す）。
        let range_error_tolerant = matches!(
            fn_name.as_str(),
            "SUM"
                | "AVERAGE"
                | "MIN"
                | "MAX"
                | "COUNT"
                | "COUNTA"
                | "AND"
                | "OR"
                | "PRODUCT"
                | "MEDIAN"
                | "STDEV"
                | "STDEV.S"
                | "STDEV.P"
                | "VAR"
                | "VAR.S"
                | "VAR.P"
                | "SUMIF"
                | "SUMIFS"
                | "COUNTIF"
                | "COUNTIFS"
                | "AVERAGEIF"
                | "AVERAGEIFS"
                | "COUNTBLANK"
                | "SUMPRODUCT"
                | "CONCAT"
                | "TEXTJOIN"
        );
        // エラーを検査する関数（IS*）と、範囲から 1 セルを選ぶ INDEX は
        // 引数のエラーで短絡しない。
        let inspects_errors = matches!(
            fn_name.as_str(),
            "ISBLANK"
                | "ISNUMBER"
                | "ISTEXT"
                | "ISERROR"
                | "ISNA"
                | "INDEX"
                | "MATCH"
                | "VLOOKUP"
                | "HLOOKUP"
        );
        if !range_error_tolerant && !inspects_errors {
            if let Some(code) = vals.iter().find_map(|v| v.scalar_error()) {
                return Ok(Value::err(&code));
            }
        }
        // 参照エラー（無効な参照・未定義の定義名・重なりの無い交差・参照に
        // 解決できない参照演算子）は内部コードで表され、セルのエラー値と区別して
        // 伝播する。分岐（IF）や INDEX を経由していても同じ扱いになる。
        if !inspects_errors {
            for v in &vals {
                if let Some(code) = v.scalar_error() {
                    if is_ref_error_code(&code) {
                        return Ok(Value::err(&code));
                    }
                }
            }
        }
        // 条件集計は論理形状（全列・全行参照はシート全体）で形状を検証する。
        let mut logical_shapes: Vec<Option<(u64, u64)>> = Vec::new();
        if matches!(
            fn_name.as_str(),
            "SUMIF"
                | "COUNTIF"
                | "AVERAGEIF"
                | "SUMIFS"
                | "COUNTIFS"
                | "AVERAGEIFS"
                | "SUMPRODUCT"
                | "INDEX"
        ) {
            for a in args {
                // INDEX を含む参照も論理寸法で扱う。
                logical_shapes.push(self.node_shape(a, sheet)?);
            }
        }
        // 参照（セル・定義名）由来の引数は範囲と同じ扱いにする（SUM(A1) の文字列を無視）。
        // 定義名は参照に解決されるものだけを参照扱いにする（定数の定義名は対象外）。
        let mut from_ref: Vec<bool> = Vec::with_capacity(args.len());
        for a in args {
            let is_ref = match a {
                Node::Ref(_) | Node::Union(_) | Node::Intersect(_, _) => true,
                Node::Name(n) => self.name_is_reference(n)?,
                _ => false,
            };
            from_ref.push(is_ref);
        }
        // 平坦化が必要な関数だけ、確保前にセル数を予算へ計上してから実体化する。
        let needs_flat = matches!(
            fn_name.as_str(),
            "SUM"
                | "AVERAGE"
                | "MIN"
                | "MAX"
                | "COUNT"
                | "COUNTA"
                | "AND"
                | "OR"
                | "PRODUCT"
                | "MEDIAN"
                | "STDEV"
                | "STDEV.S"
                | "STDEV.P"
                | "VAR"
                | "VAR.S"
                | "VAR.P"
        );
        let flat = if needs_flat {
            let flat_len: u64 = vals
                .iter()
                .map(|v| match v {
                    Value::Range(rows) => rows.iter().map(|r| r.len() as u64).sum::<u64>(),
                    _ => 1,
                })
                .sum();
            self.charge_cells(flat_len)?;
            flatten_args_with(&vals, &from_ref)
        } else {
            Vec::new()
        };
        call_function(
            &fn_name,
            &vals,
            &flat,
            &from_ref,
            &logical_shapes,
            &mut self.expanded_cells,
            self.max_eval_cells,
        )
    }
}

/// 関数名から実装を振り分ける（`IF` / `IFERROR` は `eval_call` 側で先に処理する）。
fn call_function(
    name: &str,
    vals: &[Value],
    flat: &[ArgValue],
    from_ref: &[bool],
    shapes: &[Option<(u64, u64)>],
    expanded: &mut u64,
    limit: u64,
) -> Result<Value, String> {
    match name {
        "SUM" | "AVERAGE" | "MIN" | "MAX" | "COUNT" | "COUNTA" | "PRODUCT" => aggregate(name, flat),
        "MEDIAN" | "STDEV" | "STDEV.S" | "STDEV.P" | "VAR" | "VAR.S" | "VAR.P" => stats(name, flat),
        "SUMPRODUCT" | "COUNTBLANK" => stats_ranges(name, vals, shapes, expanded, limit),
        "SUMIF" | "SUMIFS" | "COUNTIF" | "COUNTIFS" | "AVERAGEIF" | "AVERAGEIFS" => {
            conditional(name, vals, shapes, expanded, limit)
        }
        "AND" | "OR" | "NOT" => logic(name, vals, flat),
        "ABS" | "INT" | "SQRT" | "MOD" | "POWER" | "ROUND" | "ROUNDUP" | "ROUNDDOWN" | "TRUNC"
        | "SIGN" | "EXP" | "LN" | "LOG" | "LOG10" => numeric(name, vals),
        "LEN" | "TRIM" | "UPPER" | "LOWER" | "VALUE" | "LEFT" | "RIGHT" | "MID" | "CONCATENATE"
        | "SUBSTITUTE" | "REPLACE" | "TEXT" | "CONCAT" | "TEXTJOIN" | "FIND" | "SEARCH"
        | "EXACT" => text(name, vals, expanded, limit),
        "ISBLANK" | "ISNUMBER" | "ISTEXT" | "ISERROR" | "ISNA" => info(name, vals),
        "ROWS" | "COLUMNS" | "INDEX" | "MATCH" | "VLOOKUP" | "HLOOKUP" => {
            lookup(name, vals, shapes, expanded, from_ref, limit)
        }
        "DATE" | "YEAR" | "MONTH" | "DAY" | "TIME" | "HOUR" | "MINUTE" | "SECOND" | "WEEKDAY"
        | "TODAY" | "NOW" => date(name, vals),
        "TRUE" | "FALSE" | "NA" | "PI" => constant(name),
        _ => Ok(Value::err("#UNIMPLEMENT!")),
    }
}

/// 展開するセル数を予算に加える（上限超過は評価制限エラー）。
fn charge(expanded: &mut u64, cells: u64, limit: u64) -> Result<(), String> {
    *expanded = expanded.saturating_add(cells);
    if *expanded > limit {
        Err(LIMIT_ERROR.to_string())
    } else {
        Ok(())
    }
}

/// 非有限の数値は `#NUM!` にする。
fn finite_number(x: f64) -> Result<Value, String> {
    if x.is_finite() {
        Ok(Value::Number(x))
    } else {
        Ok(Value::err("#NUM!"))
    }
}

fn first_arg(vals: &[Value]) -> Value {
    // 範囲をそのまま複製せず、スカラー（左上）だけを取り出す。
    vals.first()
        .map(|v| v.scalar().clone())
        .unwrap_or(Value::Empty)
}

/// 集計用に数値だけを集める（範囲内の文字列・論理値は無視、直接引数は変換、エラーは伝播）。
fn collect_numbers(flat: &[ArgValue]) -> Result<Vec<f64>, String> {
    let mut nums: Vec<f64> = Vec::new();
    for arg in flat {
        match &arg.value {
            Value::Error(e) => return Err(e.clone()),
            Value::Number(n) => nums.push(*n),
            Value::Empty => {}
            Value::Text(t) => {
                if !arg.from_range {
                    let t = t.trim();
                    if !t.is_empty() {
                        let n: f64 = t.parse().map_err(|_| "#VALUE!".to_string())?;
                        if !n.is_finite() {
                            return Err("#VALUE!".to_string());
                        }
                        nums.push(n);
                    }
                }
            }
            Value::Bool(_) => {
                if !arg.from_range {
                    nums.push(arg.value.to_number()?);
                }
            }
            Value::Range(_) => {}
        }
    }
    Ok(nums)
}

/// `SUM` / `AVERAGE` / `MIN` / `MAX` / `COUNT` / `COUNTA` / `PRODUCT`
///
/// 範囲内の文字列・論理値は無視し、直接の引数は数値に変換する。
/// `SUM` / `AVERAGE` / `MIN` / `MAX` は範囲内のエラーを伝播するが、
/// `COUNT` / `COUNTA` は数えるだけでエラーにしない。
fn aggregate(name: &str, flat: &[ArgValue]) -> Result<Value, String> {
    if name == "COUNTA" {
        let n = flat
            .iter()
            .filter(|a| !matches!(a.value, Value::Empty))
            .count();
        return Ok(Value::Number(n as f64));
    }
    if name == "COUNT" {
        let n = flat
            .iter()
            .filter(|a| match &a.value {
                Value::Number(_) => true,
                Value::Bool(_) => !a.from_range,
                Value::Text(t) => {
                    !a.from_range && !t.trim().is_empty() && t.trim().parse::<f64>().is_ok()
                }
                _ => false,
            })
            .count();
        return Ok(Value::Number(n as f64));
    }

    let nums = collect_numbers(flat)?;
    if name == "PRODUCT" {
        if nums.is_empty() {
            return Ok(Value::Number(0.0));
        }
        let mut p = 1.0f64;
        for n in &nums {
            p *= *n;
        }
        return finite_number(p);
    }
    let sum: f64 = nums.iter().sum();
    if matches!(name, "SUM" | "AVERAGE") && !sum.is_finite() {
        return Ok(Value::err("#NUM!"));
    }
    if matches!(name, "MIN" | "MAX") && nums.iter().any(|n| !n.is_finite()) {
        return Ok(Value::err("#NUM!"));
    }
    Ok(match name {
        "SUM" => Value::Number(sum),
        "AVERAGE" => {
            if nums.is_empty() {
                Value::err("#DIV/0!")
            } else {
                Value::Number(nums.iter().sum::<f64>() / nums.len() as f64)
            }
        }
        "MIN" => Value::Number(if nums.is_empty() {
            0.0
        } else {
            nums.iter().cloned().fold(f64::INFINITY, f64::min)
        }),
        "MAX" => Value::Number(if nums.is_empty() {
            0.0
        } else {
            nums.iter().cloned().fold(f64::NEG_INFINITY, f64::max)
        }),
        _ => return Ok(Value::err("#VALUE!")),
    })
}

/// `AND` / `OR` / `NOT`
///
/// 範囲内の文字列と空セルは無視し、直接の引数は `TRUE` / `FALSE` や数値に変換する。
fn logic(name: &str, vals: &[Value], flat: &[ArgValue]) -> Result<Value, String> {
    if name == "NOT" {
        return Ok(Value::Bool(!first_arg(vals).to_bool()?));
    }
    let mut any = false;
    let mut acc = name == "AND";
    for arg in flat {
        match &arg.value {
            Value::Error(e) => return Err(e.clone()),
            Value::Empty => continue,
            Value::Text(_) if arg.from_range => continue,
            Value::Range(_) => continue,
            _ => {
                any = true;
                let b = arg.value.to_bool()?;
                acc = if name == "AND" { acc && b } else { acc || b };
            }
        }
    }
    if !any {
        return Ok(Value::err("#VALUE!"));
    }
    Ok(Value::Bool(acc))
}

/// `MEDIAN` / `STDEV` / `STDEV.S` / `STDEV.P` / `VAR` / `VAR.S` / `VAR.P`
fn stats(name: &str, flat: &[ArgValue]) -> Result<Value, String> {
    let nums = collect_numbers(flat)?;
    match name {
        "MEDIAN" => {
            if nums.is_empty() {
                return Ok(Value::err("#NUM!"));
            }
            let mut sorted = nums.clone();
            sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let mid = sorted.len() / 2;
            let m = if sorted.len() % 2 == 1 {
                sorted[mid]
            } else {
                (sorted[mid - 1] + sorted[mid]) / 2.0
            };
            finite_number(m)
        }
        _ => {
            let population = matches!(name, "STDEV.P" | "VAR.P");
            let want_stdev = matches!(name, "STDEV" | "STDEV.S" | "STDEV.P");
            if (population && nums.is_empty()) || (!population && nums.len() < 2) {
                return Ok(Value::err("#DIV/0!"));
            }
            let n = nums.len() as f64;
            let denom = if population { n } else { n - 1.0 };
            // 通常は素直に計算し、桁あふれするときだけ最大絶対値で正規化する。
            let mean = nums.iter().sum::<f64>() / n;
            let ss: f64 = nums.iter().map(|x| (x - mean) * (x - mean)).sum();
            let (var, stdev) = if mean.is_finite() && ss.is_finite() {
                let v = ss / denom;
                (v, v.sqrt())
            } else {
                let scale = nums.iter().map(|x| x.abs()).fold(0.0f64, f64::max);
                let scaled: Vec<f64> = nums.iter().map(|x| x / scale).collect();
                let mean = scaled.iter().sum::<f64>() / n;
                let ss: f64 = scaled.iter().map(|x| (x - mean) * (x - mean)).sum();
                let v = ss / denom;
                (v * scale * scale, v.sqrt() * scale)
            };
            let result = if want_stdev { stdev } else { var };
            finite_number(result)
        }
    }
}

/// 範囲をそのまま使う統計関数（`SUMPRODUCT` / `COUNTBLANK`）。
fn stats_ranges(
    name: &str,
    vals: &[Value],
    shapes: &[Option<(u64, u64)>],
    expanded: &mut u64,
    limit: u64,
) -> Result<Value, String> {
    if name == "COUNTBLANK" {
        if vals.is_empty() {
            return Ok(Value::err("#VALUE!"));
        }
        charge(expanded, range_cell_count(&vals[0]), limit)?;
        let cells = flatten_cells(&vals[0]);
        let n = cells
            .iter()
            .filter(|v| match v.scalar() {
                Value::Empty => true,
                Value::Text(t) => t.is_empty(),
                _ => false,
            })
            .count();
        return Ok(Value::Number(n as f64));
    }
    // SUMPRODUCT: 同じ形状の配列の要素ごとの積を合計する
    if vals.is_empty() {
        return Ok(Value::err("#VALUE!"));
    }
    // 形状は参照なら論理寸法、それ以外は実体の形状（行ごとの幅も含む）で検証する。
    let dims = |i: usize| -> (u64, u64) {
        match shapes.get(i).copied().flatten() {
            Some(s) => s,
            None => {
                let (r, c) = range_shape(&vals[i]);
                (r as u64, c as u64)
            }
        }
    };
    let first = dims(0);
    if (1..vals.len()).any(|i| dims(i) != first) {
        return Ok(Value::err("#VALUE!"));
    }
    let non_ref: Vec<usize> = (0..vals.len())
        .filter(|&i| shapes.get(i).copied().flatten().is_none())
        .collect();
    if non_ref.len() > 1
        && non_ref
            .iter()
            .any(|&i| !shapes_equal(&vals[i], &vals[non_ref[0]]))
    {
        return Ok(Value::err("#VALUE!"));
    }
    let total: u64 = vals.iter().map(range_cell_count).sum();
    charge(expanded, total, limit)?;
    // 座標で照合する（実体の幅が違っても同じ座標同士を掛ける）。
    let grids: Vec<Grid> = vals.iter().map(Grid).collect();
    let scan_rows = grids.iter().map(|g| g.rows()).max().unwrap_or(0) as u64;
    let scan_cols = grids.iter().map(|g| g.width()).max().unwrap_or(0) as u64;
    let scan_rows = scan_rows.min(first.0) as usize;
    let scan_cols = scan_cols.min(first.1) as usize;
    let blank = Value::Empty;
    let mut sum = 0.0f64;
    for r in 0..scan_rows {
        for c in 0..scan_cols {
            charge(expanded, 1, limit)?;
            let mut prod = 1.0f64;
            for g in &grids {
                match g.get(r, c).unwrap_or(&blank).scalar() {
                    Value::Error(e) => return Ok(Value::err(e)),
                    Value::Number(x) => prod *= x,
                    // 非数値は 0 として扱う（Excel と同じ）
                    _ => {
                        prod = 0.0;
                    }
                }
            }
            sum += prod;
        }
    }
    finite_number(sum)
}

/// 範囲の (行数, 最大行幅)。
fn range_shape(v: &Value) -> (usize, usize) {
    match v {
        Value::Range(rows) => range_rows_cols(rows),
        _ => (1, 1),
    }
}

/// 2 つの値の形状が完全に一致するか（不揃いな範囲は行ごとの幅も比較する）。
fn shapes_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Range(ra), Value::Range(rb)) => {
            ra.len() == rb.len() && ra.iter().zip(rb).all(|(x, y)| x.len() == y.len())
        }
        (Value::Range(ra), _) => ra.len() == 1 && ra.first().map(|r| r.len()) == Some(1),
        (_, Value::Range(rb)) => rb.len() == 1 && rb.first().map(|r| r.len()) == Some(1),
        _ => true,
    }
}

/// 範囲のセル数。
fn range_cell_count(v: &Value) -> u64 {
    match v {
        Value::Range(rows) => rows.iter().map(|r| r.len() as u64).sum(),
        _ => 1,
    }
}

fn flatten_cells(v: &Value) -> Vec<&Value> {
    match v {
        Value::Range(rows) => rows.iter().flat_map(|r| r.iter()).collect(),
        other => vec![other],
    }
}

/// 条件式（`">5"` など）を演算子と残りに分ける。
fn split_criteria_op(s: &str) -> (&str, &str) {
    for op in [">=", "<=", "<>", ">", "<", "="] {
        if let Some(rest) = s.strip_prefix(op) {
            return (op, rest);
        }
    }
    ("=", s)
}

/// 事前に解析した条件式（`=*o*` のワイルドカードは演算子を除いた `rest` で作る）。
struct Criterion<'a> {
    value: &'a Value,
    op: &'a str,
    rest: &'a str,
    num: Option<f64>,
    wildcard: Option<Wildcard>,
}

/// テスト用: 実際にコンパイルした条件の数（テストごとに独立させるためスレッドローカル）。
#[cfg(test)]
thread_local! {
    static COMPILED_CRITERIA: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl<'a> Criterion<'a> {
    /// 条件を解析・コンパイルする。文字列長に基づく上界を**解析前に**課金する。
    fn new(crit: &'a Value, expanded: &mut u64, limit: u64) -> Result<Criterion<'a>, String> {
        let len = match crit.scalar() {
            Value::Text(t) => t.len() as u64,
            _ => 0,
        };
        charge(expanded, len.saturating_mul(2).saturating_add(2), limit)?;
        #[cfg(test)]
        COMPILED_CRITERIA.with(|c| c.set(c.get() + 1));
        Ok(Self::new_unchecked(crit))
    }

    fn new_unchecked(crit: &'a Value) -> Criterion<'a> {
        let (op, rest) = match crit.scalar() {
            Value::Text(s) => split_criteria_op(s),
            _ => ("", ""),
        };
        let num = rest.parse::<f64>().ok().filter(|n| n.is_finite());
        let wildcard = if matches!(op, "=" | "<>")
            && !rest.is_empty()
            && num.is_none()
            && has_wildcard(rest)
        {
            Some(Wildcard::compile(rest))
        } else {
            None
        };
        Criterion {
            value: crit,
            op,
            rest,
            num,
            wildcard,
        }
    }

    /// この条件でセルを照合するときのステップ数（文字列比較・数値変換の長さを含む）。
    fn steps(&self, cell: &Value) -> u64 {
        let text_cost = match cell.scalar() {
            Value::Text(t) => t.len() as u64 + self.rest.len() as u64 + 1,
            _ => 1,
        };
        match (&self.wildcard, cell.scalar()) {
            (Some(w), Value::Text(t)) => w.steps(t).max(text_cost),
            _ => text_cost,
        }
    }

    /// `SUMIF` 系の条件一致判定（大文字小文字を区別しない、ワイルドカード対応）。
    fn matches(&self, cell: &Value) -> bool {
        let cell = cell.scalar();
        match self.value.scalar() {
            Value::Number(n) => match cell {
                Value::Number(x) => x == n,
                Value::Text(t) => t.trim().parse::<f64>().map(|x| x == *n).unwrap_or(false),
                _ => false,
            },
            Value::Bool(b) => matches!(cell, Value::Bool(x) if x == b),
            // 条件に空セル参照を渡した場合は 0 として扱う（`""` の空白一致とは別）。
            Value::Empty => match cell {
                Value::Number(x) => *x == 0.0,
                Value::Text(t) => t.trim().parse::<f64>().map(|x| x == 0.0).unwrap_or(false),
                _ => false,
            },
            Value::Error(_) | Value::Range(_) => false,
            Value::Text(_) => {
                let op = self.op;
                let rest = self.rest;
                let matched = if op == "=" || op == "<>" {
                    if rest.is_empty() {
                        matches!(cell, Value::Empty)
                            || matches!(cell, Value::Text(t) if t.is_empty())
                    } else if let Some(n) = self.num {
                        match cell {
                            Value::Number(x) => *x == n,
                            Value::Text(t) => {
                                t.trim().parse::<f64>().map(|x| x == n).unwrap_or(false)
                            }
                            _ => false,
                        }
                    } else if let Some(w) = &self.wildcard {
                        matches!(cell, Value::Text(t) if w.matches(t))
                    } else {
                        match cell {
                            Value::Text(t) => eq_fold(t, rest),
                            Value::Bool(b) => eq_fold(if *b { "TRUE" } else { "FALSE" }, rest),
                            _ => false,
                        }
                    }
                } else {
                    let ord = if let Some(n) = self.num {
                        match cell {
                            Value::Number(x) => x.partial_cmp(&n),
                            Value::Text(t) => {
                                t.trim().parse::<f64>().ok().and_then(|x| x.partial_cmp(&n))
                            }
                            _ => None,
                        }
                    } else {
                        match cell {
                            Value::Text(t) => Some(cmp_fold(t, rest)),
                            _ => None,
                        }
                    };
                    match (op, ord) {
                        (">", Some(o)) => o == std::cmp::Ordering::Greater,
                        (">=", Some(o)) => o != std::cmp::Ordering::Less,
                        ("<", Some(o)) => o == std::cmp::Ordering::Less,
                        ("<=", Some(o)) => o != std::cmp::Ordering::Greater,
                        _ => false,
                    }
                };
                if op == "<>" {
                    !matched
                } else {
                    matched
                }
            }
        }
    }
}

/// 大文字小文字を無視した文字列比較（`fold_char` を共通に使う）。
fn cmp_fold(a: &str, b: &str) -> std::cmp::Ordering {
    a.chars().map(fold_char).cmp(b.chars().map(fold_char))
}

/// 条件集計で使う範囲の座標ビュー（範囲外は `None` = 空白）。
struct Grid<'a>(&'a Value);

impl<'a> Grid<'a> {
    fn rows(&self) -> usize {
        match self.0 {
            Value::Range(rows) => rows.len(),
            _ => 1,
        }
    }

    fn width(&self) -> usize {
        match self.0 {
            Value::Range(rows) => rows.iter().map(|r| r.len()).max().unwrap_or(0),
            _ => 1,
        }
    }

    fn get(&self, r: usize, c: usize) -> Option<&'a Value> {
        match self.0 {
            Value::Range(rows) => rows.get(r).and_then(|row| row.get(c)),
            other => {
                if r == 0 && c == 0 {
                    Some(other)
                } else {
                    None
                }
            }
        }
    }
}

/// `SUMIF` / `SUMIFS` / `COUNTIF` / `COUNTIFS` / `AVERAGEIF` / `AVERAGEIFS`
fn conditional(
    name: &str,
    vals: &[Value],
    shapes: &[Option<(u64, u64)>],
    expanded: &mut u64,
    limit: u64,
) -> Result<Value, String> {
    let (target_idx, pairs): (Option<usize>, Vec<(usize, usize)>) = match name {
        "COUNTIF" => {
            if vals.len() < 2 {
                return Ok(Value::err("#VALUE!"));
            }
            (None, vec![(0, 1)])
        }
        "SUMIF" | "AVERAGEIF" => {
            if vals.len() < 2 {
                return Ok(Value::err("#VALUE!"));
            }
            let sum_idx = if vals.len() > 2 { 2 } else { 0 };
            (Some(sum_idx), vec![(0, 1)])
        }
        "COUNTIFS" => {
            if vals.len() < 2 || !vals.len().is_multiple_of(2) {
                return Ok(Value::err("#VALUE!"));
            }
            (
                None,
                (0..vals.len() / 2).map(|k| (2 * k, 2 * k + 1)).collect(),
            )
        }
        _ => {
            if vals.len() < 3 || !(vals.len() - 1).is_multiple_of(2) {
                return Ok(Value::err("#VALUE!"));
            }
            (
                Some(0),
                (0..(vals.len() - 1) / 2)
                    .map(|k| (1 + 2 * k, 2 + 2 * k))
                    .collect(),
            )
        }
    };
    // 条件そのもののエラーは照合前に伝播する。
    for &(_, ci) in &pairs {
        if let Some(code) = vals[ci].scalar_error() {
            return Ok(Value::err(&code));
        }
    }
    // 形状は論理的な寸法（全列・全行参照はシート全体）で検証する。
    let logical = |idx: usize| -> (u64, u64) {
        match shapes.get(idx).copied().flatten() {
            Some(s) => s,
            None => {
                let (r, c) = range_shape(&vals[idx]);
                (r as u64, c as u64)
            }
        }
    };
    let first = logical(pairs[0].0);
    if pairs.iter().any(|&(ri, _)| logical(ri) != first) {
        return Ok(Value::err("#VALUE!"));
    }
    if let Some(t) = target_idx {
        if logical(t) != first {
            return Ok(Value::err("#VALUE!"));
        }
    }
    let logical_cells = first.0.saturating_mul(first.1);
    // 平坦化用の配列を確保する前に課金する。
    let total: u64 = pairs
        .iter()
        .map(|&(ri, _)| range_cell_count(&vals[ri]))
        .sum::<u64>()
        + target_idx.map(|t| range_cell_count(&vals[t])).unwrap_or(0);
    charge(expanded, total, limit)?;
    // 各範囲を座標で参照する（実体の幅が違っても同じ座標同士を照合する）。
    let grids: Vec<Grid> = pairs.iter().map(|&(ri, _)| Grid(&vals[ri])).collect();
    let target_grid = target_idx.map(|t| Grid(&vals[t]));
    let scan_rows = grids
        .iter()
        .map(|g| g.rows())
        .chain(target_grid.iter().map(|g| g.rows()))
        .max()
        .unwrap_or(0);
    let scan_cols = grids
        .iter()
        .map(|g| g.width())
        .chain(target_grid.iter().map(|g| g.width()))
        .max()
        .unwrap_or(0);
    // 走査範囲は論理形状の内側に収まる（u64 で比べてから usize にする）。
    let scan_rows = (scan_rows as u64).min(first.0) as usize;
    let scan_cols = (scan_cols as u64).min(first.1) as usize;
    let scan_cells = scan_rows as u64 * scan_cols as u64;
    // 条件は一度だけ解析する（ワイルドカードは演算子を除いた部分で作る）。
    // 条件は 1 本ずつ、解析・コンパイルの前に文字列長で課金しながら作る。
    let mut criteria: Vec<Criterion> = Vec::with_capacity(pairs.len());
    for &(_, ci) in &pairs {
        criteria.push(Criterion::new(&vals[ci], expanded, limit)?);
    }
    let blank = Value::Empty;
    // 空白セルの照合結果は条件ごとに 1 回だけ求める。
    let blank_ok: Vec<bool> = criteria.iter().map(|c| c.matches(&blank)).collect();
    let all_blank_match = blank_ok.iter().all(|&b| b);
    let mut count = 0usize;
    let mut sum = 0.0f64;
    let mut nums = 0usize;
    if all_blank_match && logical_cells > scan_cells {
        // 走査範囲の外はすべて空白なので、まとめて数える。
        let rest = logical_cells - scan_cells;
        charge(expanded, rest, limit)?;
        if matches!(name, "COUNTIF" | "COUNTIFS") {
            count += rest as usize;
        }
    }
    for r in 0..scan_rows {
        for c in 0..scan_cols {
            let mut ok = true;
            for (k, crit) in criteria.iter().enumerate() {
                let cell = grids[k].get(r, c);
                // 照合 1 回のコスト（文字列比較・数値変換を含む）を予算に計上する。
                let steps = match cell {
                    Some(c) => crit.steps(c),
                    None => 1,
                };
                charge(expanded, steps, limit)?;
                // 実体範囲の外は空白（照合結果は再利用する）。
                let matched = match cell {
                    Some(c) => crit.matches(c),
                    None => blank_ok[k],
                };
                if !matched {
                    ok = false;
                    break;
                }
            }
            if !ok {
                continue;
            }
            match &target_grid {
                None => count += 1,
                Some(t) => match t.get(r, c).unwrap_or(&blank).scalar() {
                    Value::Error(e) => return Ok(Value::err(e)),
                    Value::Number(x) => {
                        sum += x;
                        nums += 1;
                    }
                    _ => {}
                },
            }
        }
    }
    Ok(match name {
        "COUNTIF" | "COUNTIFS" => Value::Number(count as f64),
        "SUMIF" | "SUMIFS" => finite_number(sum)?,
        _ => {
            if nums == 0 {
                Value::err("#DIV/0!")
            } else {
                finite_number(sum / nums as f64)?
            }
        }
    })
}

/// `ABS` / `INT` / `SQRT` / `MOD` / `POWER` / `ROUND` / `ROUNDUP` / `ROUNDDOWN`
fn numeric(name: &str, vals: &[Value]) -> Result<Value, String> {
    match name {
        "ABS" => finite_number(first_arg(vals).to_number()?.abs()),
        "INT" => finite_number(first_arg(vals).to_number()?.floor()),
        "SQRT" => {
            let x = first_arg(vals).to_number()?;
            if x < 0.0 {
                Ok(Value::err("#NUM!"))
            } else {
                finite_number(x.sqrt())
            }
        }
        "MOD" | "POWER" => {
            if vals.len() < 2 {
                return Ok(Value::err("#VALUE!"));
            }
            let a = vals[0].to_number()?;
            let b = vals[1].to_number()?;
            if name == "POWER" {
                let r = a.powf(b);
                if r.is_finite() {
                    Ok(Value::Number(r))
                } else {
                    Ok(Value::err("#NUM!"))
                }
            } else if b == 0.0 {
                Ok(Value::err("#DIV/0!"))
            } else {
                let r = a - b * (a / b).floor();
                if r.is_finite() {
                    Ok(Value::Number(r))
                } else {
                    Ok(Value::err("#NUM!"))
                }
            }
        }
        "TRUNC" => {
            let x = first_arg(vals).to_number()?;
            let d = if vals.len() >= 2 {
                vals[1].to_number()? as i32
            } else {
                0
            };
            let f = 10f64.powi(d);
            let t = (x.abs() * f).floor() / f * x.signum();
            finite_number(t)
        }
        "SIGN" => {
            let x = first_arg(vals).to_number()?;
            Ok(Value::Number(if x > 0.0 {
                1.0
            } else if x < 0.0 {
                -1.0
            } else {
                0.0
            }))
        }
        "EXP" => {
            let x = first_arg(vals).to_number()?;
            finite_number(x.exp())
        }
        "LN" | "LOG10" => {
            let x = first_arg(vals).to_number()?;
            if x <= 0.0 {
                return Ok(Value::err("#NUM!"));
            }
            finite_number(if name == "LN" { x.ln() } else { x.log10() })
        }
        "LOG" => {
            let x = first_arg(vals).to_number()?;
            let base = if vals.len() >= 2 {
                vals[1].to_number()?
            } else {
                10.0
            };
            if x <= 0.0 || base <= 0.0 {
                return Ok(Value::err("#NUM!"));
            }
            if base == 1.0 {
                return Ok(Value::err("#DIV/0!"));
            }
            finite_number(x.ln() / base.ln())
        }
        _ => {
            if vals.len() < 2 {
                return Ok(Value::err("#VALUE!"));
            }
            let x = vals[0].to_number()?;
            let d = vals[1].to_number()? as i32;
            let f = 10f64.powi(d);
            let s = x * f;
            let r = if name == "ROUND" {
                s.round()
            } else if name == "ROUNDUP" {
                if s >= 0.0 {
                    s.ceil()
                } else {
                    s.floor()
                }
            } else if s >= 0.0 {
                s.floor()
            } else {
                s.ceil()
            };
            let result = r / f;
            if result.is_finite() {
                Ok(Value::Number(result))
            } else {
                Ok(Value::err("#NUM!"))
            }
        }
    }
}

/// 書式文字列をセクション（正;負;ゼロ;文字）に分割する。引用符内の `;` は無視。
fn split_format_sections(fmt: &str) -> Vec<String> {
    let chars: Vec<char> = fmt.chars().collect();
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '"' => {
                in_quote = !in_quote;
                cur.push(c);
                i += 1;
            }
            '\\' => {
                cur.push(c);
                if i + 1 < chars.len() {
                    cur.push(chars[i + 1]);
                    i += 2;
                } else {
                    i += 1;
                }
            }
            ';' if !in_quote => {
                out.push(cur);
                cur = String::new();
                i += 1;
            }
            _ => {
                cur.push(c);
                i += 1;
            }
        }
    }
    out.push(cur);
    out
}

/// 書式から引用符とエスケープを外す（リテラル部分の取り出し）。
fn unquote(fmt: &str) -> String {
    let chars: Vec<char> = fmt.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        match chars[i] {
            '"' => {
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    out.push(chars[i]);
                    i += 1;
                }
                i += 1;
            }
            '\\' => {
                i += 1;
                if i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// 書式が日付・時刻形式か（引用符内と `[...]` は除外して判定）。
///
/// 日付文字（y/m/d/h/s）を含み、数値プレースホルダ（0/#/?）を含まないものを
/// 日付・時刻として扱う（`mm` 単独も月、`#,##0` は数値）。
fn is_date_format(fmt: &str) -> bool {
    let chars: Vec<char> = fmt.chars().collect();
    let mut in_quote = false;
    let mut has_date_letter = false;
    let mut has_placeholder = false;
    let mut after_s = false;
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '"' => {
                in_quote = !in_quote;
                i += 1;
            }
            '\\' => i += 2,
            '[' if !in_quote => {
                after_s = false;
                i += 1;
                while i < chars.len() && chars[i] != ']' {
                    i += 1;
                }
                i += 1;
            }
            // 秒トークン直後の `.0…` は小数秒として日付・時刻書式の一部。
            '.' if !in_quote && after_s => {
                i += 1;
                while i < chars.len() && chars[i] == '0' {
                    i += 1;
                }
                after_s = false;
            }
            _ if !in_quote => {
                let l = c.to_ascii_lowercase();
                if matches!(l, 'y' | 'm' | 'd' | 'h' | 's') {
                    has_date_letter = true;
                    after_s = l == 's';
                } else {
                    after_s = false;
                }
                if matches!(c, '0' | '#' | '?') {
                    has_placeholder = true;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    has_date_letter && !has_placeholder
}

/// 小数秒（`ss.000`）として扱う最大桁数。
const MAX_FRAC_DIGITS: usize = 9;

/// 日付・時刻の書式（yyyy/mm/dd, h:mm, mm/dd など）を適用する。
fn format_date(serial: f64, fmt: &str) -> Option<String> {
    let chars: Vec<char> = fmt.chars().collect();
    // 小数秒の桁数（`ss.000` の 0 の数）を求める。
    let mut frac_digits = 0usize;
    {
        let mut i = 0usize;
        let mut in_quote = false;
        while i < chars.len() {
            let c = chars[i];
            match c {
                '"' => {
                    in_quote = !in_quote;
                    i += 1;
                }
                '\\' => i += 2,
                _ if !in_quote && matches!(c, 's' | 'S') => {
                    while i < chars.len() && matches!(chars[i], 's' | 'S') {
                        i += 1;
                    }
                    if i < chars.len() && chars[i] == '.' {
                        let mut k = 0usize;
                        while i + 1 + k < chars.len() && chars[i + 1 + k] == '0' {
                            k += 1;
                        }
                        // 桁数は 9 までに制限する（i64 の桁あふれ防止）。
                        frac_digits = frac_digits.max(k.min(MAX_FRAC_DIGITS));
                    }
                }
                _ => i += 1,
            }
        }
    }
    let scale_i = 10i64.pow(frac_digits as u32);
    let per_day = 86400i64.saturating_mul(scale_i);
    let mut day = serial.floor() as i64;
    let mut units = ((serial - serial.floor()) * 86400.0 * scale_i as f64).round() as i64;
    // 秒の丸めで翌日へ繰り上がった結果が Excel の上限を超えたら無効。
    if units >= per_day {
        units -= per_day;
        day += 1;
    }
    day = day.max(0);
    if day > 2_958_465 {
        return None;
    }
    let secs = units / scale_i;
    let frac = units % scale_i;
    let (y, mo, d) = serial_to_ymd(day);
    let hh = secs / 3600;
    let mi = (secs / 60) % 60;
    let ss = secs % 60;
    let mut out = String::new();
    let mut i = 0usize;
    let mut after_hour = false;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '"' => {
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    out.push(chars[i]);
                    i += 1;
                }
                i += 1;
            }
            '\\' => {
                i += 1;
                if i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                }
            }
            'y' | 'Y' => {
                let mut n = 0;
                while i < chars.len() && matches!(chars[i], 'y' | 'Y') {
                    n += 1;
                    i += 1;
                }
                if n <= 2 {
                    out.push_str(&format!("{:02}", y.rem_euclid(100)));
                } else {
                    out.push_str(&format!("{:04}", y));
                }
                after_hour = false;
            }
            'm' | 'M' => {
                let mut n = 0;
                while i < chars.len() && matches!(chars[i], 'm' | 'M') {
                    n += 1;
                    i += 1;
                }
                // 直後が ':' など区切りを挟んで 's' なら分（"mm:ss" など）。
                let mut j = i;
                while j < chars.len() && (chars[j] == ':' || chars[j] == ' ') {
                    j += 1;
                }
                let next_is_s = j < chars.len() && matches!(chars[j], 's' | 'S');
                let minute = after_hour || next_is_s;
                let v = if minute { mi } else { mo };
                if n >= 2 {
                    out.push_str(&format!("{:02}", v));
                } else {
                    out.push_str(&v.to_string());
                }
                after_hour = false;
            }
            'd' | 'D' => {
                let mut n = 0;
                while i < chars.len() && matches!(chars[i], 'd' | 'D') {
                    n += 1;
                    i += 1;
                }
                if n >= 2 {
                    out.push_str(&format!("{:02}", d));
                } else {
                    out.push_str(&d.to_string());
                }
                after_hour = false;
            }
            'h' | 'H' => {
                let mut n = 0;
                while i < chars.len() && matches!(chars[i], 'h' | 'H') {
                    n += 1;
                    i += 1;
                }
                if n >= 2 {
                    out.push_str(&format!("{:02}", hh));
                } else {
                    out.push_str(&hh.to_string());
                }
                after_hour = true;
            }
            's' | 'S' => {
                let mut n = 0;
                while i < chars.len() && matches!(chars[i], 's' | 'S') {
                    n += 1;
                    i += 1;
                }
                if n >= 2 {
                    out.push_str(&format!("{:02}", ss));
                } else {
                    out.push_str(&ss.to_string());
                }
                // `ss.000` の小数秒
                if i < chars.len() && chars[i] == '.' {
                    let mut k = 0usize;
                    while i + 1 + k < chars.len() && chars[i + 1 + k] == '0' {
                        k += 1;
                    }
                    if k > 0 {
                        // 有効桁は frac_digits まで（残りは 0 を並べる）。
                        let kc = k.min(frac_digits);
                        let fk = frac / 10i64.pow((frac_digits - kc) as u32);
                        out.push('.');
                        out.push_str(&format!("{:0width$}", fk, width = kc));
                        for _ in 0..(k - kc) {
                            out.push('0');
                        }
                        i += 1 + k;
                    }
                }
                after_hour = false;
            }
            _ => {
                out.push(c);
                i += 1;
                // ':' や '/' などの区切りでは「h の直後」状態を保つ（h:mm を分として扱う）。
                if c.is_alphabetic() {
                    after_hour = false;
                }
            }
        }
    }
    Some(out)
}

/// 非負の値を固定小数の十進文字列にし、指定の小数桁で四捨五入（0.5 切り上げ）する。
///
/// Excel と同じく 15 桁の有効数字に直してから、指定の小数桁で 1 回だけ丸める。
fn format_fixed_half_up(v: f64, decimals: usize) -> String {
    if !v.is_finite() {
        return format!("{:.*}", decimals, v);
    }
    if v == 0.0 {
        return if decimals == 0 {
            "0".to_string()
        } else {
            format!("0.{}", "0".repeat(decimals))
        };
    }
    let sci = format!("{:.*e}", 14, v);
    let (mant, exp_str) = match sci.split_once('e') {
        Some(p) => p,
        None => (sci.as_str(), "0"),
    };
    let exp: i64 = exp_str.parse().unwrap_or(0);
    let digits: Vec<u8> = mant.bytes().filter(|b| b.is_ascii_digit()).collect();
    let digit_at = |i: i64| -> u8 {
        if i >= 0 && (i as usize) < digits.len() {
            digits[i as usize]
        } else {
            b'0'
        }
    };
    // 整数部（指数が負なら "0"）
    let mut int_part: Vec<u8> = Vec::new();
    if exp >= 0 {
        for p in (0..=exp).rev() {
            int_part.push(digit_at(exp - p));
        }
    } else {
        int_part.push(b'0');
    }
    // 小数部（丸め判定用に 1 桁多く取り、その 1 桁だけを見て切り上げる）
    let mut frac_part: Vec<u8> = (1..=decimals as i64 + 1)
        .map(|d| digit_at(exp + d))
        .collect();
    let round_up = frac_part.pop().map(|d| d >= b'5').unwrap_or(false);
    if round_up {
        let mut i = frac_part.len();
        let mut carry = true;
        while carry && i > 0 {
            i -= 1;
            if frac_part[i] == b'9' {
                frac_part[i] = b'0';
            } else {
                frac_part[i] += 1;
                carry = false;
            }
        }
        if carry {
            let mut j = int_part.len();
            while carry && j > 0 {
                j -= 1;
                if int_part[j] == b'9' {
                    int_part[j] = b'0';
                } else {
                    int_part[j] += 1;
                    carry = false;
                }
            }
            if carry {
                int_part.insert(0, b'1');
            }
        }
    }
    let int_str = String::from_utf8(int_part).unwrap_or_default();
    if decimals == 0 {
        int_str
    } else {
        format!(
            "{}.{}",
            int_str,
            String::from_utf8(frac_part).unwrap_or_default()
        )
    }
}

fn group_thousands(int_part: &str) -> String {
    let mut out = String::new();
    let len = int_part.len();
    for (i, c) in int_part.chars().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// 数値の書式（`0`, `0.00`, `#,##0`, `0%`, `$#,##0.00` など）を適用する。
fn format_number(value: f64, fmt: &str) -> String {
    if fmt.trim().eq_ignore_ascii_case("general") {
        return Value::Number(value).to_text();
    }
    let chars: Vec<char> = fmt.chars().collect();
    let mut in_quote = false;
    let mut first: Option<usize> = None;
    let mut last: Option<usize> = None;
    let mut percent = false;
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '"' => {
                in_quote = !in_quote;
                i += 1;
            }
            '\\' => i += 2,
            '0' | '#' | '?' if !in_quote => {
                if first.is_none() {
                    first = Some(i);
                }
                last = Some(i);
                i += 1;
            }
            // 先頭の小数点（".00"）は書式の一部として扱う（前置リテラルにしない）。
            '.' if !in_quote
                && first.is_none()
                && matches!(chars.get(i + 1), Some('0' | '#' | '?')) =>
            {
                first = Some(i);
                last = Some(i);
                i += 1;
            }
            '%' if !in_quote => {
                percent = true;
                i += 1;
            }
            _ => i += 1,
        }
    }
    let (Some(first), Some(last)) = (first, last) else {
        return unquote(fmt);
    };
    let pattern: Vec<char> = chars[first..=last].to_vec();
    let v = value.abs();
    // パーセントは浮動小数点の乗算ではなく、書式化した十進の桁移動で扱う
    // （巨大な値でも `inf` にしない）。
    let percent_shift = if percent { 2usize } else { 0 };
    let dot = pattern.iter().position(|&c| c == '.');
    let int_part: String = pattern[..dot.unwrap_or(pattern.len())].iter().collect();
    let frac_part: String = dot
        .map(|d| pattern[d + 1..].iter().collect())
        .unwrap_or_default();
    let grouping = int_part.contains(',');
    let min_int = int_part.chars().filter(|&c| c == '0').count();
    let frac_placeholders: Vec<char> = frac_part
        .chars()
        .filter(|&c| c == '0' || c == '#')
        .collect();
    let decimals = frac_placeholders.len();
    let total_decimals = decimals + percent_shift;
    // 浮動小数点の拡大・縮小をせず、十進文字列に直してから四捨五入する。
    let s = format_fixed_half_up(v, total_decimals);
    let (mut int_str, mut frac_str) = match s.split_once('.') {
        Some((a, b)) => (a.to_string(), b.to_string()),
        None => (s.clone(), String::new()),
    };
    if percent_shift > 0 {
        // 小数部の先頭 2 桁を整数部へ移す（100 倍の桁移動）。
        let mut moved: Vec<char> = frac_str.chars().collect();
        while moved.len() < percent_shift {
            moved.push('0');
        }
        let tail: String = moved[percent_shift..].iter().collect();
        let head: String = moved[..percent_shift].iter().collect();
        int_str.push_str(&head);
        frac_str = tail;
    }
    // 先頭の 0 を整理し、必須桁数まで 0 で埋める（まとめて組み立てて線形時間）。
    let trimmed = int_str.trim_start_matches('0');
    let int_str = if trimmed.len() < min_int {
        let mut padded = String::with_capacity(min_int);
        for _ in 0..(min_int - trimmed.len()) {
            padded.push('0');
        }
        padded.push_str(trimmed);
        padded
    } else {
        trimmed.to_string()
    };
    let mut int_str = int_str;
    if grouping && !int_str.is_empty() {
        int_str = group_thousands(&int_str);
    }
    // 右端の '#' 桁は末尾の 0 を省く（例: "0.0#" は 1.2 → "1.2"、1.25 → "1.25"）。
    let mut idx = frac_placeholders.len();
    while idx > 0 && frac_placeholders[idx - 1] == '#' && frac_str.ends_with('0') {
        frac_str.pop();
        idx -= 1;
    }
    let mut num = int_str;
    if !frac_str.is_empty() {
        num.push('.');
        num.push_str(&frac_str);
    }
    let prefix = unquote(&chars[..first].iter().collect::<String>());
    let suffix = unquote(&chars[last + 1..].iter().collect::<String>());
    format!("{}{}{}", prefix, num, suffix)
}

/// `TEXT(value, format)`。数値・日付・文字列の書式に対応する。
fn text_format(value: &Value, fmt: &str) -> Result<Value, String> {
    let v = value.scalar();
    if let Value::Error(e) = v {
        return Ok(Value::err(e));
    }
    let sections = split_format_sections(fmt);
    match v {
        Value::Text(s) => {
            let f = sections
                .get(3)
                .or_else(|| sections.first())
                .cloned()
                .unwrap_or_default();
            if f.contains('@') {
                // 置換後の長さを確保前に確認する（セル文字列の上限 32,767）。
                let at = f.matches('@').count() as u64;
                let total = (f.chars().count() as u64 - at)
                    .saturating_add(at.saturating_mul(s.chars().count() as u64));
                if total > MAX_TEXT_RESULT as u64 {
                    return Ok(Value::err("#VALUE!"));
                }
                Ok(Value::Text(f.replace('@', s)))
            } else {
                Ok(Value::Text(s.clone()))
            }
        }
        _ => {
            let n = v.to_number()?;
            let (idx, mag, prepend_minus) = if n < 0.0 {
                if sections.len() > 1 {
                    (1, -n, false)
                } else {
                    (0, -n, true)
                }
            } else if n == 0.0 && sections.len() > 2 {
                (2, 0.0, false)
            } else {
                (0, n.abs(), false)
            };
            let f = sections
                .get(idx)
                .or_else(|| sections.first())
                .cloned()
                .unwrap_or_default();
            let is_date = is_date_format(&f);
            if is_date && (n < 0.0 || n.floor() > 2_958_465.0) {
                return Ok(Value::err("#NUM!"));
            }
            let body = if is_date {
                match format_date(mag, &f) {
                    Some(s) => s,
                    None => return Ok(Value::err("#NUM!")),
                }
            } else {
                format_number(mag, &f)
            };
            Ok(Value::Text(if prepend_minus {
                format!("-{}", body)
            } else {
                body
            }))
        }
    }
}

/// `SEARCH` 用のワイルドカード検索（大文字小文字を無視、`*` `?` `~`）。
///
/// パターンと対象を 1 回の DP で照合し、`start` 以降で最初に一致する開始位置を返す。
/// 照合ステップ数には上限を設ける（`LIMIT_ERROR`）。
fn search_wildcard(
    needle: &str,
    hay: &[char],
    start: usize,
    expanded: &mut u64,
    limit: u64,
) -> Result<Option<usize>, String> {
    enum T {
        AnySeq,
        AnyOne,
        Ch(char),
    }
    let p: Vec<char> = needle.chars().map(fold_char).collect();
    let h: Vec<char> = hay.iter().map(|c| fold_char(*c)).collect();
    let mut toks = Vec::new();
    let mut i = 0usize;
    while i < p.len() {
        match p[i] {
            '~' if i + 1 < p.len() => {
                toks.push(T::Ch(p[i + 1]));
                i += 2;
            }
            '*' => {
                toks.push(T::AnySeq);
                i += 1;
            }
            '?' => {
                toks.push(T::AnyOne);
                i += 1;
            }
            c => {
                toks.push(T::Ch(c));
                i += 1;
            }
        }
    }
    // 照合ステップ数は評価全体の予算に計上する。
    let steps = (toks.len() as u64 + 1).saturating_mul(h.len() as u64 + 1);
    charge(expanded, steps, limit)?;
    // dp[j] = パターンの先頭 .. 現在トークンまでが h[s..j] に一致する最小の s。
    let n = h.len();
    let none = usize::MAX;
    let mut dp: Vec<usize> = (0..=n).collect();
    for tok in &toks {
        let mut next = vec![none; n + 1];
        match tok {
            T::Ch(c) => {
                for j in 0..n {
                    if dp[j] != none && h[j] == *c {
                        next[j + 1] = dp[j];
                    }
                }
            }
            T::AnyOne => {
                for j in 0..n {
                    if dp[j] != none {
                        next[j + 1] = dp[j];
                    }
                }
            }
            T::AnySeq => {
                // 空にも任意の長さにも一致する（先頭からの最小値を持ち越す）
                for j in 0..=n {
                    let mut v = dp[j];
                    if j > 0 && next[j - 1] < v {
                        v = next[j - 1];
                    }
                    next[j] = v;
                }
            }
        }
        dp = next;
    }
    let mut best: Option<usize> = None;
    for &s0 in &dp {
        if s0 != none && s0 >= start {
            best = Some(match best {
                Some(b) => b.min(s0),
                None => s0,
            });
        }
    }
    Ok(best)
}

/// Excel のセル文字列の上限。
const MAX_TEXT_RESULT: usize = 32_767;

/// `CONCAT` / `TEXTJOIN`。結果が 32,767 文字を超えたら `#VALUE!`、入力のエラーは伝播する。
fn concat_values(vals: &[Value], join: Option<(&str, bool)>) -> Result<Value, String> {
    let mut out = String::new();
    let mut len = 0usize;
    let mut first = true;
    for v in vals {
        match v {
            Value::Range(rows) => {
                for r in rows {
                    for c in r {
                        append_cell(&mut out, &mut len, &mut first, c, join)?;
                    }
                }
            }
            other => append_cell(&mut out, &mut len, &mut first, other, join)?,
        }
    }
    Ok(Value::Text(out))
}

fn append_cell(
    out: &mut String,
    len: &mut usize,
    first: &mut bool,
    cell: &Value,
    join: Option<(&str, bool)>,
) -> Result<(), String> {
    if let Value::Error(e) = cell {
        return Err(e.clone());
    }
    let t = cell.to_text();
    if let Some((delim, ignore_empty)) = join {
        if ignore_empty && t.is_empty() {
            return Ok(());
        }
        if !*first {
            let add = delim.chars().count();
            if *len + add > MAX_TEXT_RESULT {
                return Err("#VALUE!".to_string());
            }
            out.push_str(delim);
            *len += add;
        }
        *first = false;
    }
    let add = t.chars().count();
    if *len + add > MAX_TEXT_RESULT {
        return Err("#VALUE!".to_string());
    }
    out.push_str(&t);
    *len += add;
    Ok(())
}

/// `LEN` / `TRIM` / `UPPER` / `LOWER` / `VALUE` / `LEFT` / `RIGHT` / `MID` /
/// `CONCATENATE` / `SUBSTITUTE` / `REPLACE`
fn text(name: &str, vals: &[Value], expanded: &mut u64, limit: u64) -> Result<Value, String> {
    match name {
        "TEXT" => {
            if vals.len() < 2 {
                return Ok(Value::err("#VALUE!"));
            }
            let fmt = vals[1].to_text();
            text_format(&vals[0], &fmt)
        }
        "CONCAT" => concat_values(vals, None),
        "TEXTJOIN" => {
            if vals.len() < 3 {
                return Ok(Value::err("#VALUE!"));
            }
            if let Some(code) = vals[0].scalar_error() {
                return Ok(Value::err(&code));
            }
            let delim = vals[0].to_text();
            let ignore_empty = vals[1].to_bool()?;
            concat_values(&vals[2..], Some((&delim, ignore_empty)))
        }
        "FIND" | "SEARCH" => {
            if vals.len() < 2 {
                return Ok(Value::err("#VALUE!"));
            }
            // テキストは借用したまま、コピー・走査の前にバイト長で予算へ計上する。
            let n_owned;
            let needle: &str = match vals[0].scalar() {
                Value::Text(t) => t.as_str(),
                other => {
                    n_owned = other.to_text();
                    n_owned.as_str()
                }
            };
            let h_owned;
            let hay: &str = match vals[1].scalar() {
                Value::Text(t) => t.as_str(),
                other => {
                    h_owned = other.to_text();
                    h_owned.as_str()
                }
            };
            charge(expanded, hay.len() as u64 + needle.len() as u64, limit)?;
            let start_f = if vals.len() >= 3 {
                vals[2].to_number()?
            } else {
                1.0
            };
            if !start_f.is_finite() || start_f < 1.0 {
                return Ok(Value::err("#VALUE!"));
            }
            let hay_chars: Vec<char> = hay.chars().collect();
            let start = (start_f as usize).saturating_sub(1);
            // 開始位置は 1..=文字数（末尾の次の位置は範囲外）。空文字列への空検索は開始位置 1 だけ許す。
            if start >= hay_chars.len()
                && !(start == 0 && hay_chars.is_empty() && needle.is_empty())
            {
                return Ok(Value::err("#VALUE!"));
            }
            let pos = if name == "FIND" {
                // 大文字小文字を区別して部分一致を探す（`str::find` は線形時間）。
                if needle.is_empty() {
                    Some(start)
                } else {
                    let byte_start: usize = hay_chars[..start].iter().map(|c| c.len_utf8()).sum();
                    hay[byte_start..]
                        .find(needle)
                        .map(|off| start + hay[byte_start..byte_start + off].chars().count())
                }
            } else {
                // SEARCH: 開始位置より後ろだけを対象に、大文字小文字を無視して
                // ワイルドカード（* ? ~）で探す（DP のステップ数も予算に計上）。
                search_wildcard(needle, &hay_chars[start..], 0, expanded, limit)?.map(|i| start + i)
            };
            match pos {
                Some(i) => Ok(Value::Number((i + 1) as f64)),
                None => Ok(Value::err("#VALUE!")),
            }
        }
        "EXACT" => {
            if vals.len() < 2 {
                return Ok(Value::err("#VALUE!"));
            }
            Ok(Value::Bool(vals[0].to_text() == vals[1].to_text()))
        }
        "CONCATENATE" => Ok(Value::Text(vals.iter().map(|v| v.to_text()).collect())),
        "LEN" | "TRIM" | "UPPER" | "LOWER" | "VALUE" => {
            let s = first_arg(vals).to_text();
            match name {
                "LEN" => Ok(Value::Number(s.chars().count() as f64)),
                "TRIM" => Ok(Value::Text(
                    s.split_whitespace().collect::<Vec<_>>().join(" "),
                )),
                "UPPER" => Ok(Value::Text(s.to_uppercase())),
                "LOWER" => Ok(Value::Text(s.to_lowercase())),
                // VALUE: 数値に変換できない・非有限はエラー。
                _ => {
                    let n: f64 = s.trim().parse().map_err(|_| "#VALUE!".to_string())?;
                    finite_number(n)
                }
            }
        }
        "LEFT" | "RIGHT" | "MID" => {
            let s = first_arg(vals).to_text();
            let chars: Vec<char> = s.chars().collect();
            if name == "MID" {
                if vals.len() < 3 {
                    return Ok(Value::err("#VALUE!"));
                }
                let start_f = vals[1].to_number()?;
                let len_f = vals[2].to_number()?;
                if !start_f.is_finite() || !len_f.is_finite() || start_f < 1.0 || len_f < 0.0 {
                    return Ok(Value::err("#VALUE!"));
                }
                let start = (start_f as usize).saturating_sub(1);
                let len = len_f as usize;
                if start >= chars.len() {
                    return Ok(Value::Text(String::new()));
                }
                let end = start.saturating_add(len).min(chars.len());
                return Ok(Value::Text(chars[start..end].iter().collect()));
            }
            let n_f = if vals.len() >= 2 {
                vals[1].to_number()?
            } else {
                1.0
            };
            if !n_f.is_finite() || n_f < 0.0 {
                return Ok(Value::err("#VALUE!"));
            }
            let n = n_f as usize;
            if n > chars.len() {
                return Ok(Value::Text(s));
            }
            if name == "LEFT" {
                Ok(Value::Text(chars[..n].iter().collect()))
            } else {
                Ok(Value::Text(chars[chars.len() - n..].iter().collect()))
            }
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
        _ => {
            // REPLACE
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
            if !start_f.is_finite() || !count_f.is_finite() {
                return Ok(Value::err("#VALUE!"));
            }
            let start = (start_f as usize).saturating_sub(1);
            let count = count_f as usize;
            let mut out = String::new();
            if start < chars.len() {
                out.extend(chars[..start].iter());
                out.push_str(&new);
                let end = start.saturating_add(count).min(chars.len());
                out.extend(chars[end..].iter());
            } else {
                out.extend(chars.iter());
                out.push_str(&new);
            }
            Ok(Value::Text(out))
        }
    }
}

/// `ISBLANK` / `ISNUMBER` / `ISTEXT` / `ISERROR` / `ISNA`
fn info(name: &str, vals: &[Value]) -> Result<Value, String> {
    let v = first_arg(vals).scalar().clone();
    Ok(Value::Bool(match name {
        "ISBLANK" => matches!(v, Value::Empty),
        "ISNUMBER" => matches!(v, Value::Number(_)),
        "ISTEXT" => matches!(v, Value::Text(_)),
        "ISERROR" => matches!(v, Value::Error(_)),
        _ => matches!(v, Value::Error(ref e) if e == "#N/A"),
    }))
}

/// `ROWS` / `COLUMNS` / `INDEX` / `MATCH` / `VLOOKUP`
fn lookup(
    name: &str,
    vals: &[Value],
    shapes: &[Option<(u64, u64)>],
    expanded: &mut u64,
    from_ref: &[bool],
    limit: u64,
) -> Result<Value, String> {
    match name {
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
            // 第 1 引数自体がエラーなら、行・列の変換より先にそのエラーを返す。
            if let Value::Error(e) = &vals[0] {
                return Ok(Value::err(e));
            }
            let row_f = vals[1].to_number()?;
            let col_f = if vals.len() >= 3 {
                vals[2].to_number()?
            } else {
                1.0
            };
            // 負数・非有限は #VALUE!（usize へ変換すると 0 になり行・列全体扱いになるため）。
            if !row_f.is_finite() || !col_f.is_finite() || row_f < 0.0 || col_f < 0.0 {
                return Ok(Value::err("#VALUE!"));
            }
            let row = row_f as usize;
            let col = col_f as usize;
            // 参照なら論理寸法で座標を検証する（未使用セルは空白として扱う）。
            let logical = shapes.first().copied().flatten();
            if let Some((lr, lc)) = logical {
                if row as u64 > lr || col as u64 > lc {
                    return Ok(Value::err(BROKEN_REF));
                }
            }
            match &vals[0] {
                Value::Range(rows) => {
                    let blank = Value::Empty;
                    // 行 0 は列全体、列 0 は行全体を返す（Excel と同じ）。
                    if row == 0 && col == 0 {
                        let cells: u64 = rows.iter().map(|r| r.len() as u64).sum();
                        charge(expanded, cells, limit)?;
                        return Ok(Value::Range(rows.clone()));
                    }
                    if row == 0 {
                        charge(expanded, rows.len() as u64, limit)?;
                        let mut out = Vec::new();
                        for r in rows {
                            match r.get(col - 1) {
                                Some(v) => out.push(vec![v.clone()]),
                                None if logical.is_some() => out.push(vec![blank.clone()]),
                                None => return Ok(Value::err(BROKEN_REF)),
                            }
                        }
                        return Ok(Value::Range(out));
                    }
                    if col == 0 {
                        return match rows.get(row - 1) {
                            Some(r) => {
                                charge(expanded, r.len() as u64, limit)?;
                                Ok(Value::Range(vec![r.clone()]))
                            }
                            // 論理範囲内の未使用行は空白
                            None if logical.is_some() => {
                                let width = logical.map(|(_, lc)| lc as usize).unwrap_or(1);
                                charge(expanded, width as u64, limit)?;
                                Ok(Value::Range(vec![vec![blank.clone(); width]]))
                            }
                            None => Ok(Value::err(BROKEN_REF)),
                        };
                    }
                    let cell = rows.get(row - 1).and_then(|r| r.get(col - 1));
                    let value = match cell {
                        Some(v) => v.clone(),
                        // 論理範囲内の未使用セルは空白
                        None if logical.is_some() => blank.clone(),
                        None => return Ok(Value::err(BROKEN_REF)),
                    };
                    // Excel の INDEX は参照を返すので、集計で出自を保てるよう
                    // 1 セルでも 1x1 の範囲として返す。
                    charge(expanded, 1, limit)?;
                    Ok(Value::Range(vec![vec![value]]))
                }
                v if row == 1 && col == 1 => {
                    // 参照由来（セル参照・名前定義）のときだけ参照として扱い、
                    // リテラルはスカラーのまま返す。
                    if from_ref.first().copied().unwrap_or(false) {
                        charge(expanded, 1, limit)?;
                        Ok(Value::Range(vec![vec![v.clone()]]))
                    } else {
                        Ok(v.clone())
                    }
                }
                _ => Ok(Value::err(BROKEN_REF)),
            }
        }
        "MATCH" => {
            if vals.len() < 2 {
                return Ok(Value::err("#VALUE!"));
            }
            let lookup = vals[0].to_scalar();
            // 検索値・検索範囲そのもののエラーは、第 3 引数の変換より先に伝播する。
            if let Value::Error(e) = &lookup {
                return Ok(Value::err(e));
            }
            if let Value::Error(e) = &vals[1] {
                return Ok(Value::err(e));
            }
            let match_type = if vals.len() >= 3 {
                vals[2].to_number()?
            } else {
                1.0
            };
            // 完全一致（match_type = 0）のときだけワイルドカードを使う。
            let wildcard = if match_type == 0.0 {
                match &lookup {
                    Value::Text(t) if has_wildcard(t) => Some(Wildcard::compile(t)),
                    _ => None,
                }
            } else {
                None
            };
            let mut found: Option<usize> = None;
            // 範囲を複製せずにそのまま走査する。
            let consider = |v: &Value,
                            idx: usize,
                            found: &mut Option<usize>,
                            expanded: &mut u64|
             -> Result<bool, String> {
                // 範囲内のエラーセルは一致候補にしない（近似一致でも採用しない）。
                if v.scalar().is_error() {
                    return Ok(false);
                }
                charge(expanded, compare_cost(&lookup, v), limit)?;
                if let (Some(w), Value::Text(t)) = (&wildcard, v.scalar()) {
                    charge(expanded, w.steps(t), limit)?;
                }
                if lookup_matches(&lookup, v, wildcard.as_ref(), match_type == 0.0) {
                    *found = Some(idx + 1);
                    return Ok(true);
                }
                let cmp = compare_values(v, &lookup);
                if (match_type > 0.0 && cmp < 0) || (match_type < 0.0 && cmp > 0) {
                    *found = Some(idx + 1);
                }
                Ok(false)
            };
            match &vals[1] {
                Value::Range(rows) => {
                    let mut idx = 0usize;
                    'outer: for row in rows {
                        for v in row {
                            if consider(v, idx, &mut found, expanded)? {
                                break 'outer;
                            }
                            idx += 1;
                        }
                    }
                }
                Value::Error(e) => return Ok(Value::err(e)),
                other => {
                    let _ = consider(other, 0, &mut found, expanded)?;
                }
            }
            match found {
                Some(v) => Ok(Value::Number(v as f64)),
                None => Ok(Value::err("#N/A")),
            }
        }
        "VLOOKUP" => {
            // VLOOKUP
            if vals.len() < 3 {
                return Ok(Value::err("#VALUE!"));
            }
            let lookup = vals[0].to_scalar();
            if let Value::Error(e) = &lookup {
                return Ok(Value::err(e));
            }
            // 単一セル参照などスカラーは 1×1 の表として扱う。
            let single;
            let table = match &vals[1] {
                Value::Range(rows) => rows,
                Value::Error(e) => return Ok(Value::err(e)),
                other => {
                    single = vec![vec![other.scalar().clone()]];
                    &single
                }
            };
            let col_f = vals[2].to_number()?;
            if !col_f.is_finite() || col_f < 1.0 {
                return Ok(Value::err("#VALUE!"));
            }
            let col_index = col_f as usize;
            // 第 4 引数は省略可（既定は TRUE = 近似一致）。
            let approx = if vals.len() >= 4 {
                vals[3].to_bool()?
            } else {
                true
            };
            if table.iter().any(|r| col_index > r.len()) {
                return Ok(Value::err("#REF!"));
            }
            // 範囲検索（approx = FALSE）のときだけワイルドカードを使う。
            let wildcard = if !approx {
                match &lookup {
                    Value::Text(t) if has_wildcard(t) => Some(Wildcard::compile(t)),
                    _ => None,
                }
            } else {
                None
            };
            let mut found: Option<Value> = None;
            for row in table {
                // 候補列のエラーセルは一致・近似一致の対象にしない。
                if row.is_empty() || row[0].is_error() {
                    continue;
                }
                charge(expanded, compare_cost(&lookup, &row[0]), limit)?;
                if let (Some(w), Value::Text(t)) = (&wildcard, row[0].scalar()) {
                    charge(expanded, w.steps(t), limit)?;
                }
                if lookup_matches(&lookup, &row[0], wildcard.as_ref(), !approx) {
                    found = Some(row[col_index - 1].clone());
                    break;
                }
                if approx && compare_values(&row[0], &lookup) < 0 {
                    found = Some(row[col_index - 1].clone());
                }
            }
            Ok(found.unwrap_or_else(|| Value::err("#N/A")))
        }
        _ => {
            // HLOOKUP: 先頭行を検索し、row_index 行目の同じ列を返す
            if vals.len() < 3 {
                return Ok(Value::err("#VALUE!"));
            }
            let lookup = vals[0].to_scalar();
            if let Value::Error(e) = &lookup {
                return Ok(Value::err(e));
            }
            // 単一セル参照などスカラーは 1×1 の表として扱う。
            let single;
            let table = match &vals[1] {
                Value::Range(rows) => rows,
                Value::Error(e) => return Ok(Value::err(e)),
                other => {
                    single = vec![vec![other.scalar().clone()]];
                    &single
                }
            };
            let row_f = vals[2].to_number()?;
            if !row_f.is_finite() || row_f < 1.0 {
                return Ok(Value::err("#VALUE!"));
            }
            let row_index = row_f as usize;
            // 第 4 引数は省略可（既定は TRUE = 近似一致）。
            let approx = if vals.len() >= 4 {
                vals[3].to_bool()?
            } else {
                true
            };
            if row_index > table.len() {
                return Ok(Value::err("#REF!"));
            }
            let header = match table.first() {
                Some(h) => h,
                None => return Ok(Value::err("#N/A")),
            };
            let wildcard = if !approx {
                match &lookup {
                    Value::Text(t) if has_wildcard(t) => Some(Wildcard::compile(t)),
                    _ => None,
                }
            } else {
                None
            };
            let mut found: Option<Value> = None;
            for (c, cell) in header.iter().enumerate() {
                if cell.is_error() {
                    continue;
                }
                charge(expanded, compare_cost(&lookup, cell), limit)?;
                if let (Some(w), Value::Text(t)) = (&wildcard, cell.scalar()) {
                    charge(expanded, w.steps(t), limit)?;
                }
                if lookup_matches(&lookup, cell, wildcard.as_ref(), !approx) {
                    found = table[row_index - 1].get(c).cloned();
                    break;
                }
                if approx && compare_values(cell, &lookup) < 0 {
                    found = table[row_index - 1].get(c).cloned();
                }
            }
            Ok(found.unwrap_or_else(|| Value::err("#N/A")))
        }
    }
}

/// `DATE` / `YEAR` / `MONTH` / `DAY`
/// 現在の Excel シリアル値。wasm32-unknown-unknown には時計がないため `None`。
fn now_serial() -> Option<f64> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::time::{SystemTime, UNIX_EPOCH};
        let d = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
        let secs = d.as_secs() as f64 + d.subsec_nanos() as f64 / 1e9;
        // 1970-01-01 は Excel シリアル 25569。
        Some(secs / 86400.0 + 25569.0)
    }
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
}

/// シリアル値の時刻部分を (時, 分, 秒) にする。
fn time_parts(serial: f64) -> Option<(i64, i64, i64)> {
    if !serial.is_finite() || serial < 0.0 {
        return None;
    }
    let mut secs = ((serial - serial.floor()) * 86400.0).round() as i64;
    secs %= 86400;
    Some((secs / 3600, (secs / 60) % 60, secs % 60))
}

/// `WEEKDAY(serial, type)`。Excel のシリアル値の規則（シリアル 1 = 日曜）で数える。
fn weekday(serial: i64, ty: i64) -> Option<i64> {
    // 月曜=0 .. 日曜=6（シリアル 2 = 月曜）
    let monday0 = (serial - 2).rem_euclid(7);
    match ty {
        1 | 17 => Some(((monday0 + 1) % 7) + 1),
        2 | 11 => Some(monday0 + 1),
        3 => Some(monday0),
        12..=16 => Some((monday0 - (ty - 11)).rem_euclid(7) + 1),
        _ => None,
    }
}

/// `"6:30"` / `"06:30:15"` のような時刻文字列をシリアルの小数に変換する。
fn parse_time_text(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    let parts: Vec<&str> = t.split(':').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }
    let h: f64 = parts[0].trim().parse().ok()?;
    let m: f64 = parts[1].trim().parse().ok()?;
    let sec: f64 = if parts.len() == 3 {
        parts[2].trim().parse().ok()?
    } else {
        0.0
    };
    if !h.is_finite()
        || !m.is_finite()
        || !sec.is_finite()
        || h < 0.0
        || m < 0.0
        || sec < 0.0
        || m >= 60.0
        || sec >= 60.0
    {
        return None;
    }
    let total = h * 3600.0 + m * 60.0 + sec;
    if !total.is_finite() {
        return None;
    }
    Some((total % 86400.0) / 86400.0)
}

fn date(name: &str, vals: &[Value]) -> Result<Value, String> {
    match name {
        "TODAY" | "NOW" => match now_serial() {
            Some(serial) => Ok(Value::Number(if name == "TODAY" {
                serial.floor()
            } else {
                serial
            })),
            None => Ok(Value::err("#VALUE!")),
        },
        "TIME" => {
            if vals.len() < 3 {
                return Ok(Value::err("#VALUE!"));
            }
            let h = vals[0].to_number()?;
            let m = vals[1].to_number()?;
            let s = vals[2].to_number()?;
            if !h.is_finite()
                || !m.is_finite()
                || !s.is_finite()
                || h.abs() > 32767.0
                || m.abs() > 32767.0
                || s.abs() > 32767.0
            {
                return Ok(Value::err("#NUM!"));
            }
            // 負の引数も合計が 0 以上なら許される（TIME(1,-30,0) → 00:30）。
            let total = h.trunc() * 3600.0 + m.trunc() * 60.0 + s.trunc();
            if total < 0.0 {
                return Ok(Value::err("#NUM!"));
            }
            Ok(Value::Number((total % 86400.0) / 86400.0))
        }
        "HOUR" | "MINUTE" | "SECOND" => {
            let arg = first_arg(vals);
            let serial = match &arg {
                Value::Text(t) => match parse_time_text(t) {
                    Some(v) => v,
                    // 時刻書式でなければ通常の数値文字列として解釈する（HOUR("0.5") → 12）。
                    None => match t.trim().parse::<f64>() {
                        Ok(n) if n.is_finite() => n,
                        _ => return Ok(Value::err("#VALUE!")),
                    },
                },
                other => other.to_number()?,
            };
            match time_parts(serial) {
                Some((h, m, s)) => Ok(Value::Number(match name {
                    "HOUR" => h,
                    "MINUTE" => m,
                    _ => s,
                } as f64)),
                None => Ok(Value::err("#NUM!")),
            }
        }
        "WEEKDAY" => {
            let serial_f = first_arg(vals).to_number()?;
            let ty_f = if vals.len() >= 2 {
                vals[1].to_number()?
            } else {
                1.0
            };
            if !serial_f.is_finite()
                || serial_f < 0.0
                || serial_f.floor() > 2_958_465.0
                || !ty_f.is_finite()
            {
                return Ok(Value::err("#NUM!"));
            }
            match weekday(serial_f.floor() as i64, ty_f.trunc() as i64) {
                Some(w) => Ok(Value::Number(w as f64)),
                None => Ok(Value::err("#NUM!")),
            }
        }
        "DATE" => {
            if vals.len() < 3 {
                return Ok(Value::err("#VALUE!"));
            }
            let y_f = vals[0].to_number()?;
            let m_f = vals[1].to_number()?;
            let d_f = vals[2].to_number()?;
            // 極端な値は i64 への変換前に弾く（飽和やオーバーフローを防ぐ）。
            if !y_f.is_finite()
                || !m_f.is_finite()
                || !d_f.is_finite()
                || y_f.abs() > 1.0e7
                || m_f.abs() > 1.0e6
                || d_f.abs() > 1.0e6
            {
                return Ok(Value::err("#NUM!"));
            }
            let y = y_f.trunc() as i64;
            let m = m_f.trunc() as i64;
            let d = d_f.trunc() as i64;
            // Excel は 0〜1899 の年を 1900 加算する。
            let y = if (0..1900).contains(&y) { y + 1900 } else { y };
            // 月補正の前に元の年の有効範囲を判定する（DATE(10000,0,1) などを拒否）。
            if !(0..=9999).contains(&y) {
                return Ok(Value::err("#NUM!"));
            }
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
            // 月補正後の年で範囲を判定する（補正前の年で判定すると
            // 月が極端なときのオーバーフローを見逃す）。
            if !(1900..=9999).contains(&y) {
                return Ok(Value::err("#NUM!"));
            }
            // Excel の 1900 年うるう年バグ: 1900/2/29 がシリアル 60。
            if y == 1900 && m == 2 && d == 29 {
                return Ok(Value::Number(60.0));
            }
            let base = days_from_civil(y, m, 1) + (d - 1);
            let serial = base - days_from_civil(1899, 12, 31);
            let serial = if serial >= 60 { serial + 1 } else { serial };
            // Excel のシリアル値の範囲（0〜2958465）を外れたら #NUM!。
            if !(0..=2_958_465).contains(&serial) {
                return Ok(Value::err("#NUM!"));
            }
            Ok(Value::Number(serial as f64))
        }
        _ => {
            let serial_f = first_arg(vals).to_number()?;
            // Excel のシリアル値の範囲（1900/1/0〜9999/12/31）を外れたら #NUM!。
            // 最終日の時刻付き（2958465.5 など）は日単位に切り捨てて判定する。
            if !serial_f.is_finite() || serial_f < 0.0 || serial_f.floor() > 2_958_465.0 {
                return Ok(Value::err("#NUM!"));
            }
            let serial = serial_f.floor() as i64;
            let (y, m, d) = serial_to_ymd(serial);
            Ok(Value::Number(match name {
                "YEAR" => y,
                "MONTH" => m,
                _ => d,
            } as f64))
        }
    }
}

/// `TRUE` / `FALSE` / `NA` / `PI`
fn constant(name: &str) -> Result<Value, String> {
    Ok(match name {
        "TRUE" => Value::Bool(true),
        "FALSE" => Value::Bool(false),
        "NA" => Value::err("#N/A"),
        _ => Value::Number(std::f64::consts::PI),
    })
}

impl Value {
    fn to_scalar(&self) -> Value {
        self.scalar().clone()
    }
}

/// 関数に渡された 1 引数。`from_range` はセル範囲由来かどうか。
///
/// Excel は `SUM` / `COUNT` / `AND` などで、範囲内の文字列や論理値を無視する
/// 一方、直接の引数（`SUM("5")` など）は数値に変換する。
#[derive(Clone, Debug)]
struct ArgValue {
    value: Value,
    from_range: bool,
}

/// `from_ref[i]` が true の引数（セル参照・名前定義）は範囲由来として扱う。
fn flatten_args_with(vals: &[Value], from_ref: &[bool]) -> Vec<ArgValue> {
    let mut out = Vec::new();
    for (i, v) in vals.iter().enumerate() {
        let is_ref = from_ref.get(i).copied().unwrap_or(false);
        match v {
            Value::Range(rows) => {
                for r in rows {
                    for c in r {
                        out.push(ArgValue {
                            value: c.clone(),
                            from_range: true,
                        });
                    }
                }
            }
            _ => out.push(ArgValue {
                value: v.clone(),
                from_range: is_ref,
            }),
        }
    }
    out
}

fn data_to_value(d: &Data) -> Value {
    match d {
        Data::Empty => Value::Empty,
        Data::String(s) => Value::Text(s.clone()),
        Data::Int(i) => Value::Number(*i as f64),
        Data::Float(f) => {
            if f.is_finite() {
                Value::Number(*f)
            } else {
                Value::err("#NUM!")
            }
        }
        Data::Bool(b) => Value::Bool(*b),
        Data::DateTime(dt) => {
            let f = dt.as_f64();
            if f.is_finite() {
                Value::Number(f)
            } else {
                Value::err("#NUM!")
            }
        }
        Data::DateTimeIso(s) => Value::Text(s.clone()),
        Data::DurationIso(s) => Value::Text(s.clone()),
        Data::Error(e) => Value::Error(e.to_string()),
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
    // Excel の 1900 年うるう年バグにより 60 は存在しないはずの 1900/2/29。
    if serial == 60 {
        return (1900, 2, 29);
    }
    // シリアル 0 は Excel では 1900/1/0 として扱われる。
    if serial == 0 {
        return (1900, 1, 0);
    }
    let mut days = serial;
    if days > 60 {
        days -= 1;
    }
    let z = days + days_from_civil(1899, 12, 31);
    civil_from_days(z)
}

/// `#VALUE!` などの Excel エラーは `Err` ではなく `Value::Error` として返す。
fn excel_or_ok(result: Result<Value, String>) -> Result<Value, String> {
    match result {
        Err(e) if e.starts_with('#') => Ok(Value::err(&e)),
        other => other,
    }
}

fn unary_scalar(op: char, v: &Value) -> Result<Value, String> {
    match op {
        '+' => Ok(v.clone()),
        '-' => Ok(Value::Number(-v.to_number()?)),
        '%' => Ok(Value::Number(v.to_number()? / 100.0)),
        _ => Ok(Value::err("#VALUE!")),
    }
}

fn unary_elementwise(op: char, v: &Value) -> Value {
    match v {
        Value::Range(rows) => Value::Range(
            rows.iter()
                .map(|row| {
                    row.iter()
                        .map(|cell| {
                            if cell.is_error() {
                                cell.clone()
                            } else {
                                unary_scalar(op, cell).unwrap_or_else(|e| Value::err(&e))
                            }
                        })
                        .collect()
                })
                .collect(),
        ),
        _ => unary_scalar(op, v).unwrap_or_else(|e| Value::err(&e)),
    }
}

fn binary_scalar(op: &str, a: &Value, b: &Value) -> Result<Value, String> {
    if a.is_error() {
        return Ok(a.clone());
    }
    if b.is_error() {
        return Ok(b.clone());
    }
    if op == "&" {
        return Ok(Value::Text(format!("{}{}", a.to_text(), b.to_text())));
    }
    if ["=", "<>", "<", "<=", ">", ">="].contains(&op) {
        let cmp = compare_values(a, b);
        let r = match op {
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
    let r = match op {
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
    // NaN / 無限大（(-1)^0.5 や桁あふれ）は #NUM!。
    if !r.is_finite() {
        return Ok(Value::err("#NUM!"));
    }
    Ok(Value::Number(r))
}

/// 範囲の (行数, 最大行幅)。和集合は行幅が不揃いになり得る。
fn range_rows_cols(rows: &[Vec<Value>]) -> (usize, usize) {
    (rows.len(), rows.iter().map(|r| r.len()).max().unwrap_or(0))
}

/// 要素ごとの二項演算の結果セル数（形状が合わない場合は 0）。
fn elementwise_cells(a: &Value, b: &Value) -> Result<u64, String> {
    let (rows, cols) = match (a, b) {
        (Value::Range(ra), Value::Range(rb)) => {
            let (rows_a, cols_a) = range_rows_cols(ra);
            let (rows_b, cols_b) = range_rows_cols(rb);
            let rows_ok = rows_a == rows_b || rows_a == 1 || rows_b == 1;
            let cols_ok = cols_a == cols_b || cols_a == 1 || cols_b == 1;
            if !rows_ok || !cols_ok || rows_a == 0 || cols_a == 0 || rows_b == 0 || cols_b == 0 {
                return Ok(0);
            }
            (rows_a.max(rows_b), cols_a.max(cols_b))
        }
        (Value::Range(ra), _) | (_, Value::Range(ra)) => {
            // スカラーとの演算は行ごとの長さを保つ（不揃いな範囲は合計で数える）。
            let cells: u64 = ra.iter().map(|r| r.len() as u64).sum();
            if cells > MAX_RANGE_CELLS {
                return Err(LIMIT_ERROR.to_string());
            }
            return Ok(cells);
        }
        _ => (1, 1),
    };
    let cells = (rows as u64).saturating_mul(cols as u64);
    if cells > MAX_RANGE_CELLS {
        return Err(LIMIT_ERROR.to_string());
    }
    Ok(cells)
}

/// 配列（セル範囲）を含む二項演算。要素ごとに計算し、1×1 の範囲はスカラーとして扱う。
fn binary_elementwise(op: &str, a: &Value, b: &Value) -> Result<Value, String> {
    let scalar_op =
        |x: &Value, y: &Value| binary_scalar(op, x, y).unwrap_or_else(|e| Value::err(&e));
    match (a, b) {
        (Value::Range(ra), Value::Range(rb)) => {
            let (rows_a, cols_a) = range_rows_cols(ra);
            let (rows_b, cols_b) = range_rows_cols(rb);

            // Excel と同じく、行数・列数が一致するか、どちらかが 1 なら拡張する。
            let rows_ok = rows_a == rows_b || rows_a == 1 || rows_b == 1;
            let cols_ok = cols_a == cols_b || cols_a == 1 || cols_b == 1;
            if !rows_ok || !cols_ok || rows_a == 0 || cols_a == 0 || rows_b == 0 || cols_b == 0 {
                return Ok(Value::err("#N/A"));
            }
            let rows = rows_a.max(rows_b);
            let cols = cols_a.max(cols_b);
            if (rows as u64).saturating_mul(cols as u64) > MAX_RANGE_CELLS {
                return Err(LIMIT_ERROR.to_string());
            }
            // 不揃いな配列でも添字が範囲外にならないよう get で取り出す。
            let pick =
                |m: &[Vec<Value>], single_row: bool, single_col: bool, r: usize, c: usize| {
                    let rr = if single_row { 0 } else { r };
                    let cc = if single_col { 0 } else { c };
                    m.get(rr)
                        .and_then(|row| row.get(cc))
                        .cloned()
                        .unwrap_or_else(|| Value::err("#N/A"))
                };
            let mut out = Vec::with_capacity(rows);
            for r in 0..rows {
                let mut row = Vec::with_capacity(cols);
                for c in 0..cols {
                    let x = pick(ra, rows_a == 1, cols_a == 1, r, c);
                    let y = pick(rb, rows_b == 1, cols_b == 1, r, c);
                    row.push(scalar_op(&x, &y));
                }
                out.push(row);
            }
            Ok(Value::Range(out))
        }
        (Value::Range(ra), _) => Ok(Value::Range(
            ra.iter()
                .map(|row| row.iter().map(|v| scalar_op(v, b)).collect())
                .collect(),
        )),
        (_, Value::Range(rb)) => Ok(Value::Range(
            rb.iter()
                .map(|row| row.iter().map(|v| scalar_op(a, v)).collect())
                .collect(),
        )),
        _ => Ok(scalar_op(a, b)),
    }
}

/// 大文字小文字を無視するための単純な小文字化（完全な Unicode ケースフォールドは行わない）。
fn fold_char(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn eq_fold(a: &str, b: &str) -> bool {
    a.chars().map(fold_char).eq(b.chars().map(fold_char))
}

/// Excel のワイルドカード（`*` = 任意の文字列、`?` = 任意の 1 文字、`~` でエスケープ）
/// を含むか。
fn has_wildcard(s: &str) -> bool {
    s.contains('*') || s.contains('?') || s.contains('~')
}

enum WildTok {
    AnySeq,
    AnyOne,
    Ch(char),
}

/// コンパイル済みのワイルドカードパターン（大文字小文字を無視）。
struct Wildcard {
    toks: Vec<WildTok>,
}

impl Wildcard {
    fn compile(pattern: &str) -> Wildcard {
        let p: Vec<char> = pattern.chars().map(fold_char).collect();
        let mut toks = Vec::new();
        let mut i = 0usize;
        while i < p.len() {
            match p[i] {
                '~' if i + 1 < p.len() => {
                    toks.push(WildTok::Ch(p[i + 1]));
                    i += 2;
                }
                '*' => {
                    toks.push(WildTok::AnySeq);
                    i += 1;
                }
                '?' => {
                    toks.push(WildTok::AnyOne);
                    i += 1;
                }
                c => {
                    toks.push(WildTok::Ch(c));
                    i += 1;
                }
            }
        }
        Wildcard { toks }
    }

    /// この対象を照合するときのステップ数（予算計上用）。
    fn steps(&self, text: &str) -> u64 {
        (self.toks.len() as u64 + 1).saturating_mul(text.chars().count() as u64 + 1)
    }

    fn matches(&self, text: &str) -> bool {
        let t: Vec<char> = text.chars().map(fold_char).collect();
        let mut dp = vec![false; t.len() + 1];
        dp[0] = true;
        for tok in &self.toks {
            let mut next = vec![false; t.len() + 1];
            match tok {
                WildTok::AnySeq => {
                    let mut seen = false;
                    for j in 0..=t.len() {
                        if dp[j] {
                            seen = true;
                        }
                        next[j] = seen;
                    }
                }
                WildTok::AnyOne => {
                    next[1..].copy_from_slice(&dp[..t.len()]);
                }
                WildTok::Ch(c) => {
                    for j in 1..=t.len() {
                        next[j] = dp[j - 1] && t[j - 1] == *c;
                    }
                }
            }
            dp = next;
        }
        dp[t.len()]
    }
}

/// 検索値がテキストのワイルドカードならパターン照合、それ以外は通常の比較。
/// 検索値と候補 1 セルの比較コスト（文字列の長さを含むステップ数）。
fn compare_cost(lookup: &Value, candidate: &Value) -> u64 {
    let len = |v: &Value| match v.scalar() {
        Value::Text(t) => t.len() as u64,
        _ => 0,
    };
    1u64.saturating_add(len(lookup))
        .saturating_add(len(candidate))
}

fn lookup_matches(
    lookup: &Value,
    candidate: &Value,
    wildcard: Option<&Wildcard>,
    exact: bool,
) -> bool {
    if lookup.scalar().is_error() || candidate.scalar().is_error() {
        return false;
    }
    if let Some(w) = wildcard {
        return match (lookup.scalar(), candidate.scalar()) {
            (Value::Text(_), Value::Text(t)) => w.matches(t),
            _ => lookup_exact_eq(lookup, candidate),
        };
    }
    if exact {
        lookup_exact_eq(lookup, candidate)
    } else {
        compare_values(candidate, lookup) == 0
    }
}

/// 完全一致の検索用の比較（型強制をしない: 数値 1 と文字列 "1" は不一致）。
fn lookup_exact_eq(lookup: &Value, candidate: &Value) -> bool {
    match (lookup.scalar(), candidate.scalar()) {
        (Value::Number(a), Value::Number(b)) => a == b,
        (Value::Text(a), Value::Text(b)) => eq_fold(a, b),
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Empty, Value::Empty) => true,
        _ => false,
    }
}

fn compare_values(a: &Value, b: &Value) -> i32 {
    let a = a.scalar();
    let b = b.scalar();
    // エラーは文字列などと一致させない（`#N/A` と文字列 "#N/A" を区別する）。
    match (a, b) {
        (Value::Error(x), Value::Error(y)) => {
            return match display_code(x).cmp(display_code(y)) {
                std::cmp::Ordering::Less => -1,
                std::cmp::Ordering::Equal => 0,
                std::cmp::Ordering::Greater => 1,
            };
        }
        (Value::Error(_), _) => return -1,
        (_, Value::Error(_)) => return 1,
        _ => {}
    }
    if let (Value::Text(x), Value::Text(y)) = (a, b) {
        return match cmp_fold(x, y) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        };
    }
    if let (Ok(x), Ok(y)) = (a.to_number(), b.to_number()) {
        return if x < y {
            -1
        } else if x > y {
            1
        } else {
            0
        };
    }
    match cmp_fold(&a.to_text(), &b.to_text()) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

pub fn eval_formula(bytes: &[u8], sheet: Option<&str>, expression: &str) -> Result<String, Error> {
    let mut book = FormulaBook::open(bytes)?;
    let v = book.eval(sheet, expression).map_err(Error::Formula)?;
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
    fn evaluates_arrays_and_elementwise_ops() {
        assert_eq!(eval("=SUM({1,2;3,4})"), "10");
        assert_eq!(eval("=SUM({1,2}+1)"), "5");
        assert_eq!(eval("=SUM({1,2}+{10,20;30,40})"), "106");
        assert_eq!(eval("=SUM({1,2}*{2,3})"), "8");
        assert_eq!(eval("=ROWS({1,2;3,4})"), "2");
        assert_eq!(eval("=COLUMNS({1,2;3,4})"), "2");
        assert_eq!(eval("=INDEX({1,2;3,4},2,2)"), "4");
    }

    #[test]
    fn evaluates_3d_external_and_structured_refs() {
        assert_eq!(eval("=SUM(Data:Other!A1)"), "11");
        assert_eq!(eval("=SUM(Data:Other!A1:A3)"), "36");
        assert_eq!(eval("=SUM([Book1.xlsx]Data!A1)"), "#REF!");
        assert_eq!(eval("=SUM(Table1[Col])"), "#REF!");
    }

    #[test]
    fn matches_wildcards_and_full_row_or_column_index() {
        assert_eq!(eval("=MATCH(\"He*\",B1:B3,0)"), "1");
        assert_eq!(eval("=MATCH(\"W?rld\",B1:B3,0)"), "2");
        assert_eq!(eval("=VLOOKUP(\"W?rld\",B1:C3,1,FALSE)"), "World");
        assert_eq!(eval("=SUM(INDEX(A1:B3,0,1))"), "6");
        assert_eq!(eval("=INDEX(A1:B3,2,0)"), "2");
    }

    #[test]
    fn aggregates_follow_excel_range_semantics() {
        // 範囲内の文字列は無視し、直接の引数は数値に変換する。
        assert_eq!(eval("=SUM(B1:B2)"), "0");
        assert_eq!(eval("=COUNT(B1:B2)"), "0");
        assert_eq!(eval("=COUNTA(B1:B3)"), "2");
        assert_eq!(eval("=SUM(\"5\")"), "5");
        assert_eq!(eval("=COUNT(\"5\")"), "1");
        // Excel のエラーは値として返る（IFERROR で捕捉できる）。
        assert_eq!(eval("=SUM(1,\"a\")"), "#VALUE!");
        // 単一セル参照も範囲由来（types.xlsx の A1 は文字列 "02"）。
        let types = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/types.xlsx"
        ))
        .expect("fixture");
        assert_eq!(
            eval_formula(&types, Some("Types"), "=SUM(A1)").unwrap(),
            "0"
        );
        assert_eq!(
            eval_formula(&types, Some("Types"), "=SUM(A1:A2)").unwrap(),
            "2"
        );
    }

    #[test]
    fn range_errors_follow_excel_semantics() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/eval.xlsb"
        ))
        .expect("fixture");
        // E3 と E7 が #NAME?（E4=15, E8=0.08）。COUNT は数えるだけ。
        assert_eq!(
            eval_formula(&bytes, Some("Named Ranges"), "=COUNT(E3:E8)").unwrap(),
            "2"
        );
        // 範囲内のエラーは SUM で伝播するが、IFERROR が捕捉できる。
        assert_eq!(
            eval_formula(&bytes, Some("Named Ranges"), "=SUM(E2:E8)").unwrap(),
            "#NAME?"
        );
        assert_eq!(
            eval_formula(&bytes, Some("Named Ranges"), "=IFERROR(SUM(E2:E8),0)").unwrap(),
            "0"
        );
    }

    #[test]
    fn rejects_ragged_arrays_and_deep_nesting() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/eval.xlsx"
        ))
        .expect("fixture");
        assert!(eval_formula(&bytes, Some("Data"), "={1,2;3}").is_err());
        let deep = format!("{}1{}", "(".repeat(500), ")".repeat(500));
        assert!(eval_formula(&bytes, Some("Data"), &deep).is_err());
        // 形状が合わない配列同士は #N/A
        assert_eq!(eval("={1,2;3,4}+{1,2,3;4,5,6}"), "#N/A");
        // @ は配列の左上を返す
        assert_eq!(eval("=@{1,2}"), "1");
        // INDEX の負数は #VALUE!
        assert_eq!(eval("=SUM(INDEX(A1:B3,-1,1))"), "#VALUE!");
        // 巨大な範囲は展開せず評価制限エラー（Excel エラー値ではない）
        let err = eval_formula(&bytes, Some("Data"), "=SUM(A1:XFD1048576)").unwrap_err();
        assert!(
            err.to_string().contains("limit"),
            "unexpected error: {}",
            err
        );
        // 単項演算子の連鎖もトークン数上限で拒否する
        let unary = format!("{}1", "-".repeat(5000));
        assert!(eval_formula(&bytes, Some("Data"), &unary).is_err());
    }

    #[test]
    fn error_inspecting_functions_and_arrays() {
        // エラーを検査する関数はエラー引数で短絡しない
        assert_eq!(eval("=ISERROR(1/0)"), "TRUE");
        assert_eq!(eval("=ISNA(NA())"), "TRUE");
        assert_eq!(eval("=ISNUMBER(1)"), "TRUE");
        assert_eq!(eval("=ISTEXT(B1)"), "TRUE");
        assert_eq!(eval("=ISBLANK(Z99)"), "TRUE");
        // IFERROR は配列のエラー要素だけを置き換える
        assert_eq!(eval("=SUM(IFERROR({1,#N/A},0))"), "1");
        // INDEX は 1 セルでも参照を返すので、集計で文字列が無視される
        let types = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/types.xlsx"
        ))
        .expect("fixture");
        assert_eq!(
            eval_formula(&types, Some("Types"), "=SUM(INDEX(A1:A2,1))").unwrap(),
            "0"
        );
        // 非有限の結果は #NUM!
        assert_eq!(eval("=(-1)^0.5"), "#NUM!");
        assert_eq!(eval("=IFERROR((-1)^0.5,0)"), "0");
        // エラーと文字列は一致しない
        assert_eq!(eval("=#N/A=\"#N/A\""), "#N/A");
    }

    #[test]
    fn date_boundaries() {
        assert_eq!(eval("=DATE(9999,12,31)"), "2958465");
        assert_eq!(eval("=DATE(9999,12,32)"), "#NUM!");
        assert_eq!(eval("=YEAR(DATE(9999,12,31)+0.5)"), "9999");
        assert_eq!(eval("=YEAR(DATE(1e15,1,1))"), "#NUM!");
    }

    #[test]
    fn detects_cyclic_defined_names() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/eval.xlsx"
        ))
        .expect("fixture");
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.names.insert("LOOP".to_string(), "=LOOP".to_string());
        let v = book.eval(Some("Data"), "=LOOP").unwrap();
        // 公開境界では通常の #REF! に正規化される
        assert!(matches!(&v, Value::Error(e) if e == "#REF!"));
        assert_eq!(v.to_display(), "#REF!");
    }

    #[test]
    fn handles_dates_like_excel() {
        assert_eq!(eval("=DATE(1900,1,1)"), "1");
        assert_eq!(eval("=DATE(1900,2,28)"), "59");
        assert_eq!(eval("=DATE(1900,2,29)"), "60");
        assert_eq!(eval("=DATE(1900,3,1)"), "61");
        assert_eq!(eval("=DAY(60)"), "29");
        assert_eq!(eval("=MONTH(60)"), "2");
        assert_eq!(eval("=YEAR(DATE(24,1,1))"), "1924");
        assert_eq!(eval("=DAY(-1)"), "#NUM!");
    }

    #[test]
    fn resolves_formula_cells_at_absolute_positions() {
        // 数式の範囲が C1 から始まっても、セル位置は絶対座標で引く。
        assert_eq!(eval("=C1"), "3");
        assert_eq!(eval("=D1"), "1x");
        assert_eq!(eval("=B3"), "");
    }

    #[test]
    fn implicit_intersection_uses_formula_anchor() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/eval.xlsx"
        ))
        .expect("fixture");
        let mut book = FormulaBook::open(&bytes).unwrap();
        let ast = Parser::new(lex("@A1:A3").unwrap()).parse().unwrap();
        book.anchor = Some((1, 0)); // A2
        assert_eq!(book.eval_node(&ast, "data").unwrap().to_display(), "2");
        // 1 行 1 列以外の 2 次元範囲は暗黙的交差できない
        let block_ast = Parser::new(lex("@A1:B3").unwrap()).parse().unwrap();
        book.anchor = Some((0, 0));
        assert!(matches!(
            book.eval_node(&block_ast, "data").unwrap(),
            Value::Error(e) if e == "#VALUE!"
        ));
        // 1 行の範囲は列で交差する（B 列なら B1）
        let row_ast = Parser::new(lex("@A1:C1").unwrap()).parse().unwrap();
        book.anchor = Some((4, 1)); // B5
        assert_eq!(
            book.eval_node(&row_ast, "data").unwrap().to_display(),
            "Hello"
        );
    }

    #[test]
    fn limits_and_error_propagation_through_references() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/eval.xlsx"
        ))
        .expect("fixture");
        // 上限未満の長い二項連鎖は評価できる（深さの上限は 256）
        let chain = format!("={}", vec!["1"; 200].join("+"));
        assert_eq!(eval_formula(&bytes, Some("Data"), &chain).unwrap(), "200");
        // 複数範囲の合算で累積予算を超えると評価制限エラー（IFERROR でも COUNT でも捕捉されない）
        for expr in [
            "=SUM(A1:XFD1000,A1:XFD1000)",
            "=COUNT(A1:XFD1000,A1:XFD1000)",
            "=IFERROR(SUM(A1:XFD1000,A1:XFD1000),0)",
        ] {
            let err = eval_formula(&bytes, Some("Data"), expr).unwrap_err();
            assert!(
                err.to_string().contains("limit"),
                "unexpected error for {}: {}",
                expr,
                err
            );
        }
        // 同じ FormulaBook で制限エラーの後も通常の評価ができる
        let mut book = FormulaBook::open(&bytes).unwrap();
        assert!(book
            .eval(Some("Data"), "=SUM(A1:XFD1000,A1:XFD1000)")
            .is_err());
        assert_eq!(book.eval(Some("Data"), "=1+1").unwrap().to_display(), "2");
        // 数式セルが範囲を返しても、キャッシュにはスカラー（左上）だけを保存する
        let mut book = FormulaBook::open(&bytes).unwrap();
        {
            let model = book.sheets.get_mut("data").unwrap();
            model.formulas.insert((3, 0), "A1:A2".to_string()); // A4 = A1:A2
            model.cells.remove(&(3, 0));
        }
        assert_eq!(book.eval(Some("Data"), "=A4+1").unwrap().to_display(), "2");
        assert!(matches!(
            book.cache.get(&("data".to_string(), 3, 0)),
            Some(v) if !matches!(v, Value::Range(_))
        ));
    }

    #[test]
    fn array_iferror_and_lookup_error_rules() {
        // 同形配列の代替値は位置ごとに使う
        assert_eq!(eval("=SUM(IFERROR({#N/A,1/0},{10,20}))"), "30");
        // スカラーの代替値は全要素に適用
        assert_eq!(eval("=SUM(IFERROR({#N/A,1/0},5))"), "10");
        // INDEX の第 1 引数がエラーなら伝播
        assert_eq!(eval("=INDEX(NA(),2)"), "#N/A");
        let types = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/types.xlsx"
        ))
        .expect("fixture");
        // 単一セル参照でも出自を保つ（A1 は文字列 "02"）
        assert_eq!(
            eval_formula(&types, Some("Types"), "=SUM(INDEX(A1,1))").unwrap(),
            "0"
        );
        // 近似一致でも範囲内のエラーは候補にしない
        assert_eq!(eval("=MATCH(\"z\",{\"a\",#N/A},1)"), "1");
        assert_eq!(eval("=MATCH(\"z\",{#N/A,\"b\"},1)"), "2");
        // 検索値そのもののエラーは伝播
        assert_eq!(eval("=MATCH(#N/A,{\"a\",\"b\"},0)"), "#N/A");
        assert_eq!(eval("=VLOOKUP(\"a\",{#N/A,1;\"a\",2},2,FALSE)"), "2");
        assert_eq!(eval("=VLOOKUP(\"a\",{#N/A,1;\"a\",2},2,TRUE)"), "2");
    }

    #[test]
    fn rejects_oversized_dates_and_non_finite_literals() {
        assert_eq!(eval("=DATE(10000,0,1)"), "#NUM!");
        assert_eq!(eval("=ABS(1e999)"), "#NUM!");
        assert_eq!(eval("=MIN(1e999)"), "#NUM!");
    }

    #[test]
    fn cumulative_budget_uses_legal_ranges_and_skips_unused_flatten() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/eval.xlsx"
        ))
        .expect("fixture");
        // 個別には合法な範囲を並べて累積超過させる（テスト用に予算を小さく設定）。
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.max_eval_cells = 20;
        // 範囲 3 セル ×2 + 平坦化 6 = 12 ≤ 20
        assert_eq!(
            book.eval(Some("Data"), "=SUM(A1:A3,A1:A3)")
                .unwrap()
                .to_display(),
            "12"
        );
        // 範囲 3 ×4 + 平坦化 12 = 24 > 20
        let err = book
            .eval(Some("Data"), "=SUM(A1:A3,A1:A3,A1:A3,A1:A3)")
            .unwrap_err();
        assert!(err.contains("limit"), "unexpected error: {}", err);
        // 平坦化を使わない関数は平坦化分を課金しない:
        // 範囲 20 + 演算結果 20 = 40 ≤ 45（平坦化 20 を足すと 60 > 45 で失敗する）
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.max_eval_cells = 45;
        assert_eq!(
            book.eval(Some("Data"), "=ROWS(A1:B10+1)")
                .unwrap()
                .to_display(),
            "10"
        );
    }

    #[test]
    fn limit_errors_propagate_through_cells_and_names() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/eval.xlsx"
        ))
        .expect("fixture");
        let huge = format!("={}", vec!["1"; 5000].join("+"));
        let mut book = FormulaBook::open(&bytes).unwrap();
        {
            let model = book.sheets.get_mut("data").unwrap();
            model.formulas.insert((3, 0), huge.clone()); // A4
            model.cells.remove(&(3, 0));
        }
        book.names.insert("BIG".to_string(), huge);
        for expr in [
            "=A4",
            "=IFERROR(A4,0)",
            "=BIG",
            "=IFERROR(BIG,0)",
            "=COUNT(A4)",
        ] {
            let err = book.eval(Some("Data"), expr).unwrap_err();
            assert!(
                err.contains("limit"),
                "unexpected error for {}: {}",
                expr,
                err
            );
        }
        // 制限エラーはキャッシュされず、同じブックで再評価できる
        assert!(!book.cache.contains_key(&("data".to_string(), 3, 0)));
        assert_eq!(book.eval(Some("Data"), "=1+1").unwrap().to_display(), "2");
    }

    #[test]
    fn iferror_index_and_vlookup_edge_cases() {
        // 1x1 の INDEX 代替値はスカラーとして扱う
        assert_eq!(eval("=SUM(IFERROR({#N/A,3},INDEX({10},1)))"), "13");
        // INDEX のリテラルは参照扱いしない（"02" は数値変換される）
        assert_eq!(eval("=SUM(INDEX(\"02\",1))"), "2");
        // 第 1 引数エラーは行番号のエラーより優先
        assert_eq!(eval("=INDEX(NA(),1/0)"), "#N/A");
        // 近似一致（完全一致なし）でもエラー候補を飛ばす
        assert_eq!(eval("=VLOOKUP(\"z\",{\"a\",1;#N/A,2},2,TRUE)"), "1");
        // VALUE の非有限も #NUM!
        assert_eq!(eval("=IFERROR(VALUE(\"1e999\"),0)"), "0");
        assert_eq!(eval("=VALUE(\"1e999\")"), "#NUM!");
    }

    #[test]
    fn match_error_priority_and_defined_name_provenance() {
        // 第 2 引数そのもののエラーは第 3 引数の変換より先に返す
        assert_eq!(eval("=MATCH(1,NA(),1/0)"), "#N/A");
        // 定義名が定数なら参照扱いしない（"02" は数値に変換される）
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/eval.xlsx"
        ))
        .expect("fixture");
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.names
            .insert("TEXTCONST".to_string(), "\"02\"".to_string());
        assert_eq!(
            book.eval(Some("Data"), "=SUM(INDEX(TextConst,1))")
                .unwrap()
                .to_display(),
            "2"
        );
        // 参照に解決される定義名は参照扱い（範囲内の文字列は無視）
        assert_eq!(
            book.eval(Some("Data"), "=SUM(INDEX(MyRange,1))")
                .unwrap()
                .to_display(),
            "1"
        );
    }

    #[test]
    fn token_limit_boundary_and_iferror_shape_mismatch() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/eval.xlsx"
        ))
        .expect("fixture");
        // 4096 トークン（SUM + 2047 引数）は通り、4098 トークンは上限超過
        let ok = format!("=SUM({})", vec!["1"; 2047].join(","));
        assert_eq!(eval_formula(&bytes, Some("Data"), &ok).unwrap(), "2047");
        let too_many = format!("=SUM({})", vec!["1"; 2048].join(","));
        let err = eval_formula(&bytes, Some("Data"), &too_many).unwrap_err();
        assert!(err.to_string().contains("limit"), "{}", err);
        // 形状不一致の IFERROR は結果を作らないので追加の予算を要求しない
        // （引数の評価で 2 + 3 = 5、結果を作るなら +2 で 7 になる予算 6 で確認）
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.max_eval_cells = 6;
        assert_eq!(
            book.eval(Some("Data"), "=IFERROR({#N/A,1},{1,2,3})")
                .unwrap()
                .to_display(),
            "#N/A"
        );
    }

    #[test]
    fn long_defined_name_alias_chain_keeps_provenance() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/eval.xlsx"
        ))
        .expect("fixture");
        let mut book = FormulaBook::open(&bytes).unwrap();
        // セル番地と衝突しない名前で 10 段の別名チェーンを作る（末端は B1 = "Hello"）。
        book.names
            .insert("_ALIAS9".to_string(), "Data!$B$1".to_string());
        for i in (0..9).rev() {
            book.names
                .insert(format!("_ALIAS{}", i), format!("=_ALIAS{}", i + 1));
        }
        // 値の評価は末端まで解決できる。
        assert_eq!(
            book.eval(Some("Data"), "=_Alias0").unwrap().to_display(),
            "Hello"
        );
        // 参照に解決されるので集計では文字列が無視される。
        assert_eq!(
            book.eval(Some("Data"), "=SUM(INDEX(_Alias0,1))")
                .unwrap()
                .to_display(),
            "0"
        );
    }

    #[test]
    fn lex_allows_trailing_whitespace_at_token_limit() {
        // 4096 トークン（SUM + 2047 引数）ちょうどに末尾空白を付けても通る。
        let at_limit = format!("SUM({})   ", vec!["1"; 2047].join(","));
        assert!(lex(&at_limit).is_ok());
        // 4097 トークン（1 つ多い）は上限超過。
        let over = format!("SUM({})", vec!["1"; 2048].join(","));
        let err = lex(&over).unwrap_err();
        assert!(err.contains("limit"), "{}", err);
    }

    #[test]
    fn text_function_formats_numbers_dates_and_text() {
        assert_eq!(eval("=TEXT(1234.5,\"#,##0.00\")"), "1,234.50");
        assert_eq!(eval("=TEXT(2,\"00\")"), "02");
        assert_eq!(eval("=TEXT(0.5,\"0%\")"), "50%");
        assert_eq!(eval("=TEXT(45306,\"yyyy/mm/dd\")"), "2024/01/15");
        assert_eq!(eval("=TEXT(0.5,\"h:mm\")"), "12:00");
        assert_eq!(eval("=TEXT(-1234.5,\"#,##0.00;(#,##0.00)\")"), "(1,234.50)");
        assert_eq!(eval("=TEXT(\"abc\",\"@!\")"), "abc!");
        assert_eq!(eval("=TEXT(1234.5,\"$#,##0.00\")"), "$1,234.50");
    }

    #[test]
    fn conditional_aggregates() {
        assert_eq!(eval("=SUMIF(A1:A3,\">1\")"), "5");
        assert_eq!(eval("=COUNTIF(B1:B2,\"*o*\")"), "2");
        assert_eq!(eval("=SUMIFS(A1:A3,A1:A3,\">1\",B1:B3,\"<>World\")"), "3");
        assert_eq!(eval("=AVERAGEIF(A1:A3,\">1\")"), "2.5");
        assert_eq!(eval("=COUNTIFS(A1:A3,\">=2\",B1:B3,\"<>World\")"), "1");
        assert_eq!(eval("=AVERAGEIFS(A1:A3,A1:A3,\">=2\")"), "2.5");
    }

    #[test]
    fn logical_and_choice_functions() {
        assert_eq!(eval("=IFNA(NA(),5)"), "5");
        assert_eq!(eval("=IFNA(1/0,5)"), "#DIV/0!");
        assert_eq!(eval("=IFS(A1>5,\"big\",A1>0,\"small\")"), "small");
        assert_eq!(eval("=IFS(A1<0,\"neg\")"), "#N/A");
        assert_eq!(eval("=SWITCH(2,1,\"one\",2,\"two\",\"other\")"), "two");
        assert_eq!(eval("=SWITCH(9,1,\"one\",2,\"two\",\"other\")"), "other");
        assert_eq!(eval("=CHOOSE(2,\"a\",\"b\",\"c\")"), "b");
        assert_eq!(eval("=CHOOSE(9,\"a\")"), "#VALUE!");
    }

    #[test]
    fn date_and_time_functions() {
        assert_eq!(eval("=TIME(12,30,0)"), "0.5208333333333334");
        assert_eq!(eval("=HOUR(0.5)"), "12");
        assert_eq!(eval("=MINUTE(0.5208333333333334)"), "30");
        assert_eq!(eval("=SECOND(0.5000115740740741)"), "1");
        assert_eq!(eval("=WEEKDAY(DATE(2024,1,15))"), "2");
        assert_eq!(eval("=WEEKDAY(DATE(2024,1,15),2)"), "1");
        assert_eq!(eval("=WEEKDAY(DATE(2024,1,15),3)"), "0");
        assert_eq!(eval("=TIME(-1,0,0)"), "#NUM!");
        // TODAY は 1970 年以降のシリアル値を返す
        assert!(eval("=TODAY()").parse::<f64>().unwrap() > 25569.0);
    }

    #[test]
    fn text_search_and_concat_functions() {
        assert_eq!(eval("=CONCAT(\"a\",\"b\",1)"), "ab1");
        assert_eq!(eval("=CONCAT(A1:A3)"), "123");
        assert_eq!(eval("=TEXTJOIN(\"-\",TRUE,\"a\",\"\",\"b\")"), "a-b");
        assert_eq!(eval("=TEXTJOIN(\"-\",FALSE,\"a\",\"\",\"b\")"), "a--b");
        assert_eq!(eval("=FIND(\"l\",B1)"), "3");
        assert_eq!(eval("=FIND(\"L\",B1)"), "#VALUE!");
        assert_eq!(eval("=SEARCH(\"w*\",B2)"), "1");
        assert_eq!(eval("=SEARCH(\"rl\",B2)"), "3");
        assert_eq!(eval("=SEARCH(\"o?\",B2)"), "2");
        assert_eq!(eval("=SEARCH(\"*rl\",B2)"), "1");
        assert_eq!(eval("=EXACT(\"a\",\"A\")"), "FALSE");
        assert_eq!(eval("=EXACT(\"a\",\"a\")"), "TRUE");
    }

    #[test]
    fn lookup_and_reference_functions() {
        assert_eq!(eval("=HLOOKUP(1,A1:B3,2,FALSE)"), "2");
        assert_eq!(eval("=ROW(A5)"), "5");
        assert_eq!(eval("=COLUMN(C1)"), "3");
        // ROW()/COLUMN() は数式セルの位置（アンカー）を返す
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/eval.xlsx"
        ))
        .expect("fixture");
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.anchor = Some((4, 2)); // C5
        let ast = Parser::new(lex("ROW()").unwrap()).parse().unwrap();
        assert_eq!(book.eval_node(&ast, "data").unwrap().to_display(), "5");
        let ast = Parser::new(lex("COLUMN()").unwrap()).parse().unwrap();
        assert_eq!(book.eval_node(&ast, "data").unwrap().to_display(), "3");
    }

    #[test]
    fn statistics_and_math_functions() {
        assert_eq!(eval("=MEDIAN(A1:A3)"), "2");
        assert_eq!(eval("=STDEV(A1:A3)"), "1");
        assert_eq!(eval("=VAR.P(A1:A3)"), "0.6666666666666666");
        assert_eq!(eval("=PRODUCT(A1:A3)"), "6");
        assert_eq!(eval("=SUMPRODUCT(A1:A3,A1:A3)"), "14");
        assert_eq!(eval("=COUNTBLANK(A1:B3)"), "1");
        assert_eq!(eval("=TRUNC(1.9)"), "1");
        assert_eq!(eval("=TRUNC(-1.9)"), "-1");
        assert_eq!(eval("=SIGN(-3)"), "-1");
        assert_eq!(eval("=EXP(0)"), "1");
        assert_eq!(eval("=LN(1)"), "0");
        assert_eq!(eval("=LN(0)"), "#NUM!");
        assert_eq!(eval("=LOG(8,2)"), "3");
        assert_eq!(eval("=LOG10(100)"), "2");
        assert_eq!(eval("=STDEV(1)"), "#DIV/0!");
    }

    #[test]
    fn reference_operators_union_and_intersection() {
        // 和集合（括弧内のカンマ）
        assert_eq!(eval("=SUM((A1:A3,C1:C3))"), "15");
        assert_eq!(eval("=SUM((A1:A3,C1:C3),10)"), "25");
        assert_eq!(eval("=COUNT((A1:A3,B1:B2))"), "3");
        // 交差（空白区切りの参照）
        assert_eq!(eval("=SUM(A1:C3 B1:B3)"), "0");
        assert_eq!(eval("=SUM(A:A A1:A3)"), "6");
        assert_eq!(eval("=A1:A3 C1:C3"), "#NULL!");
        assert_eq!(eval("=Data!A1:A3 Other!A1:A2"), "#NULL!");
        // 複数エリアの名前定義（トップレベルのカンマ）
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/eval.xlsx"
        ))
        .expect("fixture");
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.names.insert(
            "MULTI".to_string(),
            "Data!$A$1:$A$3,Data!$C$1:$C$3".to_string(),
        );
        assert_eq!(
            book.eval(Some("Data"), "=SUM(MULTI)").unwrap().to_display(),
            "15"
        );
        // 和集合は連結した 1 つの範囲になるため、INDEX は先頭セルを返す
        assert_eq!(
            book.eval(Some("Data"), "=SUM(INDEX(MULTI,1))")
                .unwrap()
                .to_display(),
            "1"
        );
    }

    #[test]
    fn review_fixes_for_text_concat_and_search() {
        assert_eq!(eval("=TEXT(1.2,\"0.0#\")"), "1.2");
        assert_eq!(eval("=TEXT(1.25,\"0.0#\")"), "1.25");
        assert_eq!(eval("=TEXT(0.5/24,\"mm:ss\")"), "30:00");
        assert_eq!(eval("=TEXT(1E20,\"yyyy\")"), "#NUM!");
        assert_eq!(eval("=CONCAT(NA())"), "#N/A");
        assert_eq!(eval("=TEXTJOIN(\"-\",TRUE,NA())"), "#N/A");
        // 結果が 32,767 文字を超えたら #VALUE!
        let long = Value::Text("a".repeat(20_000));
        let err = concat_values(&[long.clone(), long], None).unwrap_err();
        assert_eq!(err, "#VALUE!");
        assert_eq!(eval("=SEARCH(\"o?\",B2)"), "2");
    }

    #[test]
    fn review_fixes_for_reference_operators_and_conditionals() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/eval.xlsx"
        ))
        .expect("fixture");
        // 和集合は参照だけを受け付ける
        assert!(eval_formula(&bytes, Some("Data"), "=SUM((A1,2))").is_err());
        // 括弧付きの交差、交差の連鎖
        assert_eq!(eval("=SUM(A1:A3 (A2:A4))"), "5");
        assert_eq!(eval("=SUM(A1:A4 A2:A4 A3:A4)"), "3");
        // 不揃いな和集合でも実際のセル数で課金する
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.max_eval_cells = 20;
        assert!(book.eval(Some("Data"), "=(A1,B1:Z1)+1").is_err());
        // 条件集計の形状検証・対象範囲の展開・条件エラー伝播
        assert_eq!(eval("=COUNTIFS(A1:A3,\">0\",B1:B2,\"x\")"), "#VALUE!");
        assert_eq!(eval("=SUMIF(A1:A3,\">0\",C1)"), "9");
        assert_eq!(eval("=COUNTIF(A1:A3,NA())"), "#N/A");
        // SUMPRODUCT の形状検証
        assert_eq!(eval("=SUMPRODUCT({1,2},{3;4})"), "#VALUE!");
    }

    #[test]
    fn review_fixes_for_arrays_dates_and_misc() {
        assert_eq!(eval("=SUM(IFNA({1,#N/A},0))"), "1");
        assert_eq!(eval("=SUM(IFNA({#N/A,2},0))"), "2");
        // Excel のシリアル規則（シリアル 1 = 日曜）と負の引数を含む TIME
        assert_eq!(eval("=WEEKDAY(1)"), "1");
        assert_eq!(eval("=TIME(1,-30,0)"), "0.020833333333333332");
        assert_eq!(eval("=HOUR(\"6:30\")"), "6");
        assert_eq!(eval("=MINUTE(\"6:30\")"), "30");
        // ROW/COLUMN は定義名も解決し、存在しないシートは #REF!
        assert_eq!(eval("=ROW(MyRange)"), "1");
        assert_eq!(eval("=ROW(Missing!A1)"), "#REF!");
        // HLOOKUP の既定の近似一致と行番号の検証
        assert_eq!(eval("=HLOOKUP(1,A1:B3,2)"), "2");
        assert_eq!(eval("=HLOOKUP(1,A1:B3,0)"), "#VALUE!");
        // 非有限の数値テキストを数値として扱わない
        assert_eq!(eval("=MEDIAN(\"NaN\",1)"), "#VALUE!");
        // 桁あふれしない標準偏差
        assert_ne!(eval("=STDEV.S(1E160,-1E160)"), "#NUM!");
        // IFS / SWITCH は未選択の枝を評価しない
        assert_eq!(eval("=IFS(TRUE,1,TRUE,SUM(A1:XFD1000,A1:XFD1000))"), "1");
        assert_eq!(
            eval("=SWITCH(1,1,\"ok\",2,SUM(A1:XFD1000,A1:XFD1000))"),
            "ok"
        );
    }

    #[test]
    fn review_round2_fixes() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/eval.xlsx"
        ))
        .expect("fixture");
        // SEARCH の start_num（開始位置より後ろだけを対象にする）
        assert_eq!(eval("=SEARCH(\"*b\",\"ab\",2)"), "2");
        // 参照演算子の優先順位（算術より高い）
        assert_eq!(eval("=A1,B1+1"), "2");
        assert_eq!(eval("=A1:A3 A2:A3%"), "0.02");
        assert_eq!(eval("=A1 (A1)"), "1");
        assert!(eval_formula(&bytes, Some("Data"), "=A1 (2)").is_err());
        // 定義名が定数なら和集合に含めない
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.names.insert("CONSTNAME".to_string(), "2".to_string());
        assert_eq!(
            book.eval(Some("Data"), "=SUM((A1,CONSTNAME))")
                .unwrap()
                .to_display(),
            "#VALUE!"
        );
        // SUMIF の対象範囲は定義名・全列参照でも展開する
        book.names
            .insert("TARGET".to_string(), "Data!$C$1".to_string());
        assert_eq!(
            book.eval(Some("Data"), "=SUMIF(A1:A3,\">0\",TARGET)")
                .unwrap()
                .to_display(),
            "9"
        );
        assert_eq!(eval("=SUMIF(A1:A3,\">0\",C:C)"), "9");
        // 不揃いな形状の不一致を検出
        assert_eq!(eval("=SUMPRODUCT((A1,B1:C1),(A2:B2,C2))"), "#VALUE!");
        // TEXTJOIN の区切り引数のエラー
        assert_eq!(eval("=TEXTJOIN(NA(),TRUE,\"a\",\"b\")"), "#N/A");
        // HLOOKUP は表の左上がエラーでも選択できる
        assert_eq!(eval("=HLOOKUP(2,{#N/A,2;10,20},2,FALSE)"), "20");
        // HLOOKUP の既定は近似一致（完全一致なしのキー）
        assert_eq!(eval("=HLOOKUP(2,A1:B3,2)"), "2");
        // TEXT の細かい書式
        assert_eq!(eval("=TEXT(0,\"#\")"), "");
        assert_eq!(eval("=TEXT(45306,\"mm\")"), "01");
        assert_eq!(eval("=TEXT(2958465.999999,\"yyyy/mm/dd\")"), "#NUM!");
        // 時刻書式でない数値文字列は数値として扱う
        assert_eq!(eval("=HOUR(\"0.5\")"), "12");
        // 交差・シートエラーの区別
        assert_eq!(eval("=ROW(A1 B1)"), "#NULL!");
        assert_eq!(eval("=ROW(Missing!A1 B1)"), "#REF!");
        // 大文字小文字の正規化が左右対称
        assert_eq!(eval("=SEARCH(\"İ\",\"İ\")"), "1");
        // IFNA は #N/A 以外を保持し、配列の代替値にも対応
        assert_eq!(eval("=IFNA(1/0,5)"), "#DIV/0!");
        assert_eq!(eval("=SUM(IFNA({#N/A,1},{10,20}))"), "11");
        // 不揃い和集合の予算境界: 範囲 B1:B2(2) + 参照解決(2) + 和集合(3) + 結果(3) = 10
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.max_eval_cells = 9;
        assert!(book.eval(Some("Data"), "=(A1,B1:B2)+1").is_err());
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.max_eval_cells = 10;
        let r = book.eval(Some("Data"), "=(A1,B1:B2)+1");
        assert!(r.is_ok(), "unexpected: {:?}", r.err());
        // TEXTJOIN の区切り込み 32,767 / 32,768 文字の境界
        let ok_len = 32_767 - 1; // 区切り 1 文字 + 中身 ok_len
        let ok = concat_values(
            &[
                Value::Text("a".repeat(ok_len / 2)),
                Value::Text("b".repeat(ok_len - ok_len / 2)),
            ],
            Some(("-", true)),
        )
        .unwrap();
        match ok {
            Value::Text(t) => assert_eq!(t.chars().count(), 32_767),
            _ => panic!("expected text"),
        }
        let over = concat_values(
            &[
                Value::Text("a".repeat(ok_len / 2 + 1)),
                Value::Text("b".repeat(ok_len - ok_len / 2)),
            ],
            Some(("-", true)),
        )
        .unwrap_err();
        assert_eq!(over, "#VALUE!");
        // STDEV は数値として許容誤差で比較
        let stdev: f64 = eval("=STDEV.S(1E160,-1E160)").parse().unwrap();
        let expected = 1.4142135623730951e160;
        assert!((stdev - expected).abs() / expected < 1e-12);
    }

    #[test]
    fn review_round3_fixes() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/eval.xlsx"
        ))
        .expect("fixture");
        // 演算子付きワイルドカード条件（= と <> で演算子を除いた部分を照合する）
        assert_eq!(eval("=COUNTIF(B1:B2,\"=*o*\")"), "2");
        assert_eq!(eval("=COUNTIF(B1:B2,\"<>*o*\")"), "0");
        // 全行参照（2:2, $2:$2, シート修飾）
        assert_eq!(eval("=ROW(2:2)"), "2");
        assert_eq!(eval("=ROW($2:$2)"), "2");
        assert_eq!(eval("=ROW(Data!2:2)"), "2");
        assert_eq!(eval("=SUMIF(A1:C1,\">0\",2:2)"), "8");
        assert_eq!(eval("=SUM(Sheet2!2:2)"), "#REF!");
        // 全列参照の空白を数える条件は未使用セルも空白として数える
        assert_eq!(eval("=COUNTBLANK(A:A)"), "1048573");
        assert_eq!(eval("=COUNTIF(A:A,\"\")"), "1048573");
        assert_eq!(eval("=COUNTIF(A:A,\"=\")"), "1048573");
        // 論理セル数が予算を超える場合は評価制限エラー
        for expr in ["=COUNTBLANK(A:A)", "=COUNTIF(A:A,\"\")"] {
            let mut book = FormulaBook::open(&bytes).unwrap();
            book.max_eval_cells = 1000;
            assert!(book.eval(Some("Data"), expr).is_err(), "{}", expr);
        }
        // 全行参照の COUNTBLANK は未使用の列も空白として数える
        assert_eq!(eval("=COUNTBLANK(2:2)"), "16373");
        // 空白に一致しない条件は従来どおり切り詰めて集計できる
        assert_eq!(eval("=COUNTIF(A:A,\">0\")"), "3");
        assert_eq!(eval("=COUNTBLANK(A1:A3)"), "0");
        // 無効参照は重なり無しより優先する
        assert_eq!(eval("=ROW((A1 B1) Missing!C1)"), "#REF!");
        assert_eq!(eval("=ROW(A1 Missing!C1)"), "#REF!");
        assert_eq!(eval("=ROW(Missing!A1 B1)"), "#REF!");
        // ROW(#REF!) は引数のエラーを伝播する
        assert_eq!(eval("=ROW(#REF!)"), "#REF!");
        // 和集合は参照先セルのエラー値を範囲の要素として保持する
        assert_eq!(eval("=COUNT((A1,F2))"), "1");
        assert_eq!(eval("=SUM((A1,F2))"), "#N/A");
        // 交差の右辺に置ける定義名
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.names
            .insert("_TARGET".to_string(), "Data!$A$1".to_string());
        assert_eq!(
            book.eval(Some("Data"), "=A1 _TARGET").unwrap().to_display(),
            "1"
        );
        // 交差の深さ上限と、定義名の連鎖による制限エラー
        let chain = vec!["A1"; MAX_FORMULA_DEPTH + 10].join(" ");
        let mut book = FormulaBook::open(&bytes).unwrap();
        assert!(book.eval(Some("Data"), &format!("={}", chain)).is_err());
        let mut book = FormulaBook::open(&bytes).unwrap();
        for k in 0..MAX_FORMULA_DEPTH + 10 {
            book.names
                .insert(format!("_N{}", k), format!("_N{}", k + 1));
        }
        book.names.insert(
            format!("_N{}", MAX_FORMULA_DEPTH + 10),
            "Data!$A$1".to_string(),
        );
        assert!(
            book.eval(Some("Data"), "=SUM((_N0,B1))").is_err(),
            "name chain should hit the limit"
        );
        // TEXT の小数秒と先頭の小数点
        assert_eq!(eval("=TEXT(TIME(0,0,1),\"ss.000\")"), "01.000");
        assert_eq!(eval("=TEXT(0.5,\"h:mm:ss.00\")"), "12:00:00.00");
        assert_eq!(eval("=TEXT(0.5,\".00\")"), ".50");
        // TEXT の @ 置換の長さ上限（32,767 / 32,768 文字）
        match text_format(&Value::Text("a".repeat(32_767)), "@").unwrap() {
            Value::Text(t) => assert_eq!(t.chars().count(), 32_767),
            other => panic!("unexpected {:?}", other),
        }
        assert_eq!(
            text_format(&Value::Text("a".repeat(32_768)), "@")
                .unwrap()
                .to_display(),
            "#VALUE!"
        );
        // HLOOKUP / VLOOKUP の単一セル表と型の扱い
        assert_eq!(eval("=HLOOKUP(1,A1,1,FALSE)"), "1");
        assert_eq!(eval("=VLOOKUP(1,A1,1,FALSE)"), "1");
        assert_eq!(eval("=HLOOKUP(1,{\"1\";9},2,FALSE)"), "#N/A");
        assert_eq!(eval("=VLOOKUP(1,{\"1\",9},2,FALSE)"), "#N/A");
        // 大小文字の折り畳みが MATCH の完全一致とワイルドカードで揃う
        assert_eq!(eval("=MATCH(\"İ\",{\"i\"},0)"), "1");
        assert_eq!(eval("=MATCH(\"İ*\",{\"i\"},0)"), "1");
        // 時刻の合計が非有限になる入力は拒否する
        assert_eq!(eval("=HOUR(\"1e308:00\")"), "#VALUE!");
        // FIND / SEARCH の累計予算
        let hay = "a".repeat(100) + "b";
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.max_eval_cells = 101;
        assert!(book
            .eval(Some("Data"), &format!("=FIND(\"b\",\"{}\")", hay))
            .is_err());
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.max_eval_cells = 102;
        assert_eq!(
            book.eval(Some("Data"), &format!("=FIND(\"b\",\"{}\")", hay))
                .unwrap()
                .to_display(),
            "101"
        );
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.max_eval_cells = 305;
        assert!(book
            .eval(Some("Data"), &format!("=SEARCH(\"b\",\"{}\")", hay))
            .is_err());
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.max_eval_cells = 306;
        assert_eq!(
            book.eval(Some("Data"), &format!("=SEARCH(\"b\",\"{}\")", hay))
                .unwrap()
                .to_display(),
            "101"
        );
    }

    #[test]
    fn review_round4_fixes() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/eval.xlsx"
        ))
        .expect("fixture");
        // TEXT の小数秒（非ゼロ・繰り上がり・過大桁）
        assert_eq!(eval("=TEXT(1.234/86400,\"ss.000\")"), "01.234");
        assert_eq!(eval("=TEXT(59.9999/86400,\"ss.000\")"), "00.000");
        let long = format!("=TEXT(0.5,\"ss.{}\")", "0".repeat(64));
        assert_eq!(eval(&long), format!("00.{}", "0".repeat(64)));
        // 定義名の交差が指数的に増えない（解決結果を再利用する）
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.names
            .insert("_X0".to_string(), "Data!$A$1".to_string());
        for k in 1..=30 {
            book.names
                .insert(format!("_X{}", k), format!("_X{} _X{}", k - 1, k - 1));
        }
        assert_eq!(
            book.eval(Some("Data"), "=ROW(_X30)").unwrap().to_display(),
            "1"
        );
        // 入れ子の和集合と、複数エリアの定義名
        assert_eq!(eval("=SUM((A1,(A2,A3)))"), "6");
        assert_eq!(eval("=SUM((MyRange,C1:C3))"), "15");
        // 参照自体のエラーは #REF!、セル値のエラーは範囲の要素
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.names
            .insert("BROKEN".to_string(), "=#REF!".to_string());
        assert_eq!(
            book.eval(Some("Data"), "=SUM((A1,BROKEN))")
                .unwrap()
                .to_display(),
            "#REF!"
        );
        assert_eq!(eval("=COUNT((A1,Data:Missing!A1))"), "#REF!");
        assert_eq!(eval("=COUNT((A1,F2))"), "1");
        // 全列参照の形状は論理寸法で検証する
        assert_eq!(eval("=COUNTIFS(Data!A:A,\">0\",Other!A:A,\">0\")"), "2");
        // 全行参照の条件で対象範囲を左上から論理形状に展開する
        assert_eq!(eval("=SUMIF(Other!1:1,\"\",Data!A1)"), "45462.23");
        // 全行・全列参照の空白数
        assert_eq!(eval("=COUNTIF(2:2,\"\")"), "16373");
        assert_eq!(eval("=COUNTBLANK(A2:Z2)"), "15");
        // 関数名と `(` の間の空白
        assert_eq!(eval("=SUM (1)"), "1");
        assert_eq!(eval("=A1 (A1)"), "1");
        // 開始位置が範囲外でも前処理は予算に計上する
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.max_eval_cells = 3;
        assert!(book.eval(Some("Data"), "=FIND(\"b\",\"abc\",4)").is_err());
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.max_eval_cells = 4;
        assert_eq!(
            book.eval(Some("Data"), "=FIND(\"b\",\"abc\",4)")
                .unwrap()
                .to_display(),
            "#VALUE!"
        );
    }

    #[test]
    fn review_round5_fixes() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/eval.xlsx"
        ))
        .expect("fixture");
        // 参照先セルのエラー値と、参照自体のエラーを区別する
        assert_eq!(eval("=COUNT((F2,A1))"), "1");
        assert_eq!(eval("=COUNTBLANK(F2)"), "0");
        assert_eq!(eval("=COUNT(Missing!A1)"), "#REF!");
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.names
            .insert("BROKEN".to_string(), "=#REF!".to_string());
        assert_eq!(
            book.eval(Some("Data"), "=COUNT(BROKEN)")
                .unwrap()
                .to_display(),
            "#REF!"
        );
        // 逆順の範囲は端点を正規化する
        assert_eq!(eval("=COUNTBLANK(2:1)"), eval("=COUNTBLANK(1:2)"));
        assert_eq!(eval("=COUNTBLANK(1:2)"), "32746");
        assert_eq!(eval("=SUM(A3:A1)"), "6");
        // 全列参照でも走査範囲は実体の寸法（wasm32 の切り捨て対策）
        assert_eq!(eval("=COUNTIF(A:XFD,\">0\")"), "30");
        // 条件集計は実体の列幅が違っても座標で照合する
        let s_range = Value::Range(vec![vec![Value::Empty], vec![Value::Number(1.0)]]);
        let t_range = Value::Range(vec![
            vec![Value::Empty, Value::Number(1.0)],
            vec![Value::Empty, Value::Empty],
        ]);
        let vals = vec![
            s_range,
            Value::Text(">0".to_string()),
            t_range,
            Value::Text(">0".to_string()),
        ];
        let mut expanded = 0u64;
        // 論理形状はどちらも 2×2（全行参照の切り詰め後の幅が違う状態）
        let shapes = vec![Some((2, 2)), None, Some((2, 2)), None];
        let r = conditional("COUNTIFS", &vals, &shapes, &mut expanded, 1_000_000).unwrap();
        assert_eq!(r.to_display(), "0");
        // 照合 1 回ごとに予算を課金する（多数の条件で予算を超える）
        let ten = Value::Range(vec![vec![Value::Number(1.0); 10]]);
        let many: Vec<Value> = (0..4)
            .flat_map(|_| {
                [
                    ten.clone(),
                    Value::Text("\"\"".trim_matches('"').to_string()),
                ]
            })
            .collect();
        let mut expanded = 0u64;
        assert!(conditional("COUNTIFS", &many, &[], &mut expanded, 5).is_err());
        // 複数エリアの定義名を和集合に含める（別名経由とエラー値を含む場合）
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.names.insert(
            "MULTI".to_string(),
            "Data!$A$1:$A$3,Data!$C$1:$C$3".to_string(),
        );
        book.names
            .insert("MULTI_ALIAS".to_string(), "MULTI".to_string());
        book.names.insert(
            "MULTI_ERR".to_string(),
            "Data!$F$2:$F$2,Data!$A$1".to_string(),
        );
        assert_eq!(
            book.eval(Some("Data"), "=SUM((MULTI_ALIAS,A1))")
                .unwrap()
                .to_display(),
            "16"
        );
        assert_eq!(
            book.eval(Some("Data"), "=COUNT((MULTI_ERR,A2))")
                .unwrap()
                .to_display(),
            "2"
        );
        // SEARCH の範囲外開始位置でも前処理を課金し、FIND はバイト長で課金する
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.max_eval_cells = 3;
        assert!(book.eval(Some("Data"), "=SEARCH(\"b\",\"abc\",4)").is_err());
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.max_eval_cells = 4;
        assert_eq!(
            book.eval(Some("Data"), "=SEARCH(\"b\",\"abc\",4)")
                .unwrap()
                .to_display(),
            "#VALUE!"
        );
        // 開始位置が文字数を超えたら検索前に #VALUE!（空にも一致するパターンで確認）
        assert_eq!(eval("=SEARCH(\"*\",\"abc\",4)"), "#VALUE!");
        assert_eq!(eval("=SEARCH(\"*\",\"abc\",3)"), "3");
        assert_eq!(eval("=FIND(\"\",\"abc\",4)"), "#VALUE!");
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.max_eval_cells = 11;
        assert!(book.eval(Some("Data"), "=FIND(\"あ\",\"あいう\")").is_err());
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.max_eval_cells = 12;
        assert_eq!(
            book.eval(Some("Data"), "=FIND(\"あ\",\"あいう\")")
                .unwrap()
                .to_display(),
            "1"
        );
    }

    #[test]
    fn review_round6_fixes() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/eval.xlsx"
        ))
        .expect("fixture");
        // 参照先セルのエラー値は集計関数の規則に任せ、参照の解決失敗だけ伝播する
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.names
            .insert("BAD_CELL".to_string(), "Data!$F$2".to_string());
        book.names
            .insert("BROKEN".to_string(), "=#REF!".to_string());
        for (expr, want) in [
            ("=COUNT(BAD_CELL)", "0"),
            ("=COUNT(F2 F2)", "0"),
            ("=COUNTA(NA())", "1"),
            ("=COUNT(BROKEN)", "#REF!"),
            ("=COUNT(Missing!A1)", "#REF!"),
            ("=COUNT((F2,A1))", "1"),
            ("=SUM((A1,F2))", "#N/A"),
        ] {
            assert_eq!(
                book.eval(Some("Data"), expr).unwrap().to_display(),
                want,
                "{}",
                expr
            );
        }
        // 条件に空セル参照を渡した場合は 0 として扱う（空白一致とは別）
        let grid = Value::Range(vec![vec![Value::Number(0.0), Value::Number(5.0)]]);
        let vals = vec![grid.clone(), Value::Empty];
        let shapes = vec![Some((1, 2)), None];
        let mut expanded = 0u64;
        let r = conditional("COUNTIF", &vals, &shapes, &mut expanded, 1_000_000).unwrap();
        assert_eq!(r.to_display(), "1");
        // 明示的な "" は空白セルに一致する
        let grid2 = Value::Range(vec![vec![Value::Empty, Value::Number(5.0)]]);
        let vals = vec![grid2, Value::Text(String::new())];
        let mut expanded = 0u64;
        let r = conditional("COUNTIF", &vals, &shapes, &mut expanded, 1_000_000).unwrap();
        assert_eq!(r.to_display(), "1");
        // 全列・全行参照の寸法は論理形状を返す
        assert_eq!(eval("=ROWS(A:A)"), "1048576");
        assert_eq!(eval("=COLUMNS(2:2)"), "16384");
        assert_eq!(eval("=ROWS(2:2)"), "1");
        assert_eq!(eval("=COLUMNS(A:C)"), "3");
        assert_eq!(eval("=ROWS(Missing!A1)"), "#REF!");
        // 条件の前処理と照合コストの予算境界:
        // 実体 4 + 前処理 (条件 2 本 × 4) + 照合 (2 セル × 2 条件 × 3) = 24
        let g = Value::Range(vec![vec![Value::Text("a".to_string()); 2]]);
        let vals = vec![
            g.clone(),
            Value::Text("a".to_string()),
            g,
            Value::Text("a".to_string()),
        ];
        let shapes = vec![Some((1, 2)), None, Some((1, 2)), None];
        let mut expanded = 0u64;
        assert!(conditional("COUNTIFS", &vals, &shapes, &mut expanded, 23).is_err());
        let mut expanded = 0u64;
        let r = conditional("COUNTIFS", &vals, &shapes, &mut expanded, 24).unwrap();
        assert_eq!(r.to_display(), "2");
        // 長いゼロ埋め書式でも二次時間にならない（結果長 1000）
        let fmt = "0".repeat(1000);
        assert_eq!(
            eval(&format!("=TEXT(1,\"{}\")", fmt)),
            format!("{}1", "0".repeat(999))
        );
    }

    #[test]
    fn review_round7_fixes() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/eval.xlsx"
        ))
        .expect("fixture");
        // 空文字列の検索は開始位置 1 だけ許す（パニックしない）
        assert_eq!(eval("=SEARCH(\"\",\"\",1)"), "1");
        assert_eq!(eval("=SEARCH(\"\",\"\",2)"), "#VALUE!");
        assert_eq!(eval("=FIND(\"\",\"\",1)"), "1");
        assert_eq!(eval("=FIND(\"\",\"\",2)"), "#VALUE!");
        // 参照エラーは分岐や外部参照を経由しても伝播する
        assert_eq!(eval("=COUNT(IF(TRUE,Missing!A1,0))"), "#REF!");
        assert_eq!(eval("=COUNT([Book.xlsx]Data!A1)"), "#REF!");
        assert_eq!(eval("=IFERROR([Book.xlsx]Data!A1,\"x\")"), "x");
        assert_eq!(eval("=ISERROR(Missing!A1)"), "TRUE");
        // ROWS / COLUMNS は INDEX の全行・全列選択と配列定数にも対応する
        assert_eq!(eval("=ROWS(INDEX(A:A,0))"), "1048576");
        assert_eq!(eval("=COLUMNS(INDEX(2:2,1,0))"), "16384");
        assert_eq!(eval("=ROWS(INDEX(A1:B3,0,0))"), "3");
        assert_eq!(eval("=ROWS({#N/A;1})"), "2");
        assert_eq!(eval("=COLUMNS({#N/A,1})"), "2");
        // 集計関数のセルエラーは値として返す（IFERROR で捕捉できる）
        assert_eq!(eval("=SUMIF(A1,1,F2)"), "#N/A");
        assert_eq!(eval("=IFERROR(SUMIF(A1,1,F2),0)"), "0");
        assert_eq!(eval("=SUMPRODUCT(F2)"), "#N/A");
        assert_eq!(eval("=IFERROR(SUMPRODUCT(F2),0)"), "0");
        // TEXT は桁が大きくても inf にしない
        let big = eval("=TEXT(1E307,\"0.00\")");
        assert!(big.ends_with(".00") && !big.contains("inf"), "{}", big);
        // 空セル参照の条件は 0 として扱い、"" の空白一致と区別する（式レベル）
        assert_eq!(eval("=COUNTIF({0,1,2},Z99)"), "1");
        assert_eq!(eval("=COUNTIF({0,1,2},\"\")"), "0");
        assert_eq!(eval("=COUNTIF({0,\"\",1},Z99)"), "1");
        assert_eq!(eval("=COUNTIF({0,\"\",1},\"\")"), "1");
        // 条件の前処理は解析前に課金する（長い条件文字列と小さい予算）
        let long = "x".repeat(10_000);
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.max_eval_cells = 100;
        assert!(book
            .eval(Some("Data"), &format!("=COUNTIF(A1:A3,\"{}\"", long))
            .is_err());
    }

    #[test]
    fn review_round8_fixes() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/eval.xlsx"
        ))
        .expect("fixture");
        // 形状探索も深さ上限を共有する（定義名をまたいだ INDEX の連鎖）
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.names.insert("_S0".to_string(), "A1".to_string());
        for k in 1..=200 {
            book.names
                .insert(format!("_S{}", k), format!("INDEX(_S{},1)", k - 1));
        }
        assert!(book.eval(Some("Data"), "=ROWS(_S200)").is_err());
        // 名前解決の失敗・重なりの無い交差も伝播する
        assert_eq!(eval("=COUNT(UndefinedName)"), "#NAME?");
        assert_eq!(eval("=COUNTIF(A1 B1,\"<>\")"), "#NULL!");
        // 外部参照・構造化参照は参照演算子の中でも #REF! になる
        assert_eq!(eval("=IFERROR(SUM((A1,[Book.xlsx]Data!A1)),0)"), "0");
        assert_eq!(eval("=SUM((A1,Table1[Col]))"), "#REF!");
        // ROWS / COLUMNS: INDEX の範囲外と、式が返す配列
        assert_eq!(eval("=ROWS(INDEX(A1:B3,4,0))"), "#REF!");
        assert_eq!(eval("=COLUMNS(INDEX(A1:B3,0,3))"), "#REF!");
        assert_eq!(eval("=ROWS(IF(TRUE,{#N/A;1},0))"), "2");
        // SUMPRODUCT は論理寸法で形状を検証し、座標で掛ける
        assert_eq!(eval("=SUMPRODUCT(A:A,A1:A3)"), "#VALUE!");
        assert_eq!(eval("=SUMPRODUCT(A1:A3,{1;2;3})"), "14");
        assert_eq!(eval("=SUMPRODUCT((A1,B1:C1),(A2:B2,C2))"), "#VALUE!");
        assert_eq!(eval("=SUMPRODUCT(F2)"), "#N/A");
        // TEXT のパーセントは桁移動で扱う（inf にしない）
        let big = eval("=TEXT(1E307,\"0.00%\")");
        assert!(
            big.ends_with(".00%") && !big.contains("inf"),
            "{}",
            &big[..40.min(big.len())]
        );
        assert_eq!(eval("=TEXT(0.123,\"0.0%\")"), "12.3%");
        assert_eq!(eval("=TEXT(0.123,\"0.00%\")"), "12.30%");
        assert_eq!(eval("=TEXT(5,\"000\")"), "005");
        // 公開境界では内部の参照エラーコードを正規化する
        let mut book = FormulaBook::open(&bytes).unwrap();
        let v = book.eval(Some("Data"), "=Missing!A1").unwrap();
        assert!(matches!(&v, Value::Error(e) if e == "#REF!"), "{:?}", v);
        // 条件の前処理は解析前に課金する（1 本目は収まり 2 本目で超過）
        let g = Value::Range(vec![vec![Value::Text("a".to_string())]]);
        let long = "x".repeat(10_000);
        let vals = vec![
            g.clone(),
            Value::Text("a".to_string()),
            g.clone(),
            Value::Text(long.clone()),
        ];
        let shapes = vec![Some((1, 1)), None, Some((1, 1)), None];
        let mut expanded = 0u64;
        assert!(conditional("COUNTIFS", &vals, &shapes, &mut expanded, 100).is_err());
        // 長い条件が先頭でも同じく超過する
        let vals = vec![
            g.clone(),
            Value::Text(long),
            g,
            Value::Text("a".to_string()),
        ];
        let mut expanded = 0u64;
        assert!(conditional("COUNTIFS", &vals, &shapes, &mut expanded, 100).is_err());
    }

    #[test]
    fn review_round9_fixes() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/eval.xlsx"
        ))
        .expect("fixture");
        // 参照の解決失敗は IF や INDEX を経由しても伝播する
        assert_eq!(eval("=COUNT(IF(TRUE,UndefinedName,0))"), "#NAME?");
        assert_eq!(eval("=COUNTIF(INDEX(A1:A3,4),\"<>\")"), "#REF!");
        assert_eq!(eval("=COUNT(IF(TRUE,A1 B1,0))"), "#NULL!");
        // 不揃いな和集合は矩形として扱わない（INDEX の座標が欠ける）
        assert_eq!(eval("=ROWS(INDEX((A1,B1:C1),0,2))"), "#REF!");
        assert_eq!(eval("=INDEX((A1,B1:C1),0,2)"), "#REF!");
        // INDEX を含む参照も論理寸法で扱う
        assert_eq!(eval("=SUMPRODUCT(A:A,INDEX(A:A,0))"), "14");
        assert_eq!(eval("=SUMPRODUCT(Data!A1:A2,Other!A1:A2)"), "50");
        // TEXT のパーセントは十進の桁移動で正確に
        assert_eq!(
            eval("=TEXT(500000000000010,\"0.00%\")"),
            "50000000000001000.00%"
        );
        assert_eq!(eval("=TEXT(1.005,\"0.00\")"), "1.01");
        assert_eq!(eval("=TEXT(0.123,\"0.0%\")"), "12.3%");
        // 外部ブックの全行参照も和集合の中で #REF!
        assert_eq!(eval("=SUM((A1,[Book.xlsx]Data!2:2))"), "#REF!");
        assert_eq!(eval("=IFERROR(SUM((A1,[Book.xlsx]Data!2:2)),0)"), "0");
        // node_shape の深さ境界（深い INDEX の AST を直接渡す）
        let make = |levels: usize| {
            let mut node = Node::Ref(RefNode::new(None, None, 1, 1, 1, 1));
            for _ in 0..levels {
                node = Node::Call(
                    "INDEX".to_string(),
                    vec![node, Node::Lit(Value::Number(1.0))],
                );
            }
            node
        };
        let mut book = FormulaBook::open(&bytes).unwrap();
        // 1 段で node_shape が 1 消費し、添字の評価は形状の再帰から戻った後に行う
        assert_eq!(
            book.node_shape(&make(MAX_FORMULA_DEPTH - 2), "data")
                .unwrap(),
            Some((1, 1))
        );
        let mut book = FormulaBook::open(&bytes).unwrap();
        assert!(book
            .node_shape(&make(MAX_FORMULA_DEPTH - 1), "data")
            .is_err());
        // 条件の前処理: 予算を超えた条件はコンパイルしない
        let g = Value::Range(vec![vec![Value::Text("a".to_string())]]);
        let long = "x".repeat(10_000);
        let vals = vec![
            g.clone(),
            Value::Text("a".to_string()),
            g,
            Value::Text(long),
        ];
        let shapes = vec![Some((1, 1)), None, Some((1, 1)), None];
        COMPILED_CRITERIA.with(|c| c.set(0));
        let mut expanded = 0u64;
        assert!(conditional("COUNTIFS", &vals, &shapes, &mut expanded, 100).is_err());
        assert_eq!(
            COMPILED_CRITERIA.with(|c| c.get()),
            1,
            "the over-budget criterion must not be compiled"
        );
    }

    #[test]
    fn review_round10_fixes() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/eval.xlsx"
        ))
        .expect("fixture");
        // TEXT は 15 桁の有効数字から 1 回だけ丸める（二重丸めをしない）
        assert_eq!(eval("=TEXT(1.2349,\"0.00\")"), "1.23");
        assert_eq!(eval("=TEXT(1.005,\"0.00\")"), "1.01");
        assert_eq!(eval("=TEXT(1.235,\"0.00\")"), "1.24");
        assert_eq!(eval("=TEXT(9.999,\"0.00\")"), "10.00");
        assert_eq!(eval("=TEXT(0.000123,\"0.00\")"), "0.00");
        assert_eq!(
            eval("=TEXT(500000000000010,\"0.00%\")"),
            "50000000000001000.00%"
        );
        let big = eval("=TEXT(1E307,\"0.00%\")");
        assert!(big.ends_with(".00%") && !big.contains("inf"));
        // INDEX は論理寸法で座標を検証し、未使用セルは空白として扱う
        assert_eq!(eval("=ROWS(INDEX(A:A,1048576))"), "1");
        assert_eq!(eval("=ISBLANK(INDEX(A:A,1048576))"), "TRUE");
        assert_eq!(eval("=COUNTBLANK(INDEX(A:A,0))"), "1048573");
        assert_eq!(eval("=COUNTBLANK(A:A)"), "1048573");
        assert_eq!(eval("=SUMIF(INDEX(A1:A3,0),\">0\",A1)"), "6");
        // 形状取得で INDEX の添字を二重評価しない（予算内に収まる）
        assert_eq!(eval("=SUMPRODUCT(INDEX(A1:A2,COUNT(A1:A550000)>0))"), "1");
        // 参照に解決できない交差は分岐を経由しても伝播する
        let mut book = FormulaBook::open(&bytes).unwrap();
        book.names.insert("NUMNAME".to_string(), "=1".to_string());
        assert_eq!(
            book.eval(Some("Data"), "=COUNT(A1 NUMNAME)")
                .unwrap()
                .to_display(),
            "#VALUE!"
        );
        assert_eq!(
            book.eval(Some("Data"), "=COUNT(IF(TRUE,A1 NUMNAME,0))")
                .unwrap()
                .to_display(),
            "#VALUE!"
        );
        // 外部ブックの全行参照は交差の右辺でも #REF!
        assert_eq!(eval("=SUM(A1 [Book.xlsx]Data!2:2)"), "#REF!");
        assert_eq!(eval("=IFERROR(SUM(A1 [Book.xlsx]Data!2:2),0)"), "0");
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
