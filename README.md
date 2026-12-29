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
xls2llm eval book.xlsm --sheet Sheet1 --expr '=SUM(A1:A10)'
xls2llm book.xlsm -e '=VLOOKUP(2,A1:B3,2,FALSE)' --sheet Data
```

- 既定では Markdown を標準出力へ出します。
- `-o FILE` / `--output FILE` でファイルへ保存します。`-o -` は標準出力です。
- `--sheet NAME` でシートを限定します。
- `--range A1:F200|NAME` で範囲を限定します。`F:H` / `$F:$H` の全列参照にも対応します。
- `--max-rows N` / `--max-cols N` で出力するグリッドの大きさを制限します。
  - 既定は 500 行 × 100 列です。
  - 省略した場合は Markdown に明示的な `Truncated` 行を出します。
- `--no-vba` で VBA セクションを省略します。
- `--no-formulas` で数式を省略し、キャッシュ値だけを出します。数式だけのセルもグリッドの範囲には含めます（セル位置を保つため）。
- `-e FORMULA` / `--expr FORMULA` で数式を評価して結果だけを出力します。`eval` サブコマンドでも同じです。
  - セル参照・範囲・シート参照・3D 参照（`Sheet1:Sheet3!A1`）・名前定義・配列定数（`{1,2;3,4}`）・演算子・基本的な Excel 関数に対応します。
  - 参照演算子に対応します：和集合 `(A1:A3,C1:C3)`（括弧内と、複数エリアの名前定義のトップレベル）、交差 `A1:C3 B2:D4`（空白区切り。重なりが無ければ `#NULL!`）。入れ子の和集合 `(A1,(A2,A3))` と複数エリアの定義名は平坦化して連結します。和集合は連結した 1 つの範囲になるため、`ROWS` / `INDEX` はエリア境界を区別しません。交差は参照同士のみ対応し、`INDEX(...) B2` のような動的な参照との交差は `#VALUE!` になります。交差の右辺には定義名も置けます（参照に解決されない名前は `#VALUE!`）。存在しないシートや無効な 3D 参照を指す参照は、重なりが無い場合でも `#REF!` を優先します。和集合は参照先セルのエラー値（`#N/A` など）を範囲の要素として保持し、参照自体のエラー（`#REF!` など）とは区別します。同様に `COUNT` などの集計関数は参照先セルのエラー値を無視しますが、存在しないシートを指す参照・外部ブック参照・`#REF!` に評価される定義名・無効な 3D 参照は `#REF!` として伝播します（`IF` の選択された枝を経由しても伝播し、`IFERROR` では捕捉できます）。外部ブック参照と不明なテーブル参照は参照演算子（和集合・交差）の中でも `#REF!` になります。未定義の定義名（`#NAME?`）や重なりの無い交差（`#NULL!`）のように、参照式が参照として解決できない場合のエラーも集計関数へ伝播します（`IF` の選択された枝や `INDEX` の範囲外、参照に解決できない交差・和集合（`#VALUE!`）を経由しても伝播します）。外部ブック参照は全行参照（`[Book.xlsx]Data!2:2`）も含めて和集合・交差の中で `#REF!` になります（交差の右辺に空白区切りで置けます）。定義名の参照解決は評価内で再利用します。
  - 逆順の範囲（`A3:A1`、`2:1`）は端点を小さい順に正規化します。
  - 全列参照 `A:A` と全行参照 `2:2`（`$2:$2`、`Sheet1!2:2` も）に対応します。全列・全行参照は使用済みの行・列に切り詰めて展開するため、`SUM(A:A)` のような集計は正しく動きます。形状の検証は論理的な寸法（全列は 1,048,576 行、全行は 16,384 列）で行います。空白を数える `COUNTBLANK` と空白に一致する条件（`""` や `"="`）の `COUNTIF` 系は未使用セルも空白として数えるため、論理セル数を予算に計上し、予算を超える場合は評価制限エラーになります。条件集計は範囲の実体幅によらず座標（行・列）で照合し、条件の前処理と照合 1 回ごとのコスト（文字列の長さを含む）を予算に課金します。条件に空セル参照を渡した場合は `0` として扱います（`""` の空白一致とは別）。`ROWS` / `COLUMNS` は全列・全行参照でも論理寸法（1,048,576 行 / 16,384 列）を返し、`INDEX(範囲,0)` / `INDEX(範囲,行,0)` の全行・全列選択や配列定数にも対応します（配列要素のエラーは伝播しません）。条件の前処理（解析・ワイルドカードのコンパイル）は文字列長に基づいて解析前に課金します。
  - 配列同士の演算は要素ごとに計算します（`{1,2}+1` → `{2,3}`）。`@範囲` は数式セルの位置で暗黙的交差します。
  - `MATCH` / `VLOOKUP` / `HLOOKUP` の完全一致ではワイルドカード（`*` `?` `~`）を使えます。完全一致は型強制をしないため、数値 `1` は文字列 `"1"` に一致しません。`VLOOKUP` / `HLOOKUP` の表に単一セル参照を渡すと 1×1 の表として扱います。`INDEX` の行 0・列 0 は行全体・列全体を返します。`INDEX` は参照の論理寸法で座標を検証し、論理範囲内の未使用セルは空白として返します（`ISBLANK(INDEX(A:A,1048576))` は `TRUE`、`COUNTBLANK(INDEX(A:A,0))` は `COUNTBLANK(A:A)` と同じ値）。
  - 外部ブック参照（`[Book.xlsx]Sheet1!A1`）と構造化参照（`Table1[列]`）は外部データ・テーブル定義を読まないため `#REF!` になります。
  - キャッシュのない数式セルは依存関係をたどって再計算します。循環参照は `#REF!`、未対応関数は `#UNIMPLEMENT!` になります。
  - 評価エラー（`#VALUE!` / `#DIV/0!` / `#NAME?` など）は値として出力します（終了コードは 0）。構文エラーやブック読み込み・出力書き込みの失敗は終了コード 1、引数の誤りは終了コード 2 です。
  - 評価制限（入れ子の深さ 256、トークン数 4096、数式の長さ 32,768 バイト、単一範囲 100 万セル、1 回の評価全体で累計 200 万セル）を超えた場合はエラー終了します（`#REF!` などの値にはせず、`IFERROR` でも捕捉できません）。3D 参照（`Sheet1:Sheet3!A1`）はシートごとに単一範囲の上限を、連結後の合計に累計上限を適用します。
  - `SUMPRODUCT` は形状を論理寸法で検証し（`SUMPRODUCT(A:A,A1:A3)` は `#VALUE!`、`INDEX(A:A,0)` も全列として扱います）、座標ごとに積を求めます。
  - 対応関数の例: `SUM`, `AVERAGE`, `MIN`, `MAX`, `COUNT`, `COUNTA`, `PRODUCT`, `MEDIAN`, `STDEV` / `STDEV.S` / `STDEV.P`, `VAR` / `VAR.S` / `VAR.P`, `SUMPRODUCT`, `COUNTBLANK`, `SUMIF` / `SUMIFS`, `COUNTIF` / `COUNTIFS`, `AVERAGEIF` / `AVERAGEIFS`, `IF`, `IFERROR`, `IFNA`, `IFS`, `SWITCH`, `CHOOSE`, `AND`, `OR`, `NOT`, `ABS`, `INT`, `MOD`, `POWER`, `SQRT`, `ROUND`, `ROUNDUP`, `ROUNDDOWN`, `TRUNC`, `SIGN`, `EXP`, `LN`, `LOG`, `LOG10`, `LEN`, `LEFT`, `RIGHT`, `MID`, `TRIM`, `UPPER`, `LOWER`, `CONCATENATE`, `CONCAT`, `TEXTJOIN`, `FIND`, `SEARCH`, `EXACT`, `TEXT`, `VALUE`, `SUBSTITUTE`, `REPLACE`, `VLOOKUP`, `HLOOKUP`, `INDEX`, `MATCH`, `ROWS`, `COLUMNS`, `ROW`, `COLUMN`, `DATE`, `YEAR`, `MONTH`, `DAY`, `TIME`, `HOUR`, `MINUTE`, `SECOND`, `WEEKDAY`, `TODAY`, `NOW`, `ISBLANK`, `ISNUMBER`, `ISTEXT`, `ISERROR`, `ISNA`, `TRUE`, `FALSE`, `NA`, `PI`。
  - `TEXT` は数値（`0` / `#` / `,` / `.` / `%` / 前置・後置リテラル・`;` 区切りのセクション）と日付・時刻（`yyyy` `mm` `dd` `hh` `ss` など）の書式に対応します。
  - `TODAY` / `NOW` はネイティブでは現在時刻を返し、時計を持たない wasm32-unknown-unknown では `#VALUE!` になります。
  - `IF` / `IFS` / `SWITCH` / `CHOOSE` / `IFERROR` / `IFNA` は選択されなかった枝を評価しません（短絡評価）。Excel の引数評価順とは完全には一致しません。
  - 文字列の照合は大文字小文字を無視します（単純な小文字化で、ギリシャ語の σ/ς のような完全な Unicode ケースフォールドは未対応）。条件式の演算子（`=` `<>` `>` など）は比較の前に分離し、ワイルドカードは `=` / `<>` の残り部分で照合します（`"=*o*"` は `*o*` に一致、`"<>*o*"` はその否定）。ワイルドカードの照合ステップ数と `FIND` / `SEARCH` の前処理（文字列のバイト長）・検索量は評価全体の累計予算に計上します。関数名と `(` の間に空白があっても既知の関数は呼び出しとして扱います（`SUM (1)` は呼び出し、`A1 (A1)` は交差）。
  - `TEXT` の書式は数値（`0` `#` `,` `.` `%` 前置/後置リテラル、`;` セクション、先頭の小数点 `.00`。数値は 15 桁の有効数字に直してから指定の桁で 1 回だけ四捨五入し（二重丸めをしません）、`%` は十進の桁移動で扱います（巨大な値でも `inf` にしません））と日付・時刻（`yyyy` `mm` `dd` `hh` `ss`、小数秒 `ss.000` は最大 9 桁）に対応します。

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
- 数式セルの数式とキャッシュ値（エラー値は `#NAME?` / `#DIV/0!` などの Excel 表記）
- 名前定義
- VBA モジュールのソースコード
- VBA の参照設定、コードページ、プロジェクト名、モジュールメタデータ
- VBA 静的分析（ブロック対応・プロシージャ重複・ラベル・パラメータ/ローカル変数・プロシージャ呼び出し引数など）
- `.xls` のフォームコントロール（`OBJ` レコード: OptionButton / CheckBox など）
  - シート、オブジェクト種別、オブジェクトID、OptionButton の連番、選択状態
