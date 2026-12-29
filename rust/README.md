# xls2llm — Rust CLI

`.xlsx` / `.xlsm` / `.xlsb` / `.xls` を、LLM が読むための Markdown 1ファイルへ変換します。JSON/NDJSON や `jq` 向けの出力は行いません。

## ビルド

```bash
cargo build --release --locked -p xls2llm
cargo test --workspace --release --locked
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

## 構成

```text
crates/core   … バイト列を読み、モデル・Markdown・XLS フォームコントロールを生成
crates/cli    … xls2llm コマンド
crates/wasm   … WebAssembly (cdylib)。wasm-bindgen ランタイムなしの小さな JS ラッパー付き
```

WebAssembly:

```bash
rustup target add wasm32-unknown-unknown
./build-wasm.sh
# crates/wasm/pkg/xls2llm.js
# crates/wasm/pkg/xls2llm_wasm.wasm
```

`build-wasm.sh` は wasm ビルドだけサイズ優先の設定（`lto = "fat"`, `opt-level = "z"`, `codegen-units = 1`, `panic = "abort"`）を `--config` で渡します。ネイティブの release ビルドには影響しません。

```javascript
import { createXls2Llm } from './pkg/xls2llm.js';
const core = await createXls2Llm();
const workbook = core.parseWorkbook(bytes); // structured JSON (rows/formulas/forms/VBA)
const controls = core.readFormControls(bytes);
const markdown = core.renderMarkdown(bytes);
```

`xls2llm.js` は wasm-bindgen のランタイムを読み込まず、calamine 0.41 の依存（`zip` 9 の `getrandom`、`cfb` の `web-time`）が要求する未使用のインポートだけをスタブで埋めます。未知のインポートが増えた場合は読み込み時に、スタブが呼ばれた場合は実行時に例外になります。

## 出力

- YAML front matter（`format: xls2llm/v1`）
- シートごとの TSV グリッド
- 数式セルの数式とキャッシュ値
- 名前定義
- VBA モジュールのソースコード、参照設定、コードページ、プロジェクト名、モジュールメタデータ
- `.xls` のフォームコントロール（`OBJ` レコード由来）
- 警告

## 制限

- 読み取り専用です。VBA の書き戻しはしません。
- VBA の `dir` ストリームからコードページ、プロジェクト名、モジュールの標準/その他の種別・オフセット・read-only/private を取得します。VBA プロジェクトの保護パスワードは読み取りには不要です。`ThisWorkbook` とシートの完全な対応、フォーム、保護状態の解析・署名検証は未対応です。
- `calamine` は crates.io の 0.41 をそのまま使用します（ベンダリング・ローカルパッチなし）。
- JSON 出力は `crates/core/src/json.rs` の自前エンコーダで行います（実行時の依存に `serde_json` は含めず、テストのみ dev-dependency として使用）。f64 の表記は serde_json と同じ `zmij` を使います。
- `.xls` のフォームコントロールはオブジェクト種別・連番・選択状態を出力します。ラベル文字列の汎用取得は未実装です。
- `numFmt` による表示文字列、コメント、結合セル、テーブル、入力規則、図形、ピボット、グラフは未実装です。
