// wasm32 ビルドの動作確認。論理セル数の計算など、64bit では通って
// wasm32 で壊れる回帰を含む（`COUNTIF(A:XFD,">0")` は論理セル数が 2^34）。
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createXls2Llm } from '../pkg/xls2llm.js';

const here = dirname(fileURLToPath(import.meta.url));
const core = await createXls2Llm(
  readFileSync(join(here, '../pkg/xls2llm_wasm.wasm')),
);
const book = readFileSync(join(here, '../../../../tests/fixtures/eval.xlsx'));

const cases = [
  ['=SUM(A1:A3)', '6'],
  ['=COUNTIF(A:XFD,">0")', '30'],
  ['=COUNTIF(A:A,">0")', '3'],
  ['=COUNTIF(A:A,"")', '1048573'],
  ['=COUNTBLANK(2:2)', '16373'],
  ['=COUNTBLANK(2:1)', '32746'],
  ['=COUNTIFS(Data!A:A,">0",Other!A:A,">0")', '2'],
  ['=SUMIF(Other!1:1,"",Data!A1)', '45462.23'],
  ['=TEXT(1.234/86400,"ss.000")', '01.234'],
  ['=SUM((A1,(A2,A3)))', '6'],
  ['=COUNT((F2,A1))', '1'],
  ['=COUNTBLANK(F2)', '0'],
  ['=ROWS(A:A)', '1048576'],
];

let failed = 0;
for (const [expr, want] of cases) {
  const got = core.evalFormula(book, expr, 'Data');
  if (got !== want) {
    failed += 1;
    console.error(`NG ${expr}: got ${got}, want ${want}`);
  } else {
    console.log(`ok ${expr} = ${got}`);
  }
}
if (failed > 0) {
  process.exit(1);
}
