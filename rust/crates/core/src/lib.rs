use calamine::Data;
use std::fmt::Write as FmtWrite;

use crate::cellref::{cell_ref, column_name, parse_a1, parse_col};
use crate::error::Error;
use crate::json::Json;
use crate::workbook::load_workbook;

mod cellref;
pub mod error;
pub mod formula;
pub mod json;
pub mod vba;
pub mod vba_lint;
mod workbook;
pub mod xls_forms;
mod zipread;

pub const DEFAULT_MAX_ROWS: usize = 500;
pub const DEFAULT_MAX_COLS: usize = 100;

/// JSON 出力でブック全体に展開するセル数の上限（シートごとの合計）。
const MAX_JSON_CELLS: u64 = 2_000_000;

pub struct Options {
    pub sheet: Option<String>,
    pub range: Option<String>,
    pub max_rows: usize,
    pub max_cols: usize,
    pub include_vba: bool,
    pub include_formulas: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            sheet: None,
            range: None,
            max_rows: DEFAULT_MAX_ROWS,
            max_cols: DEFAULT_MAX_COLS,
            include_vba: true,
            include_formulas: true,
        }
    }
}

pub fn render_workbook(bytes: &[u8], file_name: &str, opts: &Options) -> Result<String, Error> {
    let data = load_workbook(bytes, opts.sheet.as_deref(), opts.include_vba, None)?;
    let file_name = if file_name.is_empty() {
        "workbook"
    } else {
        file_name
    };

    let mut out = String::new();
    let _ = writeln!(&mut out, "---");
    let _ = writeln!(&mut out, "format: xls2llm/v1");
    let _ = writeln!(&mut out, "source: {}", yaml_scalar(file_name));
    let _ = writeln!(&mut out, "sheets: {}", data.sheet_count);
    let _ = writeln!(&mut out, "defined_names: {}", data.defined_names.len());
    let _ = writeln!(
        &mut out,
        "has_vba: {}",
        if data.vba.has_vba { "true" } else { "false" }
    );
    let _ = writeln!(&mut out, "---");
    let _ = writeln!(&mut out);
    let _ = writeln!(&mut out, "# Workbook: {}", file_name);
    let _ = writeln!(&mut out);
    let _ = writeln!(&mut out, "## Summary");
    let _ = writeln!(&mut out);
    let _ = writeln!(&mut out, "- Source: `{}`", file_name);
    let _ = writeln!(&mut out, "- Sheets: {}", data.sheet_count);
    let _ = writeln!(&mut out, "- Defined names: {}", data.defined_names.len());
    let _ = writeln!(
        &mut out,
        "- VBA: {}",
        if data.vba.has_vba {
            format!("yes ({} modules)", data.vba.modules.len())
        } else {
            "none".to_string()
        }
    );
    let _ = writeln!(&mut out);

    let mut warnings: Vec<String> = Vec::new();
    if let Some(e) = &data.vba.error {
        warnings.push(format!("VBA project could not be read: {}", e));
    }
    if let Some(e) = &data.vba.meta_error {
        warnings.push(format!("VBA metadata could not be read: {}", e));
    }
    if let Some(e) = &data.form_controls_error {
        warnings.push(format!("XLS form controls could not be read: {}", e));
    }

    for sheet in &data.sheets {
        let content = match sheet.content.as_ref() {
            Some(content) => content,
            None => {
                if let Some(e) = &sheet.read_error {
                    warnings.push(format!("Sheet `{}` could not be read: {}", sheet.name, e));
                }
                continue;
            }
        };
        let range = &content.range;
        let formulas = if opts.include_formulas {
            content.formulas.as_ref()
        } else {
            None
        };

        let mut r1;
        let mut c1;
        let mut r2;
        let mut c2;
        if let Some(ref spec) = opts.range {
            let parsed = match parse_range_spec(spec, &data.defined_names) {
                Some(v) => v,
                None => {
                    warnings.push(format!("Invalid --range: {}", spec));
                    continue;
                }
            };
            let (sr1, sc1, sr2, sc2) = match content.bounds {
                Some((s, e)) => (s.0, s.1, e.0, e.1),
                None => (0, 0, 0, 0),
            };
            r1 = parsed.r1.unwrap_or(sr1);
            c1 = parsed.c1.unwrap_or(sc1);
            r2 = parsed.r2.unwrap_or(sr2);
            c2 = parsed.c2.unwrap_or(sc2);
        } else {
            match content.bounds {
                Some((s, e)) => {
                    r1 = s.0;
                    c1 = s.1;
                    r2 = e.0;
                    c2 = e.1;
                }
                None => {
                    let _ = writeln!(&mut out, "## Sheet: {}", sheet.name);
                    let _ = writeln!(&mut out);
                    let _ = writeln!(&mut out, "- Type: {}", sheet.kind);
                    let _ = writeln!(&mut out, "- Visibility: {}", sheet.visibility);
                    let _ = writeln!(&mut out, "- Range: (empty)");
                    let _ = writeln!(&mut out);
                    continue;
                }
            }
        }

        if r1 > r2 {
            std::mem::swap(&mut r1, &mut r2);
        }
        if c1 > c2 {
            std::mem::swap(&mut c1, &mut c2);
        }

        let total_rows = (r2 - r1 + 1) as usize;
        let total_cols = (c2 - c1 + 1) as usize;
        let mut rows_truncated = false;
        let mut cols_truncated = false;
        if total_rows > opts.max_rows {
            r2 = r1 + opts.max_rows as u32 - 1;
            rows_truncated = true;
        }
        if total_cols > opts.max_cols {
            c2 = c1 + opts.max_cols as u32 - 1;
            cols_truncated = true;
        }

        let _ = writeln!(&mut out, "## Sheet: {}", sheet.name);
        let _ = writeln!(&mut out);
        let _ = writeln!(&mut out, "- Type: {}", sheet.kind);
        let _ = writeln!(&mut out, "- Visibility: {}", sheet.visibility);
        let _ = writeln!(
            &mut out,
            "- Range: {}:{}",
            cell_ref(r1, c1),
            cell_ref(r2, c2)
        );
        if rows_truncated || cols_truncated {
            let _ = writeln!(
                &mut out,
                "- Truncated: {} rows / {} columns shown (of {} x {})",
                (r2 - r1 + 1),
                (c2 - c1 + 1),
                total_rows,
                total_cols
            );
        }
        let _ = writeln!(&mut out);

        let _ = writeln!(&mut out, "### Grid");
        let _ = writeln!(&mut out);
        let _ = writeln!(&mut out, "```tsv");
        let _ = write!(&mut out, "\t");
        for c in c1..=c2 {
            if c > c1 {
                let _ = write!(&mut out, "\t");
            }
            let _ = write!(&mut out, "{}", column_name(c as usize + 1));
        }
        let _ = writeln!(&mut out);
        for r in r1..=r2 {
            let _ = write!(&mut out, "{}", r + 1);
            for c in c1..=c2 {
                let _ = write!(&mut out, "\t");
                let value = range.get_value((r, c));
                let formula = formulas
                    .and_then(|fr| fr.get_value((r, c)))
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty());
                let text = if let Some(f) = formula {
                    formula_text(f)
                } else {
                    value.map(data_text).unwrap_or_default()
                };
                let _ = write!(&mut out, "{}", tsv_escape(&text));
            }
            let _ = writeln!(&mut out);
        }
        let _ = writeln!(&mut out, "```");
        let _ = writeln!(&mut out);

        let mut formula_rows = Vec::new();
        if opts.include_formulas {
            for r in r1..=r2 {
                for c in c1..=c2 {
                    if let Some(f) = formulas
                        .and_then(|fr| fr.get_value((r, c)))
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                    {
                        let cached = range.get_value((r, c)).map(data_text).unwrap_or_default();
                        formula_rows.push((cell_ref(r, c), formula_text(f), cached));
                    }
                }
            }
        }
        if !formula_rows.is_empty() {
            let _ = writeln!(&mut out, "### Formula cells");
            let _ = writeln!(&mut out);
            let _ = writeln!(&mut out, "| Ref | Formula | Cached value |");
            let _ = writeln!(&mut out, "|---|---|---|");
            for (r, f, v) in formula_rows {
                let _ = writeln!(
                    &mut out,
                    "| {} | `{}` | {} |",
                    r,
                    md_escape_inline(&f),
                    md_escape_table(&v)
                );
            }
            let _ = writeln!(&mut out);
        }
    }

    let controls: Vec<&xls_forms::XlsFormControl> = data
        .form_controls
        .iter()
        .filter(|c| match opts.sheet {
            Some(ref n) => c.sheet == *n,
            None => true,
        })
        .collect();
    if !controls.is_empty() {
        let _ = writeln!(&mut out, "## Form Controls");
        let _ = writeln!(&mut out);
        let _ = writeln!(
            &mut out,
            "| Sheet | Object | Type | Option index | Checked |"
        );
        let _ = writeln!(&mut out, "|---|---|---|---|---|");
        for c in controls {
            let idx = c
                .option_index
                .map(|v| v.to_string())
                .unwrap_or_else(|| "-".to_string());
            let checked = match c.checked {
                Some(true) => "true",
                Some(false) => "false",
                None => "-",
            };
            let _ = writeln!(
                &mut out,
                "| {} | 0x{:04X} | {} | {} | {} |",
                md_escape_table(&c.sheet),
                c.object_id,
                xls_forms::form_type_name(c.object_type),
                idx,
                checked
            );
        }
        let _ = writeln!(&mut out);
    }

    if !data.defined_names.is_empty() {
        let _ = writeln!(&mut out, "## Defined Names");
        let _ = writeln!(&mut out);
        let _ = writeln!(&mut out, "| Name | Ref |");
        let _ = writeln!(&mut out, "|---|---|");
        for (name, reference) in &data.defined_names {
            let _ = writeln!(
                &mut out,
                "| {} | `{}` |",
                md_escape_table(name),
                md_escape_inline(reference)
            );
        }
        let _ = writeln!(&mut out);
    }

    if data.vba.has_vba && opts.include_vba {
        let _ = writeln!(&mut out, "## VBA Project");
        let _ = writeln!(&mut out);
        let _ = writeln!(&mut out, "- Modules: {}", data.vba.modules.len());
        if let Some(ref meta) = data.vba.meta {
            let _ = writeln!(&mut out, "- Code page: {}", meta.code_page);
            if !meta.project_name.is_empty() {
                let _ = writeln!(
                    &mut out,
                    "- Project: `{}`",
                    md_escape_inline(&meta.project_name)
                );
            }
        }
        if !data.vba.references.is_empty() {
            let _ = writeln!(&mut out, "- References:");
            for (name, desc, path) in &data.vba.references {
                let _ = writeln!(
                    &mut out,
                    "  - `{}` — {}",
                    md_escape_inline(if name.is_empty() { desc } else { name }),
                    md_escape_inline(if desc.is_empty() { path } else { desc })
                );
            }
        }
        let _ = writeln!(&mut out);
        for module in &data.vba.modules {
            let _ = writeln!(&mut out, "### Module: {}", module.name);
            let _ = writeln!(&mut out);
            let _ = writeln!(&mut out, "- Name: `{}`", md_escape_inline(&module.name));
            if let Some(m) = &module.meta {
                if !m.stream.is_empty() && m.stream != module.name {
                    let _ = writeln!(&mut out, "- Stream: `{}`", md_escape_inline(&m.stream));
                }
                let _ = writeln!(&mut out, "- Kind: {}", vba::module_kind_name(m.kind));
                let _ = writeln!(&mut out, "- Offset: {}", m.offset);
                if m.read_only {
                    let _ = writeln!(&mut out, "- Read only: true");
                }
                if m.private {
                    let _ = writeln!(&mut out, "- Private: true");
                }
            }
            let code = &module.code;
            let _ = writeln!(&mut out, "- Lines: {}", code.lines().count());
            let _ = writeln!(&mut out);
            let fence = code_fence(code);
            let _ = writeln!(&mut out, "{}vb", fence);
            let _ = writeln!(&mut out, "{}", code);
            if !code.ends_with('\n') {
                let _ = writeln!(&mut out);
            }
            let _ = writeln!(&mut out, "{}", fence);
            let _ = writeln!(&mut out);
        }
    }

    if opts.include_vba && !data.vba.modules.is_empty() {
        let diagnostics = &data.vba.diagnostics;
        let errors = diagnostics.iter().filter(|d| d.severity == "error").count();
        let warnings_count = diagnostics
            .iter()
            .filter(|d| d.severity == "warning")
            .count();
        let _ = writeln!(&mut out, "## VBA Static Analysis");
        let _ = writeln!(&mut out);
        let _ = writeln!(&mut out, "- Errors: {}", errors);
        let _ = writeln!(&mut out, "- Warnings: {}", warnings_count);
        if diagnostics.is_empty() {
            let _ = writeln!(&mut out, "- Diagnostics: none");
        } else {
            let _ = writeln!(&mut out);
            let _ = writeln!(&mut out, "| Module | Line | Severity | Code | Message |");
            let _ = writeln!(&mut out, "|---|---|---|---|---|");
            for d in diagnostics {
                let _ = writeln!(
                    &mut out,
                    "| {} | {} | {} | {} | {} |",
                    md_escape_table(&d.module),
                    d.line,
                    d.severity,
                    d.code,
                    md_escape_table(&d.message)
                );
            }
        }
        let _ = writeln!(&mut out);
    }

    if !warnings.is_empty() {
        let _ = writeln!(&mut out, "## Warnings");
        let _ = writeln!(&mut out);
        for w in warnings {
            let _ = writeln!(&mut out, "- {}", md_escape_inline(&w));
        }
        let _ = writeln!(&mut out);
    }

    Ok(out)
}