- 取得できなかったシート・VBA・フォームコントロールの警告

## 制限

- **読み取り専用**です。VBA やセルの書き戻しは行いません。
- VBA の展開とコード取得には `calamine` 0.41 を使用します。
  - モジュール種別は `standard` / `class/document/form` の粒度で取得します。`ThisWorkbook` とシートの完全な対応、フォームのコントロール情報は未取得です。
  - パスワード保護・デジタル署名の検出は未実装です。
- セルの表示形式（`numFmt`）による表示文字列は未実装です。グリッドには生の値または数式を出します。
- セルのエラー値は Excel の表記（`#NULL!` / `#DIV/0!` / `#VALUE!` / `#REF!` / `#NAME?` / `#NUM!` / `#N/A` / `#DATA!` / `#SPILL!` / `#CALC!` / `#BLOCKED!` / `#FIELD!` / `#UNKNOWN!`）で出力します。
- `.xls` のフォームコントロールは BIFF8 の `OBJ` レコードから読みます。OptionButton のラベル文字列は汎用には取得しないため、連番と選択状態を出力します。
- セルのコメント、結合セル、テーブル、入力規則、図形、ピボット、グラフは未実装です。
- 数式エンジンは Excel の全関数・全表示形式を再現するものではありません。未対応関数は `#UNIMPLEMENT!` を返します。VBA のユーザー定義関数は評価できません。
- R1C1 参照は未対応です。和集合・交差は参照演算子として対応していますが、和集合はエリア境界を保持しないため `ROWS` / `INDEX` や後続の交差には向きません。
- セルにキャッシュ値がある場合はキャッシュを優先します。日付は 1900 年うるう年（シリアル 60 = 1900/2/29）を含む Excel のシリアル値に合わせています。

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
const value = core.evalFormula(new Uint8Array(buf), '=SUM(A1:A10)', 'Sheet1');

