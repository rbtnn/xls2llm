//! ワークブックの読み込みを 1 か所にまとめる。
//!
//! Markdown 出力（`render_workbook`）と JSON 出力（`parse_workbook_json`）は
//! どちらもこのモデルを受け取り、出力形式だけを担当する。

use calamine::{open_workbook_auto_from_rs, Data, Reader, SheetType, SheetVisible};

use crate::error::Error;
use crate::vba::{self, VbaModuleMeta, VbaProjectMeta};
use crate::vba_lint::{self, VbaDiagnostic};
use crate::xls_forms::{self, XlsFormControl};

/// calamine 0.41 の `worksheet_range` はキャッシュ値のない数式セルを
/// 範囲に含めないため、値の範囲と数式の範囲の和集合を表示範囲とする。
pub(crate) fn union_bounds(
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

pub(crate) struct SheetContent {
    pub range: calamine::Range<Data>,
    pub formulas: Option<calamine::Range<String>>,
    /// 値の範囲と数式の範囲の和集合。空シートなら `None`。
    pub bounds: Option<((u32, u32), (u32, u32))>,
}

pub(crate) struct SheetData {
    pub name: String,
    /// calamine の `SheetType` のデバッグ表記（`WorkSheet` など）。
    pub kind: String,
    /// calamine の `SheetVisible` のデバッグ表記（`Visible` など）。
    pub visibility: String,
    /// 読み込みに失敗したシートは `None`。
    pub content: Option<SheetContent>,
    /// 読み込みに失敗した理由（出力側で警告にする）。
    pub read_error: Option<String>,
}

pub(crate) struct VbaModule {
    pub name: String,
    pub code: String,
    pub meta: Option<VbaModuleMeta>,
}

pub(crate) struct VbaData {
    pub meta: Option<VbaProjectMeta>,
    pub has_vba: bool,
    /// `(name, description, path)`
    pub references: Vec<(String, String, String)>,
    pub modules: Vec<VbaModule>,
    pub diagnostics: Vec<VbaDiagnostic>,
    /// VBA プロジェクト本体を読めなかった理由。
    pub error: Option<String>,
    /// VBA メタデータ（dir ストリーム）を読めなかった理由。
    pub meta_error: Option<String>,
}

pub(crate) struct WorkbookData {
    /// シート総数（`selected` で絞っても変わらない）。
    pub sheet_count: usize,
    pub sheets: Vec<SheetData>,
    pub defined_names: Vec<(String, String)>,
    pub vba: VbaData,
    pub form_controls: Vec<XlsFormControl>,
    /// フォームコントロールを読めなかった理由。
    pub form_controls_error: Option<String>,
}

struct StreamedSheet {
    range: calamine::Range<Data>,
    formulas: Option<calamine::Range<String>>,
}

enum StreamResult {
    /// 対象外の形式（xls など）。呼び出し側で `worksheet_range` を使う。
    Unsupported,
    /// 値の読み込みに失敗（シート読み込みエラーとして扱う）。
    ReadError(String),
    Sheet(StreamedSheet),
}

/// 終端座標を更新し、A1 からの矩形セル数が上限を超えたら `TooLarge` にする。
fn check_streamed_end(
    end: &mut Option<(u32, u32)>,
    pos: (u32, u32),
    sheet: &str,
    base: u64,
    limit: u64,
) -> Result<(), Error> {
    let e = match *end {
        Some(e) => (e.0.max(pos.0), e.1.max(pos.1)),
        None => pos,
    };
    *end = Some(e);
    let cells = (e.0 as u64 + 1).saturating_mul(e.1 as u64 + 1);
    let total = base.saturating_add(cells);
    if total > limit {
        return Err(Error::TooLarge(format!(
            "sheet `{}` expands to {} cells (limit {})",
            sheet, total, limit
        )));
    }
    Ok(())
}

/// xlsx の 1 パス読み（値と数式）。失敗時は `Ok(None)` を返し、呼び出し側で個別に読む。
fn xlsx_read_combined<RS: std::io::Read + std::io::Seek>(
    x: &mut calamine::Xlsx<RS>,
    name: &str,
    base: u64,
    limit: u64,
) -> Result<Option<StreamedSheet>, Error> {
    use calamine::{Cell, DataRef};
    let mut reader = match x.worksheet_cells_reader(name) {
        Ok(r) => r,
        Err(_) => return Ok(None),
    };
    // 上限を確認するまで借用のまま保持し、共有文字列の複製を増やさない。
    let mut refs: Vec<((u32, u32), DataRef<'_>)> = Vec::new();
    let mut formulas: Vec<Cell<String>> = Vec::new();
    let mut end: Option<(u32, u32)> = None;
    loop {
        match reader.next_cell_with_formula() {
            Ok(Some(cell)) => {
                let has_value = !matches!(cell.value, DataRef::Empty);
                let formula = cell.formula.filter(|f| !f.trim().is_empty());
                if !has_value && formula.is_none() {
                    // 書式だけのセルは密化側の範囲に含まれない。
                    continue;
                }
                check_streamed_end(&mut end, cell.pos, name, base, limit)?;
                if has_value {
                    refs.push((cell.pos, cell.value));
                }
                if let Some(f) = formula {
                    formulas.push(Cell::new(cell.pos, f));
                }
            }
            Ok(None) => break,
            Err(_) => return Ok(None),
        }
    }
    drop(reader);
    let values: Vec<Cell<Data>> = refs
        .into_iter()
        .map(|(pos, v)| Cell::new(pos, Data::from(v)))
        .collect();
    let range = calamine::Range::from_sparse(values).map_err(|e| Error::TooLarge(e.to_string()))?;
    let formulas =
        calamine::Range::from_sparse(formulas).map_err(|e| Error::TooLarge(e.to_string()))?;
    Ok(Some(StreamedSheet {
        range,
        formulas: Some(formulas),
    }))
}

/// xlsx の値セルの終端だけを走査する（所有化しない）。失敗時は `Ok(false)`。
fn xlsx_scan_values_extent<RS: std::io::Read + std::io::Seek>(
    x: &mut calamine::Xlsx<RS>,
    name: &str,
    base: u64,
    limit: u64,
    end: &mut Option<(u32, u32)>,
) -> Result<bool, Error> {
    use calamine::DataRef;
    let mut reader = match x.worksheet_cells_reader(name) {
        Ok(r) => r,
        Err(_) => return Ok(false),
    };
    loop {
        match reader.next_cell() {
            Ok(Some(cell)) => {
                if matches!(cell.get_value(), DataRef::Empty) {
                    continue;
                }
                check_streamed_end(end, cell.get_position(), name, base, limit)?;
            }
            Ok(None) => return Ok(true),
            Err(_) => return Ok(false),
        }
    }
}

/// xlsx の数式セルの終端だけを走査する（所有化しない）。失敗時は `Ok(false)`。
fn xlsx_scan_formulas_extent<RS: std::io::Read + std::io::Seek>(
    x: &mut calamine::Xlsx<RS>,
    name: &str,
    base: u64,
    limit: u64,
    end: &mut Option<(u32, u32)>,
) -> Result<bool, Error> {
    let mut reader = match x.worksheet_cells_reader(name) {
        Ok(r) => r,
        Err(_) => return Ok(false),
    };
    loop {
        match reader.next_formula() {
            Ok(Some(cell)) => {
                if cell.get_value().trim().is_empty() {
                    continue;
                }
                check_streamed_end(end, cell.get_position(), name, base, limit)?;
            }
            Ok(None) => return Ok(true),
            Err(_) => return Ok(false),
        }
    }
}

fn xlsx_read_values<RS: std::io::Read + std::io::Seek>(
    x: &mut calamine::Xlsx<RS>,
    name: &str,
) -> Option<Vec<calamine::Cell<Data>>> {
    use calamine::{Cell, DataRef};
    let mut reader = x.worksheet_cells_reader(name).ok()?;
    let mut refs: Vec<((u32, u32), DataRef<'_>)> = Vec::new();
    loop {
        match reader.next_cell() {
            Ok(Some(cell)) => {
                if matches!(cell.get_value(), DataRef::Empty) {
                    continue;
                }
                refs.push((cell.get_position(), cell.get_value().clone()));
            }
            Ok(None) => break,
            Err(_) => return None,
        }
    }
    drop(reader);
    Some(
        refs.into_iter()
            .map(|(pos, v)| Cell::new(pos, Data::from(v)))
            .collect(),
    )
}

fn xlsx_read_formulas<RS: std::io::Read + std::io::Seek>(
    x: &mut calamine::Xlsx<RS>,
    name: &str,
) -> Option<Vec<calamine::Cell<String>>> {
    let mut reader = x.worksheet_cells_reader(name).ok()?;
    let mut formulas: Vec<calamine::Cell<String>> = Vec::new();
    loop {
        match reader.next_formula() {
            Ok(Some(cell)) => {
                if cell.get_value().trim().is_empty() {
                    continue;
                }
                formulas.push(cell);
            }
            Ok(None) => return Some(formulas),
            Err(_) => return None,
        }
    }
}

/// xlsb の値セルの終端だけを走査する（所有化しない）。
fn xlsb_scan_values_extent<RS: std::io::Read + std::io::Seek>(
    x: &mut calamine::Xlsb<RS>,
    name: &str,
    base: u64,
    limit: u64,
    end: &mut Option<(u32, u32)>,
) -> Result<bool, Error> {
    use calamine::DataRef;
    let mut reader = match x.worksheet_cells_reader(name) {
        Ok(r) => r,
        Err(_) => return Ok(false),
    };
    loop {
        match reader.next_cell() {
            Ok(Some(cell)) => {
                if matches!(cell.get_value(), DataRef::Empty) {
                    continue;
                }
                check_streamed_end(end, cell.get_position(), name, base, limit)?;
            }
            Ok(None) => return Ok(true),
            Err(_) => return Ok(false),
        }
    }
}

fn xlsb_read_values<RS: std::io::Read + std::io::Seek>(
    x: &mut calamine::Xlsb<RS>,
    name: &str,
) -> Option<Vec<calamine::Cell<Data>>> {
    use calamine::{Cell, DataRef};
    let mut reader = x.worksheet_cells_reader(name).ok()?;
    let mut refs: Vec<((u32, u32), DataRef<'_>)> = Vec::new();
    loop {
        match reader.next_cell() {
            Ok(Some(cell)) => {
                if matches!(cell.get_value(), DataRef::Empty) {
                    continue;
                }
                refs.push((cell.get_position(), cell.get_value().clone()));
            }
            Ok(None) => break,
            Err(_) => return None,
        }
    }
    drop(reader);
    Some(
        refs.into_iter()
            .map(|(pos, v)| Cell::new(pos, Data::from(v)))
            .collect(),
    )
}

#[cfg(test)]
thread_local! {
    /// テスト用: このスレッドでの `xlsb_read_formulas` の呼び出し回数。
    pub(crate) static XLSB_FORMULA_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// xlsb の数式を解決済みで読む（`worksheet_formula` と同じ結果）。
///
/// `next_formula()` は共有・配列数式の参照セルを空で返すため `formulas()` を使う。
/// 予算は事前の終端走査で確定済み。
fn xlsb_read_formulas<RS: std::io::Read + std::io::Seek>(
    x: &mut calamine::Xlsb<RS>,
    name: &str,
) -> Option<Vec<calamine::Cell<String>>> {
    #[cfg(test)]
    XLSB_FORMULA_READS.with(|c| c.set(c.get() + 1));
    let mut reader = x.worksheet_cells_reader(name).ok()?;
    // calamine の `worksheet_formula` と同じく、`formulas()` の結果をそのまま使う。
    reader.formulas().ok()
}

/// xlsx / xlsb のシートをストリーミングで読み、密な `Range` を自分で作る。
///
/// - 値も数式もない（書式だけの）セルは数えない。
/// - 予算は値と数式の和集合の終端で判定し、超過した時点で打ち切る。
///   所有化（共有文字列の複製）は予算確認後に行う。
/// - 値が読めないシートは従来の `worksheet_range` エラー時と同じく、
///   数式も読まずに読み込み失敗として扱う。
/// - 対象外の形式は `Unsupported`。
fn read_sheet_streaming<RS: std::io::Read + std::io::Seek>(
    wb: &mut calamine::Sheets<RS>,
    name: &str,
    base: u64,
    limit: u64,
) -> Result<StreamResult, Error> {
    use calamine::Sheets;
    let build = |values: Vec<calamine::Cell<Data>>,
                 formulas: Option<Vec<calamine::Cell<String>>>|
     -> Result<StreamedSheet, Error> {
        let range =
            calamine::Range::from_sparse(values).map_err(|e| Error::TooLarge(e.to_string()))?;
        let formulas = match formulas {
            Some(f) => {
                Some(calamine::Range::from_sparse(f).map_err(|e| Error::TooLarge(e.to_string()))?)
            }
            None => None,
        };
        Ok(StreamedSheet { range, formulas })
    };
    match wb {
        Sheets::Xlsx(x) => {
            // グラフシートなどは空シートとして扱う（calamine の worksheet_range と同じ）。
            match x.worksheet_cells_reader(name) {
                Ok(_) => {}
                Err(calamine::XlsxError::NotAWorksheet(_)) => {
                    return Ok(StreamResult::Sheet(StreamedSheet {
                        range: calamine::Range::empty(),
                        formulas: Some(calamine::Range::empty()),
                    }))
                }
                Err(_) => {
                    return Ok(StreamResult::ReadError(format!(
                        "failed to read sheet `{}`",
                        name
                    )))
                }
            }
            // まず 1 パス（値+数式）。失敗したら終端だけを個別に走査してから読み直す。
            if let Some(sheet) = xlsx_read_combined(x, name, base, limit)? {
                return Ok(StreamResult::Sheet(sheet));
            }
            let mut end: Option<(u32, u32)> = None;
            if !xlsx_scan_values_extent(x, name, base, limit, &mut end)? {
                return Ok(StreamResult::ReadError(format!(
                    "failed to read sheet `{}`",
                    name
                )));
            }
            let formulas_ok = xlsx_scan_formulas_extent(x, name, base, limit, &mut end)?;
            let values = match xlsx_read_values(x, name) {
                Some(v) => v,
                None => {
                    return Ok(StreamResult::ReadError(format!(
                        "failed to read sheet `{}`",
                        name
                    )))
                }
            };
            let formulas = if formulas_ok {
                xlsx_read_formulas(x, name)
            } else {
                None
            };
            Ok(StreamResult::Sheet(build(values, formulas)?))
        }
        Sheets::Xlsb(x) => {
            // 値の走査で予算を判定する（数式セルも非 Empty のキャッシュ値として
            // 現れるため、ここで数式セルの位置も含まれる）。通過後に数式を解決する。
            let mut end: Option<(u32, u32)> = None;
            if !xlsb_scan_values_extent(x, name, base, limit, &mut end)? {
                return Ok(StreamResult::ReadError(format!(
                    "failed to read sheet `{}`",
                    name
                )));
            }
            let formulas = xlsb_read_formulas(x, name);
            // 数式の終端が値の範囲を超えていないか最終確認する（和集合の予算）。
            if let Some(cells) = &formulas {
                for cell in cells {
                    check_streamed_end(&mut end, cell.get_position(), name, base, limit)?;
                }
            }
            let values = match xlsb_read_values(x, name) {
                Some(v) => v,
                None => {
                    return Ok(StreamResult::ReadError(format!(
                        "failed to read sheet `{}`",
                        name
                    )))
                }
            };
            Ok(StreamResult::Sheet(build(values, formulas)?))
        }
        _ => Ok(StreamResult::Unsupported),
    }
}

/// ブックを読み、`selected` があればそのシートだけを `sheets` に入れる。
///
/// `include_vba` が false のときは VBA プロジェクトの中身を読まない
/// （`has_vba` とメタデータだけは取得する）。
///
/// 数式は `--no-formulas` でも表示範囲の計算に使うため常に読む（数式だけの
/// セルも従来どおりグリッドの範囲に含める）。
///
/// `max_cells` を指定すると、A1 から各シートの使用範囲までを矩形展開した
/// セル数の合計（JSON の `rows` の大きさ）が上限を超えた時点でエラーにする。
pub(crate) fn load_workbook(
    bytes: &[u8],
    selected: Option<&str>,
    include_vba: bool,
    max_cells: Option<u64>,
) -> Result<WorkbookData, Error> {
    let mut wb = open_workbook_auto_from_rs(std::io::Cursor::new(bytes))?;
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

    let names: Vec<String> = match selected {
        Some(want) => {
            if !all_sheet_names.iter().any(|n| n == want) {
                return Err(Error::SheetNotFound(want.to_string()));
            }
            vec![want.to_string()]
        }
        None => all_sheet_names.clone(),
    };

    let mut vba_meta_error: Option<String> = None;
    let vba_meta = match vba::read_vba_metadata(bytes) {
        Ok(v) => v,
        Err(e) => {
            vba_meta_error = Some(e);
            None
        }
    };
    let vba_result = wb.vba_project();
    // 壊れた VBA プロジェクトでも「VBA あり」として扱う（旧来の挙動に合わせる）。
    let has_vba = !matches!(vba_result, Ok(None)) || vba_meta.is_some();
    let mut references: Vec<(String, String, String)> = Vec::new();
    let mut modules: Vec<VbaModule> = Vec::new();
    let mut vba_error: Option<String> = None;
    if include_vba {
        match vba_result {
            Ok(Some(project)) => {
                for r in project.get_references() {
                    references.push((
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
                    modules.push(VbaModule {
                        name: name.to_string(),
                        code,
                        meta,
                    });
                }
            }
            Ok(None) => {}
            Err(e) => vba_error = Some(e.to_string()),
        }
    }

    let mut form_controls_error: Option<String> = None;
    let form_controls = if xls_forms::is_xls_cfb_bytes(bytes) {
        match xls_forms::read_xls_form_controls_bytes(bytes) {
            Ok(v) => v,
            Err(e) => {
                form_controls_error = Some(e);
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };

    let mut sheets: Vec<SheetData> = Vec::new();
    let mut expanded_cells: u64 = 0;
    for name in names {
        let (kind, visibility) = sheets_meta
            .iter()
            .find(|(n, _, _)| n == &name)
            .map(|(_, t, v)| (format!("{:?}", t), format!("{:?}", v)))
            .unwrap_or_else(|| ("unknown".to_string(), "unknown".to_string()));
        // JSON など上限付きの読み込みでは、xlsx / xlsb をストリーミングで読んで
        // 密な Range を作る前に上限を判定する（書式だけのセルは数えない）。
        let streamed = match max_cells {
            Some(limit) => read_sheet_streaming(&mut wb, &name, expanded_cells, limit)?,
            None => StreamResult::Unsupported,
        };
        let (range, formulas) = match streamed {
            StreamResult::Sheet(sheet) => (sheet.range, sheet.formulas),
            StreamResult::ReadError(msg) => {
                sheets.push(SheetData {
                    name,
                    kind,
                    visibility,
                    content: None,
                    read_error: Some(msg),
                });
                continue;
            }
            StreamResult::Unsupported => {
                let range = match wb.worksheet_range(&name) {
                    Ok(range) => range,
                    Err(e) => {
                        sheets.push(SheetData {
                            name,
                            kind,
                            visibility,
                            content: None,
                            read_error: Some(e.to_string()),
                        });
                        continue;
                    }
                };
                let formulas = wb.worksheet_formula(&name).ok();
                (range, formulas)
            }
        };

        let bounds = union_bounds(&range, formulas.as_ref());
        if let (Some(limit), Some((_, end))) = (max_cells, bounds) {
            // JSON は A1 から使用範囲までを矩形で展開する。
            let cells = (end.0 as u64 + 1).saturating_mul(end.1 as u64 + 1);
            expanded_cells = expanded_cells.saturating_add(cells);
            if expanded_cells > limit {
                return Err(Error::TooLarge(format!(
                    "sheet `{}` expands to {} cells (limit {})",
                    name, expanded_cells, limit
                )));
            }
        }
        sheets.push(SheetData {
            name,
            kind,
            visibility,
            content: Some(SheetContent {
                range,
                formulas,
                bounds,
            }),
            read_error: None,
        });
    }

    let sources: Vec<(String, String)> = modules
        .iter()
        .map(|m| (m.name.clone(), m.code.clone()))
        .collect();
    let diagnostics = vba_lint::analyze_modules(&sources);

    Ok(WorkbookData {
        sheet_count: all_sheet_names.len(),
        sheets,
        defined_names,
        vba: VbaData {
            meta: vba_meta,
            has_vba,
            references,
            modules,
            diagnostics,
            error: vba_error,
            meta_error: vba_meta_error,
        },
        form_controls,
        form_controls_error,
    })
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
    fn streaming_sheet_reader_enforces_exact_cell_limit() {
        let bytes = std::fs::read(fixture("eval.xlsx")).unwrap();
        let mut wb = open_workbook_auto_from_rs(std::io::Cursor::new(&bytes[..])).unwrap();
        // Data シートの値は A1:K3、数式は K11 まで → 和集合は A1:K11 = 121 セル。
        match read_sheet_streaming(&mut wb, "Data", 0, 121).unwrap() {
            StreamResult::Sheet(sheet) => {
                assert_eq!(sheet.range.start(), Some((0, 0)));
                assert_eq!(sheet.range.end(), Some((2, 10)));
                let formulas = sheet.formulas.expect("formulas");
                assert_eq!(formulas.end(), Some((10, 9)));
            }
            _ => panic!("expected streamed sheet"),
        }
        let mut wb = open_workbook_auto_from_rs(std::io::Cursor::new(&bytes[..])).unwrap();
        let err = match read_sheet_streaming(&mut wb, "Data", 0, 120) {
            Err(e) => e,
            Ok(_) => panic!("expected TooLarge"),
        };
        assert!(matches!(err, Error::TooLarge(_)));
    }

    #[test]
    fn chartsheet_is_treated_as_empty_sheet() {
        let bytes = std::fs::read(fixture("chartsheet.xlsx")).unwrap();
        let data = crate::workbook::load_workbook(&bytes, None, true, Some(100)).unwrap();
        assert_eq!(data.sheets.len(), 2);
        let chart = data.sheets.iter().find(|s| s.name == "Chart1").unwrap();
        assert_eq!(chart.kind, "ChartSheet");
        assert!(
            chart.content.is_some(),
            "chartsheet must not be a read error"
        );
        assert!(chart.read_error.is_none());
        let json = crate::parse_workbook_json(&bytes).unwrap();
        assert!(json.contains("Sheet `Chart1` is empty"), "{}", json);
        assert!(!json.contains("could not be read"), "{}", json);
    }

    #[test]
    fn xlsb_streamed_budget_boundary() {
        let bytes = std::fs::read(fixture("eval.xlsb")).unwrap();
        // "Named Ranges" シートの値と数式の和集合のセル数（上限ちょうど／1 不足）。
        let mut wb = open_workbook_auto_from_rs(std::io::Cursor::new(&bytes[..])).unwrap();
        let range = wb.worksheet_range("Named Ranges").unwrap();
        let formulas = wb.worksheet_formula("Named Ranges").unwrap();
        let bounds = union_bounds(&range, Some(&formulas)).unwrap();
        let cells = (bounds.1 .0 as u64 + 1) * (bounds.1 .1 as u64 + 1);
        // 上限内なら数式解決を 1 回だけ呼ぶ。
        XLSB_FORMULA_READS.with(|c| c.set(0));
        let mut wb = open_workbook_auto_from_rs(std::io::Cursor::new(&bytes[..])).unwrap();
        assert!(matches!(
            read_sheet_streaming(&mut wb, "Named Ranges", 0, cells).unwrap(),
            StreamResult::Sheet(_)
        ));
        assert_eq!(XLSB_FORMULA_READS.with(|c| c.get()), 1);
        // 上限超過なら数式解決は呼ばない。
        XLSB_FORMULA_READS.with(|c| c.set(0));
        let mut wb = open_workbook_auto_from_rs(std::io::Cursor::new(&bytes[..])).unwrap();
        let err = match read_sheet_streaming(&mut wb, "Named Ranges", 0, cells - 1) {
            Err(e) => e,
            Ok(_) => panic!("expected TooLarge"),
        };
        assert!(matches!(err, Error::TooLarge(_)));
        assert_eq!(XLSB_FORMULA_READS.with(|c| c.get()), 0);
    }

    #[test]
    fn xlsb_formula_cells_are_within_value_cell_positions() {
        // XLSB は値の走査（非 Empty セル）で数式セルの位置も拾えることを固定する。
        use calamine::DataRef;
        let bytes = std::fs::read(fixture("eval.xlsb")).unwrap();
        let mut wb = open_workbook_auto_from_rs(std::io::Cursor::new(&bytes[..])).unwrap();
        let formula_cells: Vec<(u32, u32)> = match &mut wb {
            calamine::Sheets::Xlsb(x) => {
                let mut reader = x.worksheet_cells_reader("Named Ranges").unwrap();
                let cells = reader.formulas().unwrap();
                cells.iter().map(|c| c.get_position()).collect()
            }
            _ => panic!("expected xlsb"),
        };
        let mut wb = open_workbook_auto_from_rs(std::io::Cursor::new(&bytes[..])).unwrap();
        let mut value_positions: Vec<(u32, u32)> = Vec::new();
        if let calamine::Sheets::Xlsb(x) = &mut wb {
            let mut reader = x.worksheet_cells_reader("Named Ranges").unwrap();
            loop {
                match reader.next_cell() {
                    Ok(Some(cell)) => {
                        if !matches!(cell.get_value(), DataRef::Empty) {
                            value_positions.push(cell.get_position());
                        }
                    }
                    Ok(None) => break,
                    Err(e) => panic!("{}", e),
                }
            }
        }
        assert!(!formula_cells.is_empty(), "fixture has no formulas");
        for pos in &formula_cells {
            assert!(
                value_positions.contains(pos),
                "formula cell {:?} missing from value scan",
                pos
            );
        }
    }

    #[test]
    fn xlsb_streamed_formulas_match_worksheet_formula() {
        let bytes = std::fs::read(fixture("eval.xlsb")).unwrap();
        let mut wb = open_workbook_auto_from_rs(std::io::Cursor::new(&bytes[..])).unwrap();
        let expected = wb.worksheet_formula("Named Ranges").unwrap();
        let mut wb2 = open_workbook_auto_from_rs(std::io::Cursor::new(&bytes[..])).unwrap();
        match read_sheet_streaming(&mut wb2, "Named Ranges", 0, 1_000_000).unwrap() {
            StreamResult::Sheet(sheet) => {
                let got = sheet.formulas.expect("formulas");
                assert_eq!(expected.start(), got.start());
                assert_eq!(expected.end(), got.end());
                let mut e: Vec<(usize, usize, String)> = expected
                    .used_cells()
                    .map(|(r, c, f)| (r, c, f.clone()))
                    .collect();
                let mut g: Vec<(usize, usize, String)> = got
                    .used_cells()
                    .map(|(r, c, f)| (r, c, f.clone()))
                    .collect();
                e.sort();
                g.sort();
                assert_eq!(e, g);
            }
            _ => panic!("expected streamed sheet"),
        }
    }
}
