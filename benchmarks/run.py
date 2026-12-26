#!/usr/bin/env python3
"""Run the xls2llm LLM comprehension benchmark.

For each workbook, the runner:
  1. Converts the .xls/.xlsx with the xls2llm CLI.
  2. Sends the generated Markdown and the case questions to an
     OpenAI-compatible chat completions endpoint.
  3. Grades the JSON answers against the expected values in the case file.
  4. Writes a JSON result (and prints a Markdown summary table).

Only Python's standard library is required.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import time
import unicodedata
import urllib.error
import urllib.request
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

REPO = Path(__file__).resolve().parents[1]
DEFAULT_CASES = REPO / "benchmarks" / "cases.json"
DEFAULT_SAMPLES = REPO.parent / "xls-samples"
DEFAULT_XLS2LLM = REPO / "rust" / "target" / "release" / ("xls2llm.exe" if os.name == "nt" else "xls2llm")

SYSTEM_PROMPT = """あなたは Excel ワークブックに関する質問に答える評価対象モデルです。
提示された xls2llm Markdown に書かれている内容だけを根拠に回答してください。
Markdown にない情報を推測したり、外部の知識で補ったりしないでください。
回答は日本語で簡潔にしてください。
出力は必ず次の形の厳密な JSON オブジェクト1つだけにしてください。前後に説明文やコードフェンスを付けないでください。
{"answers":{"質問ID":"回答"}}
"""


def parse_args() -> argparse.Namespace:
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--cases", default=str(DEFAULT_CASES), help="case JSON (default: benchmarks/cases.json)")
    p.add_argument("--samples-dir", default=os.environ.get("XLS_BENCH_SAMPLES_DIR", str(DEFAULT_SAMPLES)),
                   help="base directory for relative paths in the case file")
    p.add_argument("--xls2llm", default=os.environ.get("XLS2LLM_BIN", str(DEFAULT_XLS2LLM)),
                   help="xls2llm CLI path")
    p.add_argument("--endpoint", default=os.environ.get("XLS_BENCH_ENDPOINT") or os.environ.get("OPENAI_BASE_URL") or "http://127.0.0.1:8000/v1",
                   help="OpenAI-compatible base URL (e.g. http://host:8000/v1)")
    p.add_argument("--model", default=os.environ.get("XLS_BENCH_MODEL") or os.environ.get("OPENAI_MODEL"),
                   help="model id; if omitted, use the first model returned by /models")
    p.add_argument("--api-key", default=os.environ.get("XLS_BENCH_API_KEY") or os.environ.get("OPENAI_API_KEY"),
                   help="optional Bearer token")
    p.add_argument("--max-tokens", type=int, default=8192)
    p.add_argument("--timeout", type=float, default=600.0)
    p.add_argument("--out", default=None, help="write full JSON result to this path")
    p.add_argument("--only", default=None, help="comma-separated case ids to run")
    p.add_argument("--dry-run", action="store_true", help="generate Markdown and validate cases without calling an LLM")
    p.add_argument("--show-answers", action="store_true", help="show each answer in the console table")
    return p.parse_args()


def normalize(value: Any) -> str:
    s = unicodedata.normalize("NFKC", str(value)).lower()
    s = s.replace("`", "")
    s = re.sub(r"[\s\u3000]+", "", s)
    s = re.sub(r"[\u3001\u3002\uff0c,\uff1b;\uff1a:/\\|\uff5c()（）\[\]【】「」『』\"'“”‘’]", "", s)
    return s


def grade_answer(answer: Any, expect: dict[str, Any]) -> tuple[bool, str]:
    kind = expect.get("type", "all_contains")
    text = str(answer)
    norm = normalize(text)
    if kind == "all_contains":
        missing = [v for v in expect.get("values", []) if normalize(v) not in norm]
        return (not missing, "" if not missing else "missing: " + ", ".join(map(str, missing)))
    if kind == "any_contains":
        values = expect.get("values", [])
        return (any(normalize(v) in norm for v in values), "none of: " + ", ".join(map(str, values)))
    if kind == "keyword_groups":
        missing_groups = []
        for group in expect.get("groups", []):
            if not any(normalize(v) in norm for v in group):
                missing_groups.append("/".join(map(str, group)))
        return (not missing_groups, "" if not missing_groups else "missing groups: " + "; ".join(missing_groups))
    if kind == "numeric":
        target = float(expect["value"])
        tol = float(expect.get("tolerance", 0.001))
        nums = [float(x) for x in re.findall(r"-?\d+(?:\.\d+)?", unicodedata.normalize("NFKC", text))]
        ok = any(abs(n - target) <= tol for n in nums)
        return (ok, "" if ok else f"expected number {expect['value']}")
    if kind == "exact":
        expected = normalize(expect.get("value", ""))
        ok = norm == expected
        return (ok, "" if ok else f"expected exact: {expect.get('value')}")
    return (False, f"unknown expectation type: {kind}")


def resolve_file(spec: str, cases_path: Path, samples_dir: Path) -> Path:
    p = Path(spec)
    if p.is_absolute():
        candidates = [p]
    else:
        candidates = [cases_path.parent / p, REPO / p, samples_dir / p]
    for c in candidates:
        if c.exists():
            return c.resolve()
    raise FileNotFoundError(f"workbook not found: {spec} (searched: {', '.join(str(c) for c in candidates)})")


def run_xls2llm(xls2llm: Path, workbook: Path, extra_args: list[str] | None = None) -> tuple[str, float]:
    # Keep formulas and VBA: the benchmark questions rely on both.
    cmd = [str(xls2llm), str(workbook)]
    if extra_args:
        cmd.extend(extra_args)
    start = time.monotonic()
    try:
        cp = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=True)
    except FileNotFoundError:
        raise SystemExit(f"xls2llm not found: {xls2llm}")
    except subprocess.CalledProcessError as e:
        sys.stderr.write(e.stderr.decode("utf-8", "replace"))
        raise SystemExit(f"xls2llm failed for {workbook} (exit {e.returncode})")
    elapsed = time.monotonic() - start
    return cp.stdout.decode("utf-8", "replace"), elapsed


def build_messages(markdown: str, questions: list[dict[str, Any]]) -> list[dict[str, str]]:
    q_lines = []
    for q in questions:
        q_lines.append(f"### {q['id']}\n{q['question']}")
    user = (
        "以下は Excel ファイルを xls2llm で Markdown に変換したものです。\n"
        "この Markdown だけを根拠に、続く質問に回答してください。\n\n"
        "--- BEGIN XLS2LLM MARKDOWN ---\n"
        + markdown
        + "\n--- END XLS2LLM MARKDOWN ---\n\n"
        "## 質問\n\n"
        + "\n\n".join(q_lines)
        + "\n\nJSON のキーには各質問の ID をそのまま使ってください。"
    )
    return [
        {"role": "system", "content": SYSTEM_PROMPT},
        {"role": "user", "content": user},
    ]


def api_models_url(endpoint: str) -> str:
    base = endpoint.rstrip("/")
    if base.endswith("/chat/completions"):
        return base[: -len("/chat/completions")] + "/models"
    if base.endswith("/v1"):
        return base + "/models"
    return base + "/v1/models"


def chat_url(endpoint: str) -> str:
    base = endpoint.rstrip("/")
    if base.endswith("/chat/completions"):
        return base
    if base.endswith("/v1"):
        return base + "/chat/completions"
    return base + "/v1/chat/completions"


def http_json(url: str, payload: dict[str, Any] | None, api_key: str | None, timeout: float) -> dict[str, Any]:
    headers = {"Accept": "application/json", "User-Agent": "xls2llm-bench/1"}
    data = None
    if payload is not None:
        headers["Content-Type"] = "application/json"
        data = json.dumps(payload, ensure_ascii=False).encode("utf-8")
    if api_key:
        headers["Authorization"] = f"Bearer {api_key}"
    req = urllib.request.Request(url, data=data, headers=headers)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as e:
        body = e.read().decode("utf-8", "replace")
        raise RuntimeError(f"HTTP {e.code} from {url}: {body[:1000]}")
    except urllib.error.URLError as e:
        raise RuntimeError(f"failed to reach {url}: {e}")


def resolve_model(endpoint: str, model: str | None, api_key: str | None, timeout: float) -> str:
    if model:
        return model
    data = http_json(api_models_url(endpoint), None, api_key, min(timeout, 30.0))
    models = data.get("data", [])
    if not models:
        raise RuntimeError(f"no models returned by {api_models_url(endpoint)}")
    return str(models[0]["id"])


def extract_json_object(text: str) -> dict[str, Any]:
    text = text.strip()
    text = re.sub(r"^```(?:json)?\s*", "", text, flags=re.I)
    text = re.sub(r"\s*```$", "", text)
    try:
        v = json.loads(text)
        if isinstance(v, dict):
            return v
    except json.JSONDecodeError:
        pass
    dec = json.JSONDecoder()
    for m in re.finditer(r"\{", text):
        try:
            v, _ = dec.raw_decode(text[m.start():])
            if isinstance(v, dict):
                return v
        except json.JSONDecodeError:
            continue
    raise ValueError("answer is not a JSON object")


def call_llm(endpoint: str, model: str, api_key: str | None, messages: list[dict[str, str]], max_tokens: int, timeout: float) -> tuple[str, dict[str, Any]]:
    payload = {
        "model": model,
        "messages": messages,
        "temperature": 0,
        "max_tokens": max_tokens,
    }
    data = http_json(chat_url(endpoint), payload, api_key, timeout)
    choices = data.get("choices") or []
    if not choices:
        raise RuntimeError("chat completion had no choices")
    content = choices[0].get("message", {}).get("content")
    if content is None:
        content = ""
    return str(content), data.get("usage", {})


def run_case(xls2llm: Path, cases_path: Path, samples_dir: Path, case: dict[str, Any]) -> tuple[str, float, dict[str, Any]]:
    workbook = resolve_file(case["file"], cases_path, samples_dir)
    markdown, elapsed = run_xls2llm(xls2llm, workbook)
    return markdown, elapsed, {
        "workbook": str(workbook),
        "markdown_bytes": len(markdown.encode("utf-8")),
        "markdown_sha256": hashlib.sha256(markdown.encode("utf-8")).hexdigest(),
    }


def markdown_escape(s: str) -> str:
    return s.replace("|", "\\|").replace("\n", " ").replace("\r", " ")


def main() -> int:
    args = parse_args()
    cases_path = Path(args.cases).resolve()
    with cases_path.open("r", encoding="utf-8") as f:
        data = json.load(f)
    cases = data.get("cases", [])
    only = {x.strip() for x in args.only.split(",") if x.strip()} if args.only else None
    if only:
        cases = [c for c in cases if c.get("id") in only]
    if not cases:
        raise SystemExit("no benchmark cases selected")

    xls2llm = Path(args.xls2llm)
    samples_dir = Path(args.samples_dir)
    model = args.model
    if not args.dry_run:
        model = resolve_model(args.endpoint, model, args.api_key, args.timeout)

    results: list[dict[str, Any]] = []
    total_questions = 0
    total_passed = 0
    started = datetime.now(timezone.utc)

    for case in cases:
        markdown, conv_time, meta = run_case(xls2llm, cases_path, samples_dir, case)
        questions = case.get("questions", [])
        print(f"[case] {case['id']}: {meta['workbook']} ({meta['markdown_bytes']} bytes, xls2llm {conv_time:.2f}s)", file=sys.stderr)
        if args.dry_run:
            for q in questions:
                print(f"  - {q['id']}: {q['question']}")
            results.append({
                "id": case["id"],
                **meta,
                "xls2llm_seconds": round(conv_time, 3),
                "questions": [],
                "dry_run": True,
            })
            continue

        assert model is not None
        messages = build_messages(markdown, questions)
        content = ""
        usage: dict[str, Any] = {}
        elapsed = 0.0
        answers: dict[str, Any] = {}
        parse_error: str | None = None
        for attempt in range(2):
            t0 = time.monotonic()
            content, usage = call_llm(args.endpoint, model, args.api_key, messages, args.max_tokens, args.timeout)
            elapsed += time.monotonic() - t0
            try:
                obj = extract_json_object(content)
                raw_answers = obj.get("answers", obj)
                if not isinstance(raw_answers, dict):
                    raise ValueError("answers is not an object")
                answers = raw_answers
                parse_error = None
                break
            except ValueError as e:
                parse_error = str(e)
                # Ask for a correction on the second attempt.
                messages = messages + [
                    {"role": "assistant", "content": content},
                    {"role": "user", "content": "JSONとして解釈できませんでした。説明文やコードフェンスを付けず、{\"answers\":{...}} の形のJSONだけを返してください。"},
                ]

        question_results = []
        for q in questions:
            qid = q["id"]
            answer = answers.get(qid, answers.get(qid.lower(), ""))
            passed, reason = grade_answer(answer, q.get("expect", {}))
            total_questions += 1
            total_passed += int(passed)
            question_results.append({
                "id": qid,
                "question": q["question"],
                "answer": answer,
                "passed": passed,
                "reason": reason,
            })

        results.append({
            "id": case["id"],
            **meta,
            "xls2llm_seconds": round(conv_time, 3),
            "llm_seconds": round(elapsed, 3),
            "usage": usage,
            "parse_error": parse_error,
            "questions": question_results,
            "raw_response": content,
        })

    summary = {
        "cases": len(results),
        "questions": total_questions,
        "passed": total_passed,
        "failed": total_questions - total_passed,
        "accuracy": (total_passed / total_questions) if total_questions else None,
    }
    out = {
        "format": "xls2llm-bench-result/v1",
        "benchmark": data.get("name", cases_path.stem),
        "started_at": started.isoformat(),
        "finished_at": datetime.now(timezone.utc).isoformat(),
        "endpoint": None if args.dry_run else args.endpoint,
        "model": None if args.dry_run else model,
        "cases_file": str(cases_path),
        "summary": summary,
        "results": results,
    }

    if args.out:
        out_path = Path(args.out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        with out_path.open("w", encoding="utf-8") as f:
            json.dump(out, f, ensure_ascii=False, indent=2)
            f.write("\n")

    if args.dry_run:
        print(f"dry-run OK: {len(results)} case(s), {sum(len(c.get('questions', [])) for c in cases)} question(s)")
        return 0

    print()
    print(f"# xls2llm benchmark: {out['benchmark']}")
    print()
    print(f"- Model: `{model}`")
    print(f"- Cases: {summary['cases']}")
    print(f"- Questions: {summary['passed']} / {summary['questions']} passed")
    if summary["accuracy"] is not None:
        print(f"- Accuracy: {summary['accuracy'] * 100:.1f}%")
    print()
    print("| Case | Question | Result | Answer |")
    print("|---|---|---|---|")
    for r in results:
        for qr in r["questions"]:
            ans = str(qr["answer"])
            if not args.show_answers and len(ans) > 140:
                ans = ans[:137] + "..."
            print(f"| {r['id']} | {qr['id']} | {'PASS' if qr['passed'] else 'FAIL'} | {markdown_escape(ans)} |")
    failed = [(r["id"], qr) for r in results for qr in r["questions"] if not qr["passed"]]
    if failed:
        print()
        print("## Failures")
        for case_id, qr in failed:
            print(f"- `{case_id}/{qr['id']}`: {qr['reason']} — {qr['answer']!r}")
    return 0 if not failed else 1


if __name__ == "__main__":
    raise SystemExit(main())
