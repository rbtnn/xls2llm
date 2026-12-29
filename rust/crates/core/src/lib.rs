use calamine::{open_workbook_auto_from_rs, Data, Reader, SheetType, SheetVisible};
use std::fmt::Write as FmtWrite;

use crate::json::Json;

pub mod formula;
mod json;
pub mod vba;
pub mod vba_lint;
pub mod xls_forms;
mod zipread;

const DEFAULT_MAX_ROWS: usize = 500;
const DEFAULT_MAX_COLS: usize = 100;

/// calamine 0.41 の `worksheet_range` はキャッシュ値のない数式セルを
/// 範囲に含めないため、値の範囲と数式の範囲の和集合を表示範囲とする。
fn union_bounds(
    range: &calamine::Range<Data>,
    formula: Option<&calamine::Range<String>>,
) -> Option<((u32, u32), (u32, u32))> {
    let mut bounds = match (range.start(), range.end()) {
        (Some(s), Some(e)) => Some((s, e)),
        _ => None,
    };
    if let Some(f) = formula {
        if let (Some(s), Some(e)) = (f.start(), f.end()) {
            bounds = Some(match bounds {
                Some((bs, be)) => (
                    (bs.0.min(s.0), bs.1.min(s.1)),
                    (be.0.max(e.0), be.1.max(e.1)),
                ),
                None => (s, e),
            });
        }
    }
    bounds
}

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

