# xls2llm

`.xlsx` / `.xlsm` / `.xlsb` / `.xls` を読み、**LLM が1回で理解できる Markdown 1ファイル**に変換する Rust 製 CLI です。

Excel や COM は使いません。VBA は読み取り専用で、ソースコードを Markdown に含めます。ファイルの書き換えは行いません。LLM は出力を読んで修正方法を答え、ユーザーが Excel / VBA エディタで反映する使い方を想定しています。

## ビルド

Rust stable と Cargo を使用します。

```bash
cd rust
cargo build --release --locked -p xls2llm
cargo test --workspace --release --locked
```

Windows では `rust\target\release\xls2llm.exe` が生成されます。GitHub Actions の `v*` タグでは Windows 向け Release（`xls2llm-win-x64.zip`）を作成します。

## 使い方

```bash
xls2llm book.xlsm
xls2llm book.xlsm -o book.md
xls2llm book.xlsm --sheet Sheet1 --range A1:F200
xls2llm book.xlsm --no-vba --no-formulas
```

- 既定では Markdown を標準出力へ出します。
- `-o FILE` / `--output FILE` でファイルへ保存します。`-o -` は標準出力です。
- `--sheet NAME` でシートを限定します。
- `--range A1:F200|NAME` で範囲を限定します。`F:H` / `$F:$H` の全列参照にも対応します。
- `--max-rows N` / `--max-cols N` で出力するグリッドの大きさを制限します。
  - 既定は 500 行 × 100 列です。
  - 省略した場合は Markdown に明示的な `Truncated` 行を出します。
- `--no-vba` で VBA セクションを省略します。
- `--no-formulas` で数式を省略し、キャッシュ値だけを出します。

## 出力例

```markdown
---
format: xls2llm/v1
source: book.xlsm
sheets: 2
defined_names: 2
has_vba: true
---

# Workbook: book.xlsm

## Summary

- Source: `book.xlsm`
- Sheets: 2
- Defined names: 2
- VBA: yes (3 modules)

## Sheet: Sheet1

- Type: WorkSheet
- Visibility: Visible
- Range: A1:C3

### Grid

```tsv
	A	B	C
1	商品名	数量	合計
2	りんご	10	20
3	みかん	20	40
```

### Formula cells

| Ref | Formula | Cached value |
|---|---|---|
| C2 | `=B2*2` | 20 |

## Defined Names

| Name | Ref |
|---|---|
| 売上 | `Sheet1!$A$1:$A$3` |

## VBA Project

- Modules: 3
- References:
  - `Excel` — Microsoft Excel 16.0 Object Library

### Module: Module1

- Name: `Module1`
- Lines: 42

```vb
Attribute VB_Name = "Module1"
Option Explicit
...
```
```

## 出力に含まれるもの

- ワークブックのメタデータ
- シートの種類・可視状態・使用範囲
- 使用範囲の TSV グリッド（セル位置を保持）
- 数式セルの数式とキャッシュ値
- 名前定義
- VBA モジュールのソースコード
- VBA の参照設定、コードページ、プロジェクト名、モジュールメタデータ
- VBA 静的分析（ブロック対応・プロシージャ重複・ラベル・パラメータ/ローカル変数など）
- `.xls` のフォームコントロール（`OBJ` レコード: OptionButton / CheckBox など）
  - シート、オブジェクト種別、オブジェクトID、OptionButton の連番、選択状態
- 取得できなかったシート・VBA・フォームコントロールの警告

## 制限

- **読み取り専用**です。VBA やセルの書き戻しは行いません。
- VBA の展開とコード取得には `calamine`（BIFF8 の UTF-16 `PtgStr` 長さ計算を修正したローカルパッチ）を使用します。
  - モジュール種別（標準 / クラス / ドキュメント / フォーム）の詳細は取得できません。
  - VBA のコードページ、`ThisWorkbook` とシートの対応、フォームのコントロール情報は取得できません。
  - パスワード保護・デジタル署名の検出は未実装です。
