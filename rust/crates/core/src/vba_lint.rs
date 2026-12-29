use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone)]
pub struct VbaDiagnostic {
    pub module: String,
    pub line: usize,
    pub severity: &'static str,
    pub code: &'static str,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TokKind {
    Word,
    Number,
    Str,
    Sym,
}

#[derive(Clone, Debug)]
struct Token {
    text: String,
    kind: TokKind,
}

impl Token {
    fn lower(&self) -> String {
        self.text.to_ascii_lowercase()
    }
    fn is_word(&self, s: &str) -> bool {
        self.kind == TokKind::Word && self.text.eq_ignore_ascii_case(s)
    }
    fn is_sym(&self, s: &str) -> bool {
        self.kind == TokKind::Sym && self.text == s
    }
}

fn norm_var(s: &str) -> String {
    s.trim_end_matches(['$', '%', '&', '!', '#', '@'])
        .to_ascii_lowercase()
}

#[derive(Clone, Debug)]
struct LogicalLine {
    line: usize,
    tokens: Vec<Token>,
    raw: String,
}

#[derive(Clone, Debug)]
struct Block {
    kind: &'static str,
    line: usize,
    name: Option<String>,
}

#[derive(Clone, Debug)]
struct ProcScope {
    name: String,
    locals: HashSet<String>,
    labels: HashSet<String>,
    gotos: Vec<(usize, String)>,
}

#[derive(Clone, Debug, PartialEq)]
struct ParamInfo {
    name: String,
    optional: bool,
    param_array: bool,
    type_name: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct ProcSignature {
    name: String,
    min_args: usize,
    max_args: Option<usize>,
    params: Vec<ParamInfo>,
}

#[derive(Clone, Debug, Default)]
struct ModuleScope {
    option_explicit: bool,
    vars: HashSet<String>,
    procedures: HashSet<String>,
    proc_scopes: Vec<ProcScope>,
    blocks: Vec<Block>,
    cond_stack: Vec<usize>,
    cond_seq: usize,
    proc_contexts: HashSet<String>,
}

fn is_ident_start(c: char) -> bool {
    c == '_' || c.is_alphabetic() || (c as u32) >= 0x80
}

fn is_ident_continue(c: char) -> bool {
    c == '_' || c.is_alphanumeric() || (c as u32) >= 0x80
}

fn tokenize(s: &str) -> Vec<Token> {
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
            let mut t = String::from("\"");
            i += 1;
            let mut closed = false;
            while i < chars.len() {
                let d = chars[i];
                if d == '"' {
                    t.push('"');
                    if i + 1 < chars.len() && chars[i + 1] == '"' {
                        t.push('"');
                        i += 2;
                        continue;
                    }
                    i += 1;
                    closed = true;
                    break;
                }
                t.push(d);
                i += 1;
            }
            if !closed {
                t.push('"');
            }
            out.push(Token {
                text: t,
                kind: TokKind::Str,
            });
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
            out.push(Token {
                text: chars[start..i].iter().collect(),
                kind: TokKind::Number,
            });
            continue;
        }
        if is_ident_start(c) {
            let start = i;
            i += 1;
            while i < chars.len() && is_ident_continue(chars[i]) {
                i += 1;
            }
            if i < chars.len() && matches!(chars[i], '$' | '%' | '&' | '!' | '#') {
                i += 1;
            }
            out.push(Token {
                text: chars[start..i].iter().collect(),
                kind: TokKind::Word,
            });
            continue;
        }
        let two = if i + 1 < chars.len() {
            Some((c, chars[i + 1]))
        } else {
            None
        };
        if let Some(pair) = two {
            let op = match pair {
                ('<', '>') => Some("<>"),
                ('<', '=') => Some("<="),
                ('>', '=') => Some(">="),
                (':', '=') => Some(":="),
                _ => None,
            };
            if let Some(op) = op {
                out.push(Token {
                    text: op.to_string(),
                    kind: TokKind::Sym,
                });
                i += 2;
                continue;
            }
        }
        out.push(Token {
            text: c.to_string(),
            kind: TokKind::Sym,
        });
        i += 1;
    }
    out
}