/// セルの数式を表示用の文字列にする（先頭の `=` を補う）。
fn formula_text(f: &str) -> String {
    if f.starts_with('=') {
        f.to_string()
    } else {
        format!("={}", f)
    }
}

/// セルの値を Markdown / JSON の両方で扱いやすい形に正規化したもの。
enum CellValue {
    Empty,
    Text(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Error(String),
}

impl CellValue {
    fn from_data(v: Option<&Data>) -> CellValue {
        match v {
            None | Some(Data::Empty) => CellValue::Empty,
            Some(Data::String(s)) => CellValue::Text(s.clone()),
            Some(Data::Int(i)) => CellValue::Int(*i),
            Some(Data::Float(f)) => CellValue::Float(*f),
            Some(Data::Bool(b)) => CellValue::Bool(*b),
            Some(Data::DateTime(dt)) => CellValue::Float(dt.as_f64()),
            Some(Data::DateTimeIso(s)) | Some(Data::DurationIso(s)) => CellValue::Text(s.clone()),
            Some(Data::Error(e)) => CellValue::Error(e.to_string()),
        }
    }

    fn to_text(&self) -> String {
        match self {
            CellValue::Empty => String::new(),
            CellValue::Text(s) => s.clone(),
            CellValue::Int(i) => i.to_string(),
            CellValue::Float(f) => f.to_string(),
            CellValue::Bool(b) => {
                if *b {
                    "TRUE".to_string()
                } else {
                    "FALSE".to_string()
                }
            }
            CellValue::Error(e) => e.clone(),
        }
    }