- セルの表示形式（`numFmt`）による表示文字列は未実装です。グリッドには生の値または数式を出します。
- `.xls` のフォームコントロールは BIFF8 の `OBJ` レコードから読みます。OptionButton のラベル文字列は汎用には取得しないため、連番と選択状態を出力します。
- セルのコメント、結合セル、テーブル、入力規則、図形、ピボット、グラフは未実装です。
- `-e` による数式評価はありません。

## WebAssembly / 他プロジェクトからの利用

コアは `crates/core`、CLI は `crates/cli`、WebAssembly は `crates/wasm` に分かれています。

```bash
rustup target add wasm32-unknown-unknown
./rust/build-wasm.sh
```

生成物:

```text
rust/crates/wasm/pkg/
├── xls2llm.js
├── xls2llm_wasm.wasm
└── package.json
```

ブラウザでの使用例:

```javascript
import { createXls2Llm } from './xls2llm.js';

const core = await createXls2Llm(); // xls2llm_wasm.wasm を読み込む
const workbook = core.parseWorkbook(new Uint8Array(buf));
const controls = core.readFormControls(new Uint8Array(buf));
const markdown = core.renderMarkdown(new Uint8Array(buf));

// workbook.sheets[].rows      … 2次元のセル値（空セルは null）
// workbook.sheets[].formulas  … { ref, formula }
// workbook.formControls       … { sheet, objectId, kind, optionIndex, checked }
// workbook.definedNames, workbook.vba
```

`msd-document-validator` では、まず `.xls` のラジオボタン読み取りを `readFormControls` に置き換え、既存の `radio_reader.js` はフォールバックとして残しています。

## VBA 静的解析

`VBA` セクションの後に、構文・静的解析結果を出力します。例:

```markdown
## VBA Static Analysis

- Errors: 1
- Warnings: 0

| Module | Line | Severity | Code | Message |
|---|---|---|---|---|
| Module1 | 10 | error | VBA1001 | If block is not closed |
```

検出するもの:

- `If` / `End If`、`For` / `Next`、`Do` / `Loop`、`Select` / `End Select`、`With` / `End With` などのブロック対応
- `Sub` / `Function` / `Property` の `End` 対応、入れ子・重複
- `If ... Then` の欠落
- `Else` / `ElseIf` / `Case` のブロック外使用
- ラベルの重複、`GoTo` 先の未定義
- `Option Explicit` がある場合の単純な未宣言変数（`Dim` / `Const` / 引数 / 関数戻り値 / 型サフィックスを考慮）
- 括弧 `()` の対応
- `#If` / `#Else` / `#End If` の条件分岐をまたいだ重複プロシージャの扱い

制限:

- Excel のオブジェクトモデルや COM 参照を含む完全な型チェックは行いません。
- `CreateObject` などの遅延バインディングや実行時エラーは判定できません。
- VBA コンパイラと完全に同一の診断ではありません。

## テストとサンプル

```bash
cargo test --workspace --manifest-path rust/Cargo.toml
```

`crates/core` の単体テストは `tests/fixtures/` の Excel ファイルを使用します。

`samples/` に 20,000 行 × 30 列のサンプルがあります。

## リポジトリ構成

```
xls2llm/
├── rust/
│   ├── Cargo.toml          # workspace
│   ├── Cargo.lock
│   ├── crates/
│   │   ├── core/           # workbook / Markdown / XLS forms
│   │   ├── cli/            # xls2llm コマンド
│   │   └── wasm/           # WebAssembly 出力
│   ├── vendor/calamine/    # BIFF8 UTF-16 文字列の修正を含むローカルパッチ
│   ├── build-wasm.sh
│   └── README.md
├── tests/
│   ├── fixtures/
│   └── make_fixtures.py
├── samples/
└── README.md
```