pub fn render_workbook(
    bytes: &[u8],
    file_name: &str,
    opts: &Options,
) -> Result<String, Box<dyn std::error::Error>> {
    let mut wb = open_workbook_auto_from_rs(std::io::Cursor::new(bytes))?;
    let file_name = if file_name.is_empty() {
        "workbook"
    } else {
        file_name
    };
    let sheets_meta: Vec<(String, SheetType, SheetVisible)> = wb
        .sheets_metadata()
        .iter()
        .map(|s| (s.name.clone(), s.typ, s.visible))
        .collect();
    let all_sheet_names = wb.sheet_names();
    let defined_names: Vec<(String, String)> = wb
        .defined_names()
        .iter()
        .map(|(n, r)| (n.clone(), r.clone()))
        .collect();

    if let Some(ref wanted) = opts.sheet {
        if !all_sheet_names.iter().any(|n| n == wanted) {
            return Err(format!("sheet not found: {}", wanted).into());
        }
    }

    let mut vba_meta_warning: Option<String> = None;
    let vba_meta = match vba::read_vba_metadata(bytes) {
        Ok(v) => v,
        Err(e) => {
            vba_meta_warning = Some(e);
            None
        }
    };
    let vba_result = wb.vba_project();
    let has_vba = matches!(vba_result, Ok(Some(_))) || vba_meta.is_some();
    let mut vba_refs: Vec<(String, String, String)> = Vec::new();
    let mut vba_modules: Vec<(String, String, Option<vba::VbaModuleMeta>)> = Vec::new();
    let mut vba_error: Option<String> = None;
    if opts.include_vba {
        match vba_result {
            Ok(Some(project)) => {
                for r in project.get_references() {
                    vba_refs.push((
                        r.name.clone(),
                        r.description.clone(),
                        r.path.to_string_lossy().to_string(),
                    ));
                }
                for name in project.get_module_names() {
                    let code = project.get_module(name).unwrap_or_default();
                    let meta = vba_meta.as_ref().and_then(|p| {
                        p.modules
                            .iter()
                            .find(|m| m.name == name || m.stream == name)
                            .cloned()
                    });
                    vba_modules.push((name.to_string(), code, meta));
                }
            }
            Ok(None) => {}
            Err(e) => vba_error = Some(e.to_string()),
        }
    }

    let mut out = String::new();
    let _ = writeln!(&mut out, "---");
    let _ = writeln!(&mut out, "format: xls2llm/v1");
    let _ = writeln!(&mut out, "source: {}", yaml_scalar(file_name));
    let _ = writeln!(&mut out, "sheets: {}", all_sheet_names.len());
    let _ = writeln!(&mut out, "defined_names: {}", defined_names.len());
    let _ = writeln!(
        &mut out,
        "has_vba: {}",
        if has_vba { "true" } else { "false" }
    );
    let _ = writeln!(&mut out, "---");
    let _ = writeln!(&mut out);
    let _ = writeln!(&mut out, "# Workbook: {}", file_name);
    let _ = writeln!(&mut out);
    let _ = writeln!(&mut out, "## Summary");
    let _ = writeln!(&mut out);
    let _ = writeln!(&mut out, "- Source: `{}`", file_name);
    let _ = writeln!(&mut out, "- Sheets: {}", all_sheet_names.len());
    let _ = writeln!(&mut out, "- Defined names: {}", defined_names.len());
    let _ = writeln!(
        &mut out,
        "- VBA: {}",
        if has_vba {
            format!("yes ({} modules)", vba_modules.len())
        } else {
            "none".to_string()
        }
    );
    let _ = writeln!(&mut out);

    let selected: Vec<String> = match opts.sheet {
        Some(ref name) => vec![name.clone()],
        None => all_sheet_names.clone(),
    };

    let mut warnings: Vec<String> = Vec::new();
    if let Some(ref e) = vba_error {
        warnings.push(format!("VBA project could not be read: {}", e));
    }
    if let Some(ref e) = vba_meta_warning {
        warnings.push(format!("VBA metadata could not be read: {}", e));
    }

    let form_controls = if xls_forms::is_xls_cfb_bytes(bytes) {
        match xls_forms::read_xls_form_controls_bytes(bytes) {
            Ok(v) => v,
            Err(e) => {
                warnings.push(format!("XLS form controls could not be read: {}", e));
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };

    for name in selected {
        let (typ, visible) = sheets_meta
            .iter()
            .find(|(n, _, _)| n == &name)
            .map(|(_, t, v)| (format!("{:?}", t), format!("{:?}", v)))
            .unwrap_or_else(|| ("unknown".to_string(), "unknown".to_string()));

        let range = match wb.worksheet_range(&name) {
            Ok(r) => r,
            Err(e) => {
                warnings.push(format!("Sheet `{}` could not be read: {}", name, e));
                continue;
            }
        };

        // 表示範囲の計算には数式セルの位置も必要（--no-formulas でも範囲は変わらない）
        let formula_bounds = wb.worksheet_formula(&name).ok();
        let formula_range = if opts.include_formulas {
            formula_bounds.as_ref()
        } else {
            None
        };

        let mut r1;
        let mut c1;
        let mut r2;
        let mut c2;
        if let Some(ref spec) = opts.range {
            let (a, b, c, d) = match parse_range_spec(spec, &defined_names) {
                Some(v) => v,
                None => {
                    warnings.push(format!("Invalid --range: {}", spec));
                    continue;
                }
            };
            let (sr1, sc1, sr2, sc2) = match union_bounds(&range, formula_bounds.as_ref()) {
                Some((s, e)) => (s.0, s.1, e.0, e.1),
                None => (0, 0, 0, 0),
            };
            r1 = a.unwrap_or(sr1);
            c1 = b.unwrap_or(sc1);
            r2 = c.unwrap_or(sr2);
            c2 = d.unwrap_or(sc2);
        } else {
            match union_bounds(&range, formula_bounds.as_ref()) {
                Some((s, e)) => {
                    r1 = s.0;
                    c1 = s.1;
                    r2 = e.0;
                    c2 = e.1;
                }
                _ => {
                    let _ = writeln!(&mut out, "## Sheet: {}", name);
                    let _ = writeln!(&mut out);
                    let _ = writeln!(&mut out, "- Type: {}", typ);
                    let _ = writeln!(&mut out, "- Visibility: {}", visible);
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

        let _ = writeln!(&mut out, "## Sheet: {}", name);
        let _ = writeln!(&mut out);
        let _ = writeln!(&mut out, "- Type: {}", typ);
        let _ = writeln!(&mut out, "- Visibility: {}", visible);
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
                let formula = formula_range
                    .and_then(|fr| fr.get_value((r, c)))
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty());
                let text = if let Some(f) = formula {
                    if f.starts_with('=') {
                        f.to_string()
                    } else {
                        format!("={}", f)
                    }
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
                    if let Some(f) = formula_range
                        .and_then(|fr| fr.get_value((r, c)))
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                    {
                        let cached = range.get_value((r, c)).map(data_text).unwrap_or_default();
                        let f = if f.starts_with('=') {
                            f.to_string()
                        } else {
                            format!("={}", f)
                        };
                        formula_rows.push((cell_ref(r, c), f, cached));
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

    let controls: Vec<&xls_forms::XlsFormControl> = form_controls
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

    if !defined_names.is_empty() {
        let _ = writeln!(&mut out, "## Defined Names");
        let _ = writeln!(&mut out);
        let _ = writeln!(&mut out, "| Name | Ref |");
        let _ = writeln!(&mut out, "|---|---|");
        for (name, reference) in &defined_names {
            let _ = writeln!(
                &mut out,
                "| {} | `{}` |",
                md_escape_table(name),
                md_escape_inline(reference)
            );
        }
        let _ = writeln!(&mut out);
    }

    let vba_diagnostics = if opts.include_vba {
        let sources: Vec<(String, String)> = vba_modules
            .iter()
            .map(|(name, code, _)| (name.clone(), code.clone()))
            .collect();
        vba_lint::analyze_modules(&sources)
    } else {
        Vec::new()
    };

    if has_vba && opts.include_vba {
        let _ = writeln!(&mut out, "## VBA Project");
        let _ = writeln!(&mut out);
        let _ = writeln!(&mut out, "- Modules: {}", vba_modules.len());
        if let Some(ref meta) = vba_meta {
            let _ = writeln!(&mut out, "- Code page: {}", meta.code_page);
            if !meta.project_name.is_empty() {
                let _ = writeln!(
                    &mut out,
                    "- Project: `{}`",
                    md_escape_inline(&meta.project_name)
                );
            }
        }
        if !vba_refs.is_empty() {
            let _ = writeln!(&mut out, "- References:");
            for (name, desc, path) in &vba_refs {
                let _ = writeln!(
                    &mut out,
                    "  - `{}` — {}",
                    md_escape_inline(if name.is_empty() { desc } else { name }),
                    md_escape_inline(if desc.is_empty() { path } else { desc })
                );
            }
        }
        let _ = writeln!(&mut out);
        for (name, code, meta) in &vba_modules {
            let _ = writeln!(&mut out, "### Module: {}", name);
            let _ = writeln!(&mut out);
            let _ = writeln!(&mut out, "- Name: `{}`", md_escape_inline(name));
            if let Some(m) = meta {
                if !m.stream.is_empty() && m.stream != *name {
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

    if opts.include_vba && !vba_modules.is_empty() {
        let errors = vba_diagnostics
            .iter()
            .filter(|d| d.severity == "error")
            .count();
        let warnings_count = vba_diagnostics
            .iter()
            .filter(|d| d.severity == "warning")
            .count();
        let _ = writeln!(&mut out, "## VBA Static Analysis");
        let _ = writeln!(&mut out);
        let _ = writeln!(&mut out, "- Errors: {}", errors);
        let _ = writeln!(&mut out, "- Warnings: {}", warnings_count);
        if vba_diagnostics.is_empty() {
            let _ = writeln!(&mut out, "- Diagnostics: none");
        } else {
            let _ = writeln!(&mut out);
            let _ = writeln!(&mut out, "| Module | Line | Severity | Code | Message |");
            let _ = writeln!(&mut out, "|---|---|---|---|---|");
            for d in &vba_diagnostics {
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

fn data_text(v: &Data) -> String {
    match v {
        Data::Empty => String::new(),
        Data::String(s) => s.clone(),
        Data::Int(i) => i.to_string(),
        Data::Float(f) => f.to_string(),
        Data::Bool(b) => {
            if *b {
                "TRUE".to_string()
            } else {
                "FALSE".to_string()
            }
        }
        Data::DateTime(dt) => dt.as_f64().to_string(),
        Data::DateTimeIso(s) => s.clone(),
        Data::DurationIso(s) => s.clone(),
        Data::Error(e) => e.to_string(),
    }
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

fn cell_ref(row: u32, col: u32) -> String {
    format!("{}{}", column_name(col as usize + 1), row + 1)
}

fn column_name(mut n: usize) -> String {
    let mut s = String::new();
    while n > 0 {
        let r = (n - 1) % 26;
        s.insert(0, (b'A' + r as u8) as char);
        n = (n - 1) / 26;
    }
    s
}

fn parse_range_spec(
    spec: &str,
    defined_names: &[(String, String)],
) -> Option<(Option<u32>, Option<u32>, Option<u32>, Option<u32>)> {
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
        } else if let Some(c) = parse_col(part) {
            bounds.push((None, Some(c - 1)));
        } else {
            return None;
        }
    }
    let (r1, c1) = bounds[0];
    let (r2, c2) = if bounds.len() == 2 {
        bounds[1]
    } else {
        (r1, c1)
    };
    Some((r1, c1, r2, c2))
}

fn parse_a1(s: &str) -> Option<(u32, u32)> {
    let s = s.trim();
    let mut col = 0u32;
    let mut i = 0usize;
    while i < s.len() && s.as_bytes()[i].is_ascii_alphabetic() {
        let c = s.as_bytes()[i].to_ascii_uppercase();
        col = col * 26 + (c - b'A' + 1) as u32;
        i += 1;
    }
    if col == 0 || i == s.len() {
        return None;
    }
    let row: u32 = s[i..].parse().ok()?;
    if row == 0 {
        return None;
    }
    Some((row, col))
}

fn parse_col(s: &str) -> Option<u32> {
    let s = s.trim();
    let mut col = 0u32;
    for b in s.as_bytes() {
        if !b.is_ascii_alphabetic() {
            return None;
        }
        col = col * 26 + (b.to_ascii_uppercase() - b'A' + 1) as u32;
    }
    if col == 0 {
        None
    } else {
        Some(col)
    }
}

fn data_json(v: Option<&Data>) -> Json {
    match v {
        None | Some(Data::Empty) => Json::Null,
        Some(Data::Int(i)) => Json::int(*i),
        Some(Data::Float(f)) => Json::float(*f),
        Some(Data::String(s)) => Json::str(s.clone()),
        Some(Data::Bool(b)) => Json::bool(*b),
        Some(Data::DateTime(dt)) => Json::float(dt.as_f64()),
        Some(Data::DateTimeIso(s)) => Json::str(s.clone()),
        Some(Data::DurationIso(s)) => Json::str(s.clone()),
        Some(Data::Error(e)) => Json::str(e.to_string()),
    }
}

fn form_control_json(c: &xls_forms::XlsFormControl) -> Json {
    Json::object(vec![
        ("sheet", Json::str(c.sheet.clone())),
        ("objectId", Json::int(c.object_id)),
        ("objectType", Json::int(c.object_type)),
        ("kind", Json::str(xls_forms::form_type_name(c.object_type))),
        ("optionIndex", Json::opt_size(c.option_index)),
        ("checked", match c.checked {
            Some(v) => Json::bool(v),
            None => Json::Null,
        }),
    ])
}

/// Structured workbook data for applications such as msd-document-validator.
///
/// `rows` contains values only (null for empty cells), matching a 2-D
/// worksheet view. Formulas and form controls are exposed separately.
pub fn parse_workbook_json(bytes: &[u8]) -> Result<String, Box<dyn std::error::Error>> {
    let mut wb = open_workbook_auto_from_rs(std::io::Cursor::new(bytes))?;
    let sheets_meta: Vec<(String, SheetType, SheetVisible)> = wb
        .sheets_metadata()
        .iter()
        .map(|s| (s.name.clone(), s.typ, s.visible))
        .collect();
    let sheet_names = wb.sheet_names();
    let defined_names: Vec<(String, String)> = wb
        .defined_names()
        .iter()
        .map(|(n, r)| (n.clone(), r.clone()))
        .collect();

    let mut warnings: Vec<String> = Vec::new();
    let form_controls = if xls_forms::is_xls_cfb_bytes(bytes) {
        match xls_forms::read_xls_form_controls_bytes(bytes) {
            Ok(v) => v,
            Err(e) => {
                warnings.push(format!("XLS form controls could not be read: {}", e));
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };

    let vba_meta = match vba::read_vba_metadata(bytes) {
        Ok(v) => v,
        Err(e) => {
            warnings.push(format!("VBA metadata could not be read: {}", e));
            None
        }
    };
    let mut vba_references: Vec<Json> = Vec::new();
    let mut vba_modules: Vec<Json> = Vec::new();
    let mut vba_sources: Vec<(String, String)> = Vec::new();
    let vba_result = wb.vba_project();
    let has_vba = matches!(vba_result, Ok(Some(_))) || vba_meta.is_some();
    match vba_result {
        Ok(Some(project)) => {
            for r in project.get_references() {
                vba_references.push(Json::object(vec![
                    ("name", Json::str(r.name.clone())),
                    ("description", Json::str(r.description.clone())),
                    ("path", Json::str(r.path.to_string_lossy().to_string())),
                ]));
            }
                for name in project.get_module_names() {
                    let code = project.get_module(name).unwrap_or_default();
                    vba_sources.push((name.to_string(), code.clone()));
                    if let Some(meta) = vba_meta.as_ref().and_then(|p| {
                        p.modules
                            .iter()
                            .find(|m| m.name == name || m.stream == name)
                    }) {
                        vba_modules.push(Json::object(vec![
                            ("name", Json::str(name.to_string())),
                            ("code", Json::str(code)),
                            ("stream", Json::str(meta.stream.clone())),
                            ("kind", Json::str(vba::module_kind_name(meta.kind))),
                            ("offset", Json::int(meta.offset)),
                            ("readonly", Json::bool(meta.read_only)),
                            ("private", Json::bool(meta.private)),
                        ]));
                    } else {
                        vba_modules.push(Json::object(vec![
                            ("name", Json::str(name.to_string())),
                            ("code", Json::str(code)),
                        ]));
                    }
            }
        }
        Ok(None) => {}
        Err(e) => warnings.push(format!("VBA project could not be read: {}", e)),
    }

    let mut sheets: Vec<Json> = Vec::new();
    for name in &sheet_names {
        let (typ, visible) = sheets_meta
            .iter()
            .find(|(n, _, _)| n == name)
            .map(|(_, t, v)| (format!("{:?}", t), format!("{:?}", v)))
            .unwrap_or_else(|| ("unknown".to_string(), "unknown".to_string()));

        let range = match wb.worksheet_range(name) {
            Ok(r) => r,
            Err(e) => {
                warnings.push(format!("Sheet `{}` could not be read: {}", name, e));
                sheets.push(Json::object(vec![
                    ("name", Json::str(name.clone())),
                    ("type", Json::str(typ)),
                    ("visibility", Json::str(visible)),
                    ("range", Json::Null),
                    ("rows", Json::array(Vec::new())),
                    ("formulas", Json::array(Vec::new())),
                ]));
                continue;
            }
        };

        let mut rows: Vec<Vec<Json>> = Vec::new();
        let mut formulas: Vec<Json> = Vec::new();
        let formula_range = wb.worksheet_formula(name).ok();
        let range_ref = match union_bounds(&range, formula_range.as_ref()) {
            Some((s, e)) => {
                for r in 0..=e.0 {
                    let mut row = Vec::with_capacity(e.1 as usize + 1);
                    for c in 0..=e.1 {
                        row.push(data_json(range.get_value((r, c))));
                    }
                    rows.push(row);
                }
                if let Some(fr) = formula_range {
                    for r in s.0..=e.0 {
                        for c in s.1..=e.1 {
                            if let Some(f) = fr
                                .get_value((r, c))
                                .map(|s| s.trim())
                                .filter(|s| !s.is_empty())
                            {
                                let f = if f.starts_with('=') {
                                    f.to_string()
                                } else {
                                    format!("={}", f)
                                };
                                formulas.push(Json::object(vec![
                                    ("ref", Json::str(cell_ref(r, c))),
                                    ("formula", Json::str(f)),
                                ]));
                            }
                        }
                    }
                }
                Some(format!("{}:{}", cell_ref(s.0, s.1), cell_ref(e.0, e.1)))
            }
            _ => {
                warnings.push(format!("Sheet `{}` is empty", name));
                None
            }
        };

        sheets.push(Json::object(vec![
            ("name", Json::str(name.clone())),
            ("type", Json::str(typ)),
            ("visibility", Json::str(visible)),
            ("range", match range_ref {
                Some(v) => Json::str(v),
                None => Json::Null,
            }),
            ("rows", Json::array(rows.into_iter().map(Json::array).collect())),
            ("formulas", Json::array(formulas)),
        ]));
    }

    let vba_diagnostics: Vec<Json> = vba_lint::analyze_modules(&vba_sources)
        .into_iter()
        .map(|d| {
            Json::object(vec![
                ("module", Json::str(d.module)),
                ("line", Json::size(d.line)),
                ("severity", Json::str(d.severity)),
                ("code", Json::str(d.code)),
                ("message", Json::str(d.message)),
            ])
        })
        .collect();
    let controls: Vec<Json> = form_controls.iter().map(form_control_json).collect();
    let defined_names_json: Vec<Json> = defined_names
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
        ("hasVba", Json::bool(has_vba)),
        (
            "vba",
            Json::object(vec![
                (
                    "codePage",
                    Json::opt_int(vba_meta.as_ref().map(|m| m.code_page)),
                ),
                (
                    "projectName",
                    Json::opt_str(vba_meta.as_ref().map(|m| m.project_name.as_str())),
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
