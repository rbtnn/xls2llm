//! ワークブックの読み込みを 1 か所にまとめる。
//!
//! Markdown 出力（`render_workbook`）と JSON 出力（`parse_workbook_json`）は
//! どちらもこのモデルを受け取り、出力形式だけを担当する。

use calamine::{open_workbook_auto_from_rs, Data, Reader, SheetType, SheetVisible};
use std::error::Error;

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
    /// 読み込みに失敗したシートは `None`（理由は `warnings` に入る）。
    pub content: Option<SheetContent>,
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
}

pub(crate) struct WorkbookData {
    /// シート総数（`selected` で絞っても変わらない）。
    pub sheet_count: usize,
    pub sheets: Vec<SheetData>,
    pub defined_names: Vec<(String, String)>,
    pub vba: VbaData,
    pub form_controls: Vec<XlsFormControl>,
    pub warnings: Vec<String>,
}

/// ブックを読み、`selected` があればそのシートだけを `sheets` に入れる。
///
/// `include_vba` が false のときは VBA プロジェクトの中身を読まない
/// （`has_vba` とメタデータだけは取得する）。
pub(crate) fn load_workbook(
    bytes: &[u8],
    selected: Option<&str>,
    include_vba: bool,
) -> Result<WorkbookData, Box<dyn Error>> {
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
                return Err(format!("sheet not found: {}", want).into());
            }
            vec![want.to_string()]
        }
        None => all_sheet_names.clone(),
    };

    let mut warnings: Vec<String> = Vec::new();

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
    let mut references: Vec<(String, String, String)> = Vec::new();
    let mut modules: Vec<VbaModule> = Vec::new();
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
            Err(e) => warnings.push(format!("VBA project could not be read: {}", e)),
        }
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

    let mut sheets: Vec<SheetData> = Vec::new();
    for name in names {
        let (kind, visibility) = sheets_meta
            .iter()
            .find(|(n, _, _)| n == &name)
            .map(|(_, t, v)| (format!("{:?}", t), format!("{:?}", v)))
            .unwrap_or_else(|| ("unknown".to_string(), "unknown".to_string()));
        let range = match wb.worksheet_range(&name) {
            Ok(range) => range,
            Err(e) => {
                warnings.push(format!("Sheet `{}` could not be read: {}", name, e));
                sheets.push(SheetData {
                    name,
                    kind,
                    visibility,
                    content: None,
                });
                continue;
            }
        };
        let formulas = wb.worksheet_formula(&name).ok();
        let bounds = union_bounds(&range, formulas.as_ref());
        sheets.push(SheetData {
            name,
            kind,
            visibility,
            content: Some(SheetContent {
                range,
                formulas,
                bounds,
            }),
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
        },
        form_controls,
        warnings,
    })
}