// workbook.sheets[].rows      … 2次元のセル値（空セルは null）
// workbook.sheets[].formulas  … { ref, formula }
// workbook.formControls       … { sheet, objectId, kind, optionIndex, checked }
// workbook.definedNames, workbook.vba
```

`msd-document-validator` では `readFormControls` と `parseWorkbook` を利用しています。

`xls2llm.js` は wasm-bindgen のランタイムを使わずにインスタンス化します。calamine 0.41 の依存（`zip` 9 の `getrandom` と `cfb` の `web-time`）が wasm32 向けに wasm-bindgen の最小シムを要求するため、未使用のインポートだけをスタブで埋めています。未知のインポートが増えた場合は読み込み時に、スタブが呼ばれた場合は実行時に例外になります。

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
- プロシージャのパラメータ・ローカル変数の重複宣言（`VBA2002`）
- プロジェクト内の `Sub` / `Function` 呼び出しの引数個数チェック。`Optional` と `ParamArray` を考慮します（`VBA2001`）
- 括弧 `()` の対応
- `#If` / `#Else` / `#End If` の条件分岐をまたいだ重複プロシージャの扱い

制限:

- Excel のオブジェクトモデルや COM 参照を含む完全な型推論・型チェックは行いません。型名の解決、代入式の型整合性、ユーザー定義型のメンバー検査は未実装です。
- プロシージャ呼び出しの引数チェックは括弧付き呼び出しが対象です。括弧なしの `Foo a, b` や `Call Foo(a, b)` の一部の VBA 構文は対象外です。
- `CreateObject` などの遅延バインディングや実行時エラーは判定できません。
- VBA コンパイラと完全に同一の診断ではありません。

## LLM 理解ベンチマーク

`xls2llm` の Markdown を LLM に与えて、ワークブックに関する質問へ正しく回答できるかを測るベンチマークがあります。

```bash
./benchmarks/run.py --dry-run
./benchmarks/run.py --endpoint http://127.0.0.1:8000/v1 --model qwen4
```

詳細は [`benchmarks/README.md`](benchmarks/README.md) を参照してください。非公開の `xls-samples` を使うケースと結果は `benchmarks/local/` / `benchmarks/results/` に置き、gitignore されています。

## テストとサンプル

```bash
cargo test --workspace --manifest-path rust/Cargo.toml
```

`crates/core` の単体テストは `tests/fixtures/` の Excel ファイルを使用します。

`tests/golden/` には各 fixture の Markdown / JSON 出力のスナップショットがあります。出力を意図的に変えた場合は次のコマンドで更新します。

```bash
UPDATE_GOLDEN=1 cargo test --manifest-path rust/Cargo.toml -p xls2llm-core --test golden
```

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
│   ├── build-wasm.sh
│   └── README.md
├── tests/
│   ├── fixtures/
│   └── make_fixtures.py
├── samples/
└── README.md
```