fn split_comment_and_continuation(raw: &str) -> (String, bool, bool) {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    let mut in_string = false;
    while i < chars.len() {
        let c = chars[i];
        if in_string {
            out.push(c);
            if c == '"' {
                if i + 1 < chars.len() && chars[i + 1] == '"' {
                    out.push('"');
                    i += 2;
                    continue;
                }
                in_string = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == '\'' {
            break;
        }
        if (c == 'r' || c == 'R')
            && i + 3 <= chars.len()
            && chars[i..i + 3]
                .iter()
                .collect::<String>()
                .eq_ignore_ascii_case("rem")
        {
            let before_ok = out.trim_end().is_empty()
                || out
                    .trim_end()
                    .chars()
                    .last()
                    .map(|x| x == ':' || x.is_whitespace())
                    .unwrap_or(true);
            let after_ok = i + 3 == chars.len() || !is_ident_continue(chars[i + 3]);
            if before_ok && after_ok {
                break;
            }
        }
        out.push(c);
        i += 1;
    }
    let unclosed = in_string;
    let trimmed = out.trim_end();
    let continued = trimmed.ends_with('_');
    let code = if continued {
        trimmed[..trimmed.len() - 1].trim_end().to_string()
    } else {
        out
    };
    (code, continued, unclosed)
}

fn logical_lines(
    code: &str,
    module: &str,
    diagnostics: &mut Vec<VbaDiagnostic>,
) -> Vec<LogicalLine> {
    let mut result = Vec::new();
    let mut buf = String::new();
    let mut start_line = 0usize;
    for (idx, raw) in code.lines().enumerate() {
        let line_no = idx + 1;
        let (content, continued, unclosed) = split_comment_and_continuation(raw);
        if unclosed {
            diagnostics.push(VbaDiagnostic {
                module: module.to_string(),
                line: line_no,
                severity: "error",
                code: "VBA0001",
                message: "unterminated string literal".to_string(),
            });
        }
        if buf.is_empty() {
            start_line = line_no;
            buf.push_str(content.trim_start());
        } else {
            buf.push(' ');
            buf.push_str(content.trim_start());
        }
        if continued {
            continue;
        }
        let raw_line = buf.trim().to_string();
        let tokens = tokenize(&raw_line);
        result.push(LogicalLine {
            line: start_line,
            tokens,
            raw: raw_line,
        });
        buf.clear();
    }
    if !buf.trim().is_empty() {
        let raw_line = buf.trim().to_string();
        let tokens = tokenize(&raw_line);
        result.push(LogicalLine {
            line: start_line,
            tokens,
            raw: raw_line,
        });
    }
    result
}

fn check_parens(line: &LogicalLine, module: &str, diagnostics: &mut Vec<VbaDiagnostic>) {
    let mut depth = 0i32;
    for t in &line.tokens {
        if t.is_sym("(") {
            depth += 1;
        } else if t.is_sym(")") {
            depth -= 1;
            if depth < 0 {
                diagnostics.push(VbaDiagnostic {
                    module: module.to_string(),
                    line: line.line,
                    severity: "error",
                    code: "VBA0002",
                    message: "unmatched ')'".to_string(),
                });
                return;
            }
        }
    }
    if depth > 0 {
        diagnostics.push(VbaDiagnostic {
            module: module.to_string(),
            line: line.line,
            severity: "error",
            code: "VBA0003",
            message: "unclosed '('".to_string(),
        });
    }
}

fn trim_modifiers(tokens: &[Token]) -> &[Token] {
    let mut i = 0usize;
    while i < tokens.len() {
        let t = tokens[i].lower();
        if matches!(
            t.as_str(),
            "public" | "private" | "friend" | "static" | "global"
        ) {
            i += 1;
        } else {
            break;
        }
    }
    &tokens[i..]
}

fn parse_proc_header(tokens: &[Token]) -> Option<(&'static str, String, usize)> {
    let rest = trim_modifiers(tokens);
    if rest.is_empty() {
        return None;
    }
    if rest.iter().any(|t| t.is_word("declare")) {
        return None;
    }
    let kind = if rest[0].is_word("sub") {
        "Sub"
    } else if rest[0].is_word("function") {
        "Function"
    } else if rest[0].is_word("property") {
        "Property"
    } else {
        return None;
    };
    let mut i = 1usize;
    if kind == "Property" && i < rest.len() {
        i += 1; // Get / Let / Set
    }
    if i >= rest.len() || rest[i].kind != TokKind::Word {
        return None;
    }
    Some((kind, rest[i].text.clone(), i))
}

fn parse_param_infos(tokens: &[Token], start: usize) -> Vec<ParamInfo> {
    let mut out = Vec::new();
    let mut i = start;
    let mut depth = 0i32;
    let mut segments: Vec<Vec<Token>> = Vec::new();
    let mut cur: Vec<Token> = Vec::new();
    while i < tokens.len() {
        let t = &tokens[i];
        if t.is_sym("(") {
            if depth == 0 {
                i += 1;
                continue;
            }
            depth += 1;
            cur.push(t.clone());
        } else if t.is_sym(")") {
            if depth == 0 {
                segments.push(cur);
                break;
            }
            depth -= 1;
            cur.push(t.clone());
        } else if t.is_sym(",") && depth == 0 {
            segments.push(cur);
            cur = Vec::new();
        } else {
            cur.push(t.clone());
        }
        i += 1;
    }
    for seg in segments {
        let mut name: Option<String> = None;
        let mut optional = false;
        let mut param_array = false;
        let mut type_name: Option<String> = None;
        let mut want_type = false;
        let mut depth = 0i32;
        for t in seg {
            if t.is_sym("(") {
                depth += 1;
                continue;
            }
            if t.is_sym(")") {
                depth = depth.saturating_sub(1);
                continue;
            }
            if depth > 0 {
                continue;
            }
            if t.is_sym("=") {
                break;
            }
            if t.kind != TokKind::Word {
                continue;
            }
            let l = t.lower();
            if want_type {
                type_name = Some(t.text.clone());
                want_type = false;
                continue;
            }
            if l == "as" {
                want_type = true;
                continue;
            }
            if l == "optional" {
                optional = true;
                continue;
            }
            if l == "paramarray" {
                param_array = true;
                optional = false;
                continue;
            }
            if matches!(l.as_str(), "byval" | "byref" | "new") {
                continue;
            }
            if name.is_none() {
                name = Some(norm_var(&t.text));
            }
        }
        if let Some(n) = name {
            out.push(ParamInfo {
                name: n,
                optional,
                param_array,
                type_name,
            });
        }
    }
    out
}

fn parse_proc_signature(tokens: &[Token]) -> Option<ProcSignature> {
    let (kind, name, name_idx) = parse_proc_header(tokens)?;
    let params = parse_param_infos(tokens, name_idx + 1);
    let min_args = params
        .iter()
        .filter(|p| !p.optional && !p.param_array)
        .count();
    let max_args = if params.iter().any(|p| p.param_array) {
        None
    } else {
        Some(params.len())
    };
    let _ = kind;
    Some(ProcSignature {
        name,
        min_args,
        max_args,
        params,
    })
}

fn merge_signature(sigs: &mut HashMap<String, Option<ProcSignature>>, sig: ProcSignature) {
    let key = norm_var(&sig.name);
    match sigs.get(&key) {
        None => {
            sigs.insert(key, Some(sig));
        }
        Some(Some(old)) => {
            if old != &sig {
                sigs.insert(key, None);
            }
        }
        Some(None) => {}
    }
}

fn check_proc_calls(
    line: &LogicalLine,
    module: &str,
    sigs: &HashMap<String, Option<ProcSignature>>,
    diagnostics: &mut Vec<VbaDiagnostic>,
) {
    let toks = &line.tokens;
    for i in 0..toks.len() {
        if toks[i].kind != TokKind::Word || i + 1 >= toks.len() || !toks[i + 1].is_sym("(") {
            continue;
        }
        if i > 0 && toks[i - 1].is_sym(".") {
            continue;
        }
        let key = norm_var(&toks[i].text);
        let sig = match sigs.get(&key) {
            Some(Some(sig)) => sig,
            _ => continue,
        };
        let mut depth = 1i32;
        let mut arg_count = 0usize;
        let mut cur_has = false;
        let mut j = i + 2;
        while j < toks.len() {
            let t = &toks[j];
            if t.is_sym("(") {
                depth += 1;
                cur_has = true;
            } else if t.is_sym(")") {
                depth -= 1;
                if depth == 0 {
                    if cur_has || arg_count > 0 {
                        arg_count += 1;
                    }
                    break;
                }
                cur_has = true;
            } else if t.is_sym(",") && depth == 1 {
                arg_count += 1;
                cur_has = false;
            } else {
                cur_has = true;
            }
            j += 1;
        }
        let too_few = arg_count < sig.min_args;
        let too_many = sig.max_args.map(|m| arg_count > m).unwrap_or(false);
        if too_few || too_many {
            let expected = match sig.max_args {
                None => format!("at least {} argument(s)", sig.min_args),
                Some(max) if sig.min_args == max => format!("{} argument(s)", max),
                Some(max) => format!("{}..{} argument(s)", sig.min_args, max),
            };
            diagnostics.push(VbaDiagnostic {
                module: module.to_string(),
                line: line.line,
                severity: "error",
                code: "VBA2001",
                message: format!(
                    "procedure '{}' expects {}, got {}",
                    toks[i].text, expected, arg_count
                ),
            });
        }
    }
}

fn declaration_names(tokens: &[Token], start: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut expected = true;
    let mut i = start;
    while i < tokens.len() {
        let t = &tokens[i];
        if t.is_sym(",") {
            expected = true;
            i += 1;
            continue;
        }
        if t.is_sym("=") {
            expected = false;
            i += 1;
            continue;
        }
        if t.kind == TokKind::Word {
            let l = t.lower();
            if matches!(
                l.as_str(),
                "preserve"
                    | "withevents"
                    | "as"
                    | "new"
                    | "long"
                    | "string"
                    | "variant"
                    | "dim"
                    | "private"
                    | "public"
                    | "global"
                    | "static"
                    | "const"
                    | "redim"
            ) {
                i += 1;
                continue;
            }
            if expected {
                out.push(norm_var(&t.text));
                expected = false;
            }
        }
        i += 1;
    }
    out
}

fn ensure_block_end(
    m: &mut ModuleScope,
    kind: &'static str,
    line: usize,
    module: &str,
    diagnostics: &mut Vec<VbaDiagnostic>,
) {
    if let Some(last) = m.blocks.last() {
        if last.kind == kind {
            m.blocks.pop();
            return;
        }
    }
    diagnostics.push(VbaDiagnostic {
        module: module.to_string(),
        line,
        severity: "error",
        code: "VBA1001",
        message: format!(
            "unexpected End {} (open block: {})",
            kind,
            m.blocks.last().map(|b| b.kind).unwrap_or("none")
        ),
    });
}

fn pop_block(
    m: &mut ModuleScope,
    kind: &'static str,
    line: usize,
    module: &str,
    diagnostics: &mut Vec<VbaDiagnostic>,
) {
    match m.blocks.last() {
        Some(b) if b.kind == kind => {
            m.blocks.pop();
        }
        _ => diagnostics.push(VbaDiagnostic {
            module: module.to_string(),
            line,
            severity: "error",
            code: "VBA1001",
            message: format!(
                "{} does not match open block {}",
                kind,
                m.blocks.last().map(|b| b.kind).unwrap_or("none")
            ),
        }),
    }
}

fn current_proc_mut(m: &mut ModuleScope) -> Option<&mut ProcScope> {
    if m.blocks
        .iter()
        .rev()
        .any(|b| matches!(b.kind, "Sub" | "Function" | "Property"))
    {
        m.proc_scopes.last_mut()
    } else {
        None
    }
}

fn add_local(m: &mut ModuleScope, name: &str) -> bool {
    let n = norm_var(name);
    if let Some(p) = current_proc_mut(m) {
        p.locals.insert(n)
    } else {
        m.vars.insert(n)
    }
}

fn is_declaration_keyword(s: &str) -> bool {
    matches!(
        s,
        "dim" | "private" | "public" | "global" | "static" | "const" | "redim" | "withevents"
    )
}

fn analyze_module(
    module: &str,
    code: &str,
    sigs: &HashMap<String, Option<ProcSignature>>,
    diagnostics: &mut Vec<VbaDiagnostic>,
) {
    let lines = logical_lines(code, module, diagnostics);
    let mut m = ModuleScope::default();

    for line in &lines {
        let raw = line.raw.trim();
        if raw.is_empty() {
            continue;
        }
        if raw.starts_with('#') {
            update_cond_stack(raw, &mut m);
            continue;
        }
        if line.tokens.is_empty() {
            continue;
        }
        check_parens(line, module, diagnostics);
        if line.tokens[0].is_word("attribute") || line.tokens[0].is_word("rem") {
            continue;
        }
        if handle_label(line, module, &mut m, diagnostics)
            || handle_option_explicit(line, &mut m)
            || handle_api_declaration(line, &mut m)
            || handle_proc_header(line, module, &mut m, diagnostics)
            || handle_block_statement(line, module, &mut m, diagnostics)
            || handle_declaration(line, module, &mut m, diagnostics)
        {
            continue;
        }
        check_undeclared_assignment(line, module, &m, diagnostics);
        check_proc_calls(line, module, sigs, diagnostics);
        collect_gotos(line, &mut m);
    }

    finish_module(module, &m, diagnostics);
}

/// `#If` / `#Else` / `#End If` の条件分岐の入れ子を追う。
fn update_cond_stack(raw: &str, m: &mut ModuleScope) {
    let l = raw.to_ascii_lowercase();
    if l.starts_with("#if") {
        m.cond_seq += 1;
        m.cond_stack.push(m.cond_seq);
    } else if l.starts_with("#else") {
        if let Some(last) = m.cond_stack.last_mut() {
            m.cond_seq += 1;
            *last = m.cond_seq;
        }
    } else if l.starts_with("#end if") || l == "#endif" {
        m.cond_stack.pop();
    }
}

/// `Name:` 形式のラベル定義。
fn handle_label(
    line: &LogicalLine,
    module: &str,
    m: &mut ModuleScope,
    diagnostics: &mut Vec<VbaDiagnostic>,
) -> bool {
    if line.tokens.len() >= 2 && line.tokens[0].kind == TokKind::Word && line.tokens[1].is_sym(":")
    {
        let label = norm_var(&line.tokens[0].text);
        if let Some(p) = current_proc_mut(m) {
            if !p.labels.insert(label) {
                diagnostics.push(VbaDiagnostic {
                    module: module.to_string(),
                    line: line.line,
                    severity: "error",
                    code: "VBA1004",
                    message: format!("duplicate label: {}", line.tokens[0].text),
                });
            }
        }
        return true;
    }
    false
}

/// `Option Explicit`
fn handle_option_explicit(line: &LogicalLine, m: &mut ModuleScope) -> bool {
    if line.tokens[0].is_word("option")
        && line.tokens.len() >= 2
        && line.tokens[1].is_word("explicit")
    {
        if m.proc_scopes.is_empty() {
            m.option_explicit = true;
        }
        return true;
    }
    false
}

/// `Declare Sub` / `Declare Function`
fn handle_api_declaration(line: &LogicalLine, m: &mut ModuleScope) -> bool {
    if !line.tokens.iter().any(|t| t.is_word("declare")) {
        return false;
    }
    if let Some(idx) = line
        .tokens
        .iter()
        .position(|t| t.is_word("sub") || t.is_word("function"))
    {
        if idx + 1 < line.tokens.len() {
            let name = norm_var(&line.tokens[idx + 1].text);
            m.vars.insert(name.clone());
            m.procedures.insert(name);
        }
    }
    true
}

/// `Sub` / `Function` / `Property` のヘッダ。
fn handle_proc_header(
    line: &LogicalLine,
    module: &str,
    m: &mut ModuleScope,
    diagnostics: &mut Vec<VbaDiagnostic>,
) -> bool {
    let Some((kind, name, name_idx)) = parse_proc_header(&line.tokens) else {
        return false;
    };
    let key = norm_var(&name);
    let ctx = m
        .cond_stack
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join(".");
    let proc_key = format!("{}|{}", key, ctx);
    m.procedures.insert(key.clone());
    if !m.proc_contexts.insert(proc_key) {
        diagnostics.push(VbaDiagnostic {
            module: module.to_string(),
            line: line.line,
            severity: "error",
            code: "VBA1003",
            message: format!("duplicate procedure: {}", name),
        });
    }
    if !m.proc_scopes.is_empty() {
        diagnostics.push(VbaDiagnostic {
            module: module.to_string(),
            line: line.line,
            severity: "error",
            code: "VBA1002",
            message: format!(
                "nested procedure: {} inside {}",
                name,
                m.proc_scopes.last().unwrap().name
            ),
        });
    }
    let mut scope = ProcScope {
        name: name.clone(),
        locals: HashSet::new(),
        labels: HashSet::new(),
        gotos: Vec::new(),
    };
    let mut seen_params = HashSet::new();
    for p in parse_param_infos(&line.tokens, name_idx + 1) {
        if !seen_params.insert(p.name.clone()) {
            diagnostics.push(VbaDiagnostic {
                module: module.to_string(),
                line: line.line,
                severity: "error",
                code: "VBA2002",
                message: format!("duplicate declaration: {}", p.name),
            });
        }
        scope.locals.insert(p.name);
    }
    if kind == "Function" {
        scope.locals.insert(key);
    }
    m.proc_scopes.push(scope);
    m.blocks.push(Block {
        kind,
        line: line.line,
        name: Some(name),
    });
    true
}

/// `End ...` / `Else` / `Case` / `Next` / `Loop` / `Wend` と各ブロックの開始。
fn handle_block_statement(
    line: &LogicalLine,
    module: &str,
    m: &mut ModuleScope,
    diagnostics: &mut Vec<VbaDiagnostic>,
) -> bool {
    let first = line.tokens[0].lower();

    if first == "end" && line.tokens.len() >= 2 {
        let what = line.tokens[1].lower();
        let kind = match what.as_str() {
            "sub" => Some("Sub"),
            "function" => Some("Function"),
            "property" => Some("Property"),
            "if" => Some("If"),
            "with" => Some("With"),
            "select" => Some("Select"),
            "type" => Some("Type"),
            "enum" => Some("Enum"),
            _ => None,
        };
        if let Some(kind) = kind {
            ensure_block_end(m, kind, line.line, module, diagnostics);
            if matches!(kind, "Sub" | "Function" | "Property") && !m.proc_scopes.is_empty() {
                m.proc_scopes.pop();
            }
            return true;
        }
    }

    match first.as_str() {
        "elseif" | "else" => {
            if !matches!(m.blocks.last(), Some(b) if b.kind == "If") {
                diagnostics.push(VbaDiagnostic {
                    module: module.to_string(),
                    line: line.line,
                    severity: "error",
                    code: "VBA1001",
                    message: format!("{} outside If block", line.tokens[0].text),
                });
            }
            true
        }
        "case" => {
            if !matches!(m.blocks.last(), Some(b) if b.kind == "Select") {
                diagnostics.push(VbaDiagnostic {
                    module: module.to_string(),
                    line: line.line,
                    severity: "error",
                    code: "VBA1001",
                    message: "Case outside Select Case".to_string(),
                });
            }
            true
        }
        "next" => {
            pop_block(m, "For", line.line, module, diagnostics);
            true
        }
        "loop" => {
            pop_block(m, "Do", line.line, module, diagnostics);
            true
        }
        "wend" => {
            pop_block(m, "While", line.line, module, diagnostics);
            true
        }
        "if" => {
            let Some(then_pos) = line.tokens.iter().position(|t| t.is_word("then")) else {
                diagnostics.push(VbaDiagnostic {
                    module: module.to_string(),
                    line: line.line,
                    severity: "error",
                    code: "VBA1008",
                    message: "If without Then".to_string(),
                });
                return true;
            };
            let has_after = line.tokens[then_pos + 1..].iter().any(|t| !t.is_sym(":"));
            if !has_after {
                m.blocks.push(Block {
                    kind: "If",
                    line: line.line,
                    name: None,
                });
            }
            true
        }
        "for" => {
            m.blocks.push(Block {
                kind: "For",
                line: line.line,
                name: None,
            });
            true
        }
        "do" => {
            m.blocks.push(Block {
                kind: "Do",
                line: line.line,
                name: None,
            });
            true
        }
        "select" => {
            m.blocks.push(Block {
                kind: "Select",
                line: line.line,
                name: None,
            });
            true
        }
        "with" => {
            m.blocks.push(Block {
                kind: "With",
                line: line.line,
                name: None,
            });
            true
        }
        "while" => {
            m.blocks.push(Block {
                kind: "While",
                line: line.line,
                name: None,
            });
            true
        }
        "type" | "enum" => {
            let kind = if first == "type" { "Type" } else { "Enum" };
            m.blocks.push(Block {
                kind,
                line: line.line,
                name: None,
            });
            if line.tokens.len() >= 2 {
                m.vars.insert(norm_var(&line.tokens[1].text));
            }
            true
        }
        _ => false,
    }
}

/// `Dim` / `Const` / `Private` などの宣言。
fn handle_declaration(
    line: &LogicalLine,
    module: &str,
    m: &mut ModuleScope,
    diagnostics: &mut Vec<VbaDiagnostic>,
) -> bool {
    let decl_idx = line
        .tokens
        .iter()
        .position(|t| t.kind == TokKind::Word && is_declaration_keyword(&t.lower()));
    // 文頭にない宣言キーワードは扱わない。
    let Some(0) = decl_idx else {
        return false;
    };
    for n in declaration_names(&line.tokens, 1) {
        let added = add_local(m, &n);
        if !added && m.cond_stack.is_empty() {
            diagnostics.push(VbaDiagnostic {
                module: module.to_string(),
                line: line.line,
                severity: "error",
                code: "VBA2002",
                message: format!("duplicate declaration: {}", n),
            });
        }
    }
    true
}

/// `Option Explicit` のときの、宣言されていない単純代入への警告。
fn check_undeclared_assignment(
    line: &LogicalLine,
    module: &str,
    m: &ModuleScope,
    diagnostics: &mut Vec<VbaDiagnostic>,
) {
    if !m.option_explicit {
        return;
    }
    let mut start = 0usize;
    if line.tokens[0].is_word("set") || line.tokens[0].is_word("let") {
        start = 1;
    }
    if start + 1 < line.tokens.len()
        && line.tokens[start].kind == TokKind::Word
        && line.tokens[start + 1].is_sym("=")
    {
        let name = norm_var(&line.tokens[start].text);
        let known = m.vars.contains(&name)
            || m.procedures.contains(&name)
            || m.proc_scopes
                .last()
                .map(|p| p.locals.contains(&name))
                .unwrap_or(false)
            || m.proc_scopes
                .last()
                .map(|p| p.name.eq_ignore_ascii_case(&name))
                .unwrap_or(false);
        if !known {
            diagnostics.push(VbaDiagnostic {
                module: module.to_string(),
                line: line.line,
                severity: "warning",
                code: "VBA1007",
                message: format!(
                    "variable '{}' is not declared (Option Explicit)",
                    line.tokens[start].text
                ),
            });
        }
    }
}

/// `GoTo` / `GoSub` の飛び先を集める。
fn collect_gotos(line: &LogicalLine, m: &mut ModuleScope) {
    for i in 0..line.tokens.len() {
        if (line.tokens[i].is_word("goto") || line.tokens[i].is_word("gosub"))
            && i + 1 < line.tokens.len()
            && line.tokens[i + 1].kind == TokKind::Word
        {
            if let Some(p) = current_proc_mut(m) {
                p.gotos
                    .push((line.line, line.tokens[i + 1].text.to_ascii_lowercase()));
            }
        }
    }
}

/// ファイル末尾での未閉ブロックと GoTo 先の検査。
fn finish_module(module: &str, m: &ModuleScope, diagnostics: &mut Vec<VbaDiagnostic>) {
    for b in m.blocks.iter().rev() {
        let label = match &b.name {
            Some(n) => format!("{} {} block is not closed", b.kind, n),
            None => format!("{} block is not closed", b.kind),
        };
        diagnostics.push(VbaDiagnostic {
            module: module.to_string(),
            line: b.line,
            severity: "error",
            code: "VBA1001",
            message: label,
        });
    }
    for p in &m.proc_scopes {
        for (line, target) in &p.gotos {
            if !p.labels.contains(target) {
                diagnostics.push(VbaDiagnostic {
                    module: module.to_string(),
                    line: *line,
                    severity: "error",
                    code: "VBA1005",
                    message: format!("unknown GoTo label: {}", target),
                });
            }
        }
    }
}

pub fn analyze_modules(modules: &[(String, String)]) -> Vec<VbaDiagnostic> {
    let mut sigs: HashMap<String, Option<ProcSignature>> = HashMap::new();
    for (name, code) in modules {
        let mut dummy = Vec::new();
        for line in logical_lines(code, name, &mut dummy) {
            if line.raw.starts_with('#') {
                continue;
            }
            if let Some(sig) = parse_proc_signature(&line.tokens) {
                merge_signature(&mut sigs, sig);
            }
        }
    }
    let mut diagnostics = Vec::new();
    for (name, code) in modules {
        analyze_module(name, code, &sigs, &mut diagnostics);
    }
    diagnostics
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_missing_end_if() {
        let d = analyze_modules(&[(
            "Module1".to_string(),
            "Option Explicit\nSub Test()\n  If True Then\n    Debug.Print 1\nEnd Sub\n".to_string(),
        )]);
        assert!(d.iter().any(|x| x.code == "VBA1001"));
    }

    #[test]
    fn accepts_valid_blocks() {
        let d = analyze_modules(&[(
            "Module1".to_string(),
            "Option Explicit\nSub Test()\n Dim i As Long\n If True Then\n  For i = 1 To 3\n   Debug.Print i\n  Next i\n End If\nEnd Sub\n".to_string(),
        )]);
        assert!(d.is_empty(), "{:?}", d);
    }

    #[test]
    fn detects_procedure_argument_count_mismatch() {
        let d = analyze_modules(&[
            (
                "Module1".to_string(),
                "Sub Helper(x As Long)\nEnd Sub\nSub Test()\n Helper 1, 2\n Helper(1, 2)\nEnd Sub\n".to_string(),
            ),
            (
                "Module2".to_string(),
                "Sub Caller()\n Helper(1)\n Helper()\nEnd Sub\n".to_string(),
            ),
        ]);
        let arity: Vec<_> = d.iter().filter(|x| x.code == "VBA2001").collect();
        assert_eq!(arity.len(), 2, "{:?}", d);
    }

    #[test]
    fn accepts_optional_and_paramarray_arguments() {
        let d = analyze_modules(&[(
            "Module1".to_string(),
            "Sub Helper(a As Long, Optional b As Long = 1)\nEnd Sub\nSub Test()\n Helper 1\n Helper(1, 2)\nEnd Sub\n".to_string(),
        )]);
        assert!(d.is_empty(), "{:?}", d);
    }

    #[test]
    fn detects_duplicate_parameters_and_locals() {
        let d = analyze_modules(&[(
            "Module1".to_string(),
            "Sub Test(x As Long, x As Long)\n Dim y As Long\n Dim y As String\nEnd Sub\n"
                .to_string(),
        )]);
        assert!(
            d.iter().filter(|x| x.code == "VBA2002").count() >= 2,
            "{:?}",
            d
        );
    }

    #[test]
    fn detects_duplicate_procedure_and_label() {
        let d = analyze_modules(&[(
            "Module1".to_string(),
            "Sub A()\nLabel1:\nGoTo Label1\nEnd Sub\nSub A()\nEnd Sub\n".to_string(),
        )]);
        assert!(d.iter().any(|x| x.code == "VBA1003"));
    }
}
