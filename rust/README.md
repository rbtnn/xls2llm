# xls2llm — Rust CLI

`.xlsx` / `.xlsm` / `.xlsb` / `.xls` を、LLM が読むための Markdown 1ファイルへ変換します。JSON/NDJSON や `jq` 向けの出力は行いません。

## ビルド

```bash
cargo build --release --locked
cargo test --release --locked
```

Linux / macOS では `target/release/xls2llm`、Windows では `target\release\xls2llm.exe` が生成されます。

## 使い方

```text
xls2llm <file> [options]

  -o, --output FILE     Markdown の保存先（省略時は標準出力）
  --sheet NAME          シートを限定
  --range A1:D20|NAME   範囲を限定（F:H などの全列参照も可）
  --max-rows N          グリッド行数の上限（既定 500）
  --max-cols N          グリッド列数の上限（既定 100）
  --no-vba              VBA セクションを省略
  --no-formulas         数式を省略
  -V, --version
  -h, --help
```

例:

```bash
cargo run --release -- book.xlsm
cargo run --release -- book.xlsm -o book.md
cargo run --release -- book.xlsm --sheet Sheet1 --range A1:F200
```

## 出力

- YAML front matter（`format: xls2llm/v1`）
- シートごとの TSV グリッド
- 数式セルの数式とキャッシュ値
- 名前定義
- VBA モジュールのソースコードと参照設定
- `.xls` のフォームコントロール（`OBJ` レコード由来）
- 警告

## 制限

- 読み取り専用です。VBA の書き戻しはしません。
- VBA のコードページ、モジュール種別、フォーム、保護・署名の情報は `calamine` から取得できません。
- `.xls` のフォームコントロールはオブジェクト種別・連番・選択状態を出力します。ラベル文字列の汎用取得は未実装です。
- `numFmt` による表示文字列、コメント、結合セル、テーブル、入力規則、図形、ピボット、グラフは未実装です。
