# xls2llm benchmark

`xls2llm` が生成した Markdown を LLM に与え、その Excel ファイルに関する質問へ正しく回答できるかを測るベンチマークです。

## 仕組み

1. ケースごとに `xls2llm <file>` を実行し、Markdown を得る。
2. Markdown と質問群を OpenAI 互換の `/v1/chat/completions` へ送る。
3. LLM に `{"answers":{"質問ID":"回答"}}` の厳密 JSON を返させる。
4. 期待値と回答を正規化して採点し、質問ごとの PASS/FAIL と全体正答率を出す。
5. 結果を JSON に保存する（`--out`）。

Python 標準ライブラリだけで動きます。

## 実行

```bash
# 同梱フィクスチャ（eval.xls）だけで動作確認
./benchmarks/run.py --dry-run
./benchmarks/run.py \
  --endpoint http://127.0.0.1:8000/v1 \
  --model qwen4 \
  --out benchmarks/results/smoke.json

# ローカルの実ファイルを使う（private ケースは gitignore 済み）
./benchmarks/run.py \
  --cases benchmarks/local/cases.real.json \
  --samples-dir /workspace/xls-samples \
  --endpoint https://example.ts.net/v1 \
  --model DeepSeek-V4.1-Flash-1214 \
  --out benchmarks/results/real.json
```

主なオプション:

- `--cases FILE`: ケース定義。既定は `benchmarks/cases.json`
- `--samples-dir DIR`: ケース内の相対パスを解決する基準ディレクトリ
- `--xls2llm PATH`: 使用する CLI。既定は `rust/target/release/xls2llm`
- `--endpoint URL`: OpenAI 互換 API のベース URL。`OPENAI_BASE_URL` / `XLS_BENCH_ENDPOINT` でも指定可
- `--model ID`: モデル ID。省略時は `/models` の先頭を使う。`OPENAI_MODEL` / `XLS_BENCH_MODEL` でも指定可
- `--api-key KEY`: 認証が必要な場合。`OPENAI_API_KEY` / `XLS_BENCH_API_KEY` でも指定可
- `--out FILE`: 詳細 JSON を保存
- `--only ID1,ID2`: ケースを限定
- `--show-answers`: コンソールに回答全文を表示
- `--dry-run`: LLM を呼ばず、Markdown 生成とパス解決だけ確認

## ケース定義

`benchmarks/cases.json` は公開可能な同梱フィクスチャ用です。
実データを使うケースは `benchmarks/local/` に置き、`benchmarks/.gitignore` によりコミット対象外にしています。

```json
{
  "format": "xls2llm-bench/v1",
  "cases": [
    {
      "id": "case_id",
      "file": "path/to/book.xls",
      "questions": [
        {
          "id": "q1",
          "question": "質問文",
          "expect": { "type": "all_contains", "values": ["期待語1", "期待語2"] }
        }
      ]
    }
  ]
}
```

採点タイプ:

- `all_contains`: 正規化した回答にすべての語が含まれる
- `any_contains`: いずれかの語が含まれる
- `keyword_groups`: 各グループで最低1語が含まれる（言い換えを許容）
- `numeric`: 回答中の数値が期待値と一致する（`tolerance` 可）
- `exact`: 正規化後の文字列が完全一致する

## プライバシー・注意

- `benchmarks/local/` と `benchmarks/results/` は `.gitignore` 済みです。
- `xls-samples` など非公開ワークブックの内容・派生的な回答・結果を、そのまま commit / GitHub へ push しないでください。
- 採点は決定論的なキーワード/数値判定です。LLM judge ではないため、言い換えや部分一致で偽陽性になる余地があります。厳密な評価が必要な質問は `numeric` / `exact` や複数の `keyword_groups` を併用してください。