    fn to_json(&self) -> Json {
        match self {
            CellValue::Empty => Json::Null,
            CellValue::Text(s) => Json::str(s.clone()),
            CellValue::Int(i) => Json::int(*i),
            CellValue::Float(f) => Json::float(*f),
            CellValue::Bool(b) => Json::bool(*b),
            CellValue::Error(e) => Json::str(e.clone()),
        }
    }
}

fn data_text(v: &Data) -> String {
    CellValue::from_data(Some(v)).to_text()
}

fn tsv_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out
}

fn md_escape_table(s: &str) -> String {
    s.replace('|', "\\|")
        .replace('\n', "<br>")
        .replace('\r', "")
}

fn md_escape_inline(s: &str) -> String {
    s.replace('`', "\\`").replace('\n', " ").replace('\r', "")
}

fn yaml_scalar(s: &str) -> String {
    if s.chars()
        .all(|c| c.is_ascii_alphanumeric() || "._-/".contains(c))
    {
        s.to_string()
    } else {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

fn code_fence(code: &str) -> String {
    let mut fence = "```".to_string();
    while code.contains(&fence) {
        fence.push('`');
    }
    fence
}

/// `--range` の指定を 0 始まりの境界に分解したもの。`None` は元の使用範囲を引き継ぐ。
#[derive(Debug, Clone, Copy)]
struct RangeSpec {
    r1: Option<u32>,
    c1: Option<u32>,
    r2: Option<u32>,
    c2: Option<u32>,
}

fn parse_range_spec(spec: &str, defined_names: &[(String, String)]) -> Option<RangeSpec> {
    let mut text = spec.trim().to_string();
    if let Some((_, f)) = defined_names
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(&text))
    {
        text = f.clone();
    }
    if text.starts_with('=') {
        text = text[1..].to_string();
    }
    if let Some(pos) = text.rfind('!') {
        text = text[pos + 1..].to_string();
    }
    text = text.replace('$', "");
    let parts: Vec<&str> = text.split(':').collect();
    if parts.is_empty() || parts.len() > 2 {
        return None;
    }

    let mut bounds: Vec<(Option<u32>, Option<u32>)> = Vec::new();
    for part in parts {
        if let Some((r, c)) = parse_a1(part) {
            bounds.push((Some(r - 1), Some(c - 1)));
        } else {
            let c = parse_col(part)?;
            bounds.push((None, Some(c - 1)));
        }
    }
    let (r1, c1) = bounds[0];
    let (r2, c2) = if bounds.len() == 2 {
        bounds[1]
    } else {
        (r1, c1)
    };
    Some(RangeSpec { r1, c1, r2, c2 })
}

fn data_json(v: Option<&Data>) -> Json {
    CellValue::from_data(v).to_json()
}

pub fn form_control_json(c: &xls_forms::XlsFormControl) -> Json {
    Json::object(vec![
        ("sheet", Json::str(c.sheet.clone())),
        ("objectId", Json::int(c.object_id)),
        ("objectType", Json::int(c.object_type)),
        ("kind", Json::str(xls_forms::form_type_name(c.object_type))),
        ("optionIndex", Json::opt_size(c.option_index)),
        (
            "checked",
            match c.checked {
                Some(v) => Json::bool(v),
                None => Json::Null,
            },
        ),
    ])
}

/// Structured workbook data for applications such as msd-document-validator.
///
/// `rows` contains values only (null for empty cells), matching a 2-D
/// worksheet view. Formulas and form controls are exposed separately.
pub fn parse_workbook_json(bytes: &[u8]) -> Result<String, Error> {
    let data = load_workbook(bytes, None, true, Some(MAX_JSON_CELLS))?;
    // 警告の順序は従来どおり（フォームコントロール → VBA メタデータ → VBA 本体 → シート）。
    let mut warnings: Vec<String> = Vec::new();
    if let Some(e) = &data.form_controls_error {
        warnings.push(format!("XLS form controls could not be read: {}", e));
    }
    if let Some(e) = &data.vba.meta_error {
        warnings.push(format!("VBA metadata could not be read: {}", e));
    }
    if let Some(e) = &data.vba.error {
        warnings.push(format!("VBA project could not be read: {}", e));
    }

    let mut sheets: Vec<Json> = Vec::new();
    for sheet in &data.sheets {
        let content = match sheet.content.as_ref() {
            Some(content) => content,
            None => {
                if let Some(e) = &sheet.read_error {
                    warnings.push(format!("Sheet `{}` could not be read: {}", sheet.name, e));
                }
                sheets.push(Json::object(vec![
                    ("name", Json::str(sheet.name.clone())),
                    ("type", Json::str(sheet.kind.clone())),
                    ("visibility", Json::str(sheet.visibility.clone())),
                    ("range", Json::Null),
                    ("rows", Json::array(Vec::new())),
                    ("formulas", Json::array(Vec::new())),
                ]));
                continue;
            }
        };

        let mut rows: Vec<Json> = Vec::new();
        let mut formulas: Vec<Json> = Vec::new();
        let range_ref = match content.bounds {
            Some((s, e)) => {
                for r in 0..=e.0 {
                    let mut row = Vec::with_capacity(e.1 as usize + 1);
                    for c in 0..=e.1 {
                        row.push(data_json(content.range.get_value((r, c))));
                    }
                    rows.push(Json::array(row));
                }
                if let Some(fr) = content.formulas.as_ref() {
                    for r in s.0..=e.0 {
                        for c in s.1..=e.1 {
                            if let Some(f) = fr
                                .get_value((r, c))
                                .map(|s| s.trim())
                                .filter(|s| !s.is_empty())
                            {
                                formulas.push(Json::object(vec![
                                    ("ref", Json::str(cell_ref(r, c))),
                                    ("formula", Json::str(formula_text(f))),
                                ]));
                            }
                        }
                    }
                }
                Some(format!("{}:{}", cell_ref(s.0, s.1), cell_ref(e.0, e.1)))
            }
            None => {
                warnings.push(format!("Sheet `{}` is empty", sheet.name));
                None
            }
        };

        sheets.push(Json::object(vec![
            ("name", Json::str(sheet.name.clone())),
            ("type", Json::str(sheet.kind.clone())),
            ("visibility", Json::str(sheet.visibility.clone())),
            (
                "range",
                match range_ref {
                    Some(v) => Json::str(v),
                    None => Json::Null,
                },
            ),
            ("rows", Json::array(rows)),
            ("formulas", Json::array(formulas)),
        ]));
    }

    let vba_diagnostics: Vec<Json> = data
        .vba
        .diagnostics
        .iter()
        .map(|d| {
            Json::object(vec![
                ("module", Json::str(d.module.clone())),
                ("line", Json::size(d.line)),
                ("severity", Json::str(d.severity)),
                ("code", Json::str(d.code)),
                ("message", Json::str(d.message.clone())),
            ])
        })
        .collect();
    let vba_references: Vec<Json> = data
        .vba
        .references
        .iter()
        .map(|(name, description, path)| {
            Json::object(vec![
                ("name", Json::str(name.clone())),
                ("description", Json::str(description.clone())),
                ("path", Json::str(path.clone())),
            ])
        })
        .collect();
    let vba_modules: Vec<Json> = data
        .vba
        .modules
        .iter()
        .map(|m| {
            let mut fields: Vec<(&str, Json)> = vec![
                ("name", Json::str(m.name.clone())),
                ("code", Json::str(m.code.clone())),
            ];
            if let Some(meta) = &m.meta {
                fields.push(("stream", Json::str(meta.stream.clone())));
                fields.push(("kind", Json::str(vba::module_kind_name(meta.kind))));
                fields.push(("offset", Json::int(meta.offset)));
                fields.push(("readonly", Json::bool(meta.read_only)));
                fields.push(("private", Json::bool(meta.private)));
            }
            Json::object(fields)
        })
        .collect();
    let controls: Vec<Json> = data.form_controls.iter().map(form_control_json).collect();
    let defined_names_json: Vec<Json> = data
        .defined_names
        .iter()
        .map(|(n, r)| {
            Json::object(vec![
                ("name", Json::str(n.clone())),
                ("ref", Json::str(r.clone())),
            ])
        })
        .collect();

    let out = Json::object(vec![
        ("format", Json::str("xls2llm-workbook/v1")),
        ("sheets", Json::array(sheets)),
        ("definedNames", Json::array(defined_names_json)),
        ("hasVba", Json::bool(data.vba.has_vba)),
        (
            "vba",
            Json::object(vec![
                (
                    "codePage",
                    Json::opt_int(data.vba.meta.as_ref().map(|m| m.code_page)),
                ),
                (
                    "projectName",
                    Json::opt_str(data.vba.meta.as_ref().map(|m| m.project_name.as_str())),
                ),
                ("references", Json::array(vba_references)),
                ("modules", Json::array(vba_modules)),
                ("diagnostics", Json::array(vba_diagnostics)),
            ]),
        ),
        ("formControls", Json::array(controls)),
        (
            "warnings",
            Json::array(warnings.into_iter().map(Json::str).collect()),
        ),
    ]);
    Ok(out.to_json_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        format!(
            "{}/../../../tests/fixtures/{}",
            env!("CARGO_MANIFEST_DIR"),
            name
        )
    }

    #[test]
    fn renders_single_markdown_document() {
        let opts = Options::default();
        let md = render_workbook(
            &std::fs::read(fixture("eval.xlsx")).unwrap(),
            "eval.xlsx",
            &opts,
        )
        .unwrap();
        assert!(md.starts_with("---\nformat: xls2llm/v1\n"));
        assert!(md.contains("# Workbook: eval.xlsx"));
        assert!(md.contains("## Sheet: Data"));
        assert!(md.contains("### Grid"));
        assert!(md.contains("## Defined Names"));
        assert!(md.contains("MyRange"));
        assert!(md.contains("=SUM(A1:A3)"));
    }

    #[test]
    fn sheet_filter_and_range() {
        let mut opts = Options::default();
        opts.sheet = Some("Data".to_string());
        opts.range = Some("A1:B2".to_string());
        let md = render_workbook(
            &std::fs::read(fixture("eval.xlsx")).unwrap(),
            "eval.xlsx",
            &opts,
        )
        .unwrap();
        assert!(md.contains("## Sheet: Data"));
        assert!(!md.contains("## Sheet: Other"));
        assert!(md.contains("A1:B2"));
    }

    #[test]
    fn parses_structured_workbook_json() {
        let bytes = std::fs::read(fixture("eval.xlsx")).unwrap();
        let text = parse_workbook_json(&bytes).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["format"], "xls2llm-workbook/v1");
        assert_eq!(value["sheets"][0]["name"], "Data");
        assert_eq!(value["sheets"][0]["rows"][0][0].as_f64(), Some(1.0));
        assert!(value["sheets"][0]["formulas"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["formula"] == "=SUM(A1:A3)"));
    }

    #[test]
    fn reads_xls_without_form_controls() {
        let controls =
            xls_forms::read_xls_form_controls_bytes(&std::fs::read(fixture("eval.xls")).unwrap())
                .unwrap();
        assert!(controls.is_empty());
    }

    #[test]
    fn loader_enforces_json_cell_budget() {
        let bytes = std::fs::read(fixture("eval.xlsx")).unwrap();
        let err = match crate::workbook::load_workbook(&bytes, None, true, Some(10)) {
            Err(e) => e,
            Ok(_) => panic!("expected TooLarge"),
        };
        assert!(matches!(err, Error::TooLarge(_)));
        assert!(crate::workbook::load_workbook(&bytes, None, true, Some(1_000_000)).is_ok());
        // 複数シートの累計: Data 11x11 = 121、Other 1x2 = 2 → 合計 123。
        assert!(crate::workbook::load_workbook(&bytes, None, true, Some(123)).is_ok());
        assert!(matches!(
            crate::workbook::load_workbook(&bytes, None, true, Some(122)),
            Err(Error::TooLarge(_))
        ));
    }

    #[test]
    fn formatting_only_far_cells_do_not_count_toward_json_budget() {
        // A1 に値、XFD1048576 に書式だけのセルがあるシート（使用範囲は A1 のみ）。
        let bytes = std::fs::read(fixture("farformat.xlsx")).unwrap();
        let data = crate::workbook::load_workbook(&bytes, None, true, Some(10)).unwrap();
        assert_eq!(data.sheets.len(), 1);
        let json = parse_workbook_json(&bytes).unwrap();
        assert!(json.contains("\"range\":\"A1:A1\""), "{}", json);
    }

    #[test]
    fn full_column_range_is_clamped_to_used_range() {
        let mut opts = Options::default();
        opts.sheet = Some("シート".to_string());
        opts.range = Some("$F:$H".to_string());
        let md = render_workbook(
            &std::fs::read(fixture("fullcol.xlsx")).unwrap(),
            "fullcol.xlsx",
            &opts,
        )
        .unwrap();
        assert!(md.contains("## Sheet: シート"));
        assert!(md.contains("key\tname\tvalue"));
        assert!(md.contains("Alice"));
    }
}
