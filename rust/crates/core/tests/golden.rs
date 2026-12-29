//! 出力のゴールデンテスト。
//!
//! `tests/golden/<fixture>.md` と `<fixture>.json` を期待値として比較する。
//! 期待値を更新するときは `UPDATE_GOLDEN=1 cargo test -p xls2llm-core --test golden`。

use std::fs;
use std::path::PathBuf;
use xls2llm_core::{parse_workbook_json, render_workbook, Options};

const FIXTURES: &[&str] = &[
    "chartsheet.xlsx",
    "csv.xlsx",
    "eval.xls",
    "eval.xlsb",
    "eval.xlsx",
    "farformat.xlsx",
    "fullcol.xlsx",
    "graph.xlsx",
    "grid.xlsx",
    "types.xlsx",
];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn first_diff(expected: &str, actual: &str) -> String {
    for (i, (e, a)) in expected.lines().zip(actual.lines()).enumerate() {
        if e != a {
            return format!("line {}:\n  expected: {}\n  actual:   {}", i + 1, e, a);
        }
    }
    format!(
        "length differs: expected {} bytes, actual {} bytes",
        expected.len(),
        actual.len()
    )
}

fn check(relative: &str, actual: &str) {
    let path = repo_root().join(relative);
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, actual).unwrap();
        return;
    }
    let expected = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "{}: {} (run with UPDATE_GOLDEN=1 to create it)",
            path.display(),
            e
        )
    });
    assert!(
        expected == actual,
        "{} differs from golden file (run with UPDATE_GOLDEN=1 to update)\n{}",
        relative,
        first_diff(&expected, actual)
    );
}

#[test]
fn markdown_and_json_match_golden_files() {
    for name in FIXTURES {
        let bytes = fs::read(repo_root().join("tests/fixtures").join(name)).unwrap();
        let markdown = render_workbook(&bytes, name, &Options::default()).unwrap();
        check(&format!("tests/golden/{}.md", name), &markdown);

        let json = parse_workbook_json(&bytes).unwrap();
        check(&format!("tests/golden/{}.json", name), &json);
    }
}

#[test]
fn markdown_options_match_golden_files() {
    let bytes = fs::read(repo_root().join("tests/fixtures/eval.xlsx")).unwrap();

    let mut opts = Options::default();
    opts.include_vba = false;
    opts.include_formulas = false;
    let plain = render_workbook(&bytes, "eval.xlsx", &opts).unwrap();
    check("tests/golden/eval_no_formulas.md", &plain);

    let mut opts = Options::default();
    opts.sheet = Some("Data".to_string());
    opts.range = Some("A1:B2".to_string());
    let sliced = render_workbook(&bytes, "eval.xlsx", &opts).unwrap();
    check("tests/golden/eval_range.md", &sliced);
}
