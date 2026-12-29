// Minimal WebAssembly loader for xls2llm-core. No wasm-bindgen runtime is required.
//
// calamine 0.41 の依存（zip 9 の getrandom と cfb の web-time）が wasm32 向けに
// wasm-bindgen の最小シムを要求する。読み取り専用の経路では呼ばれないので、
// 未使用のインポートだけをスタブで埋める。未知のインポートが増えた場合は
// 起動時に落として気付けるようにする。
const WINDGEN_STUBS = [
  /^__wbindgen_describe/, // 型記述用（wasm-bindgen の JS グルー専用）
  /^__wbindgen_object_drop_ref$/,
  /^__wbindgen_externref_/, // externref テーブルの初期化
  /jspi_spawn_poll/, // JSPI（未使用）
  /__wbindgen_throw/, // ホスト側の throw
];

function wasmImports(module) {
  const imports = {};
  for (const { module: name, name: field } of WebAssembly.Module.imports(module)) {
    if (!WINDGEN_STUBS.some((re) => re.test(field))) {
      throw new Error(`xls2llm wasm: unexpected import ${name}.${field}`);
    }
    (imports[name] ||= {})[field] = /__wbindgen_throw/.test(field)
      ? () => {
          throw new Error('xls2llm wasm: host throw');
        }
      : () => 0;
  }
  return imports;
}

export async function createXls2Llm(source = new URL('./xls2llm_wasm.wasm', import.meta.url)) {
  let bytes;
  if (source instanceof ArrayBuffer) {
    bytes = source;
  } else if (ArrayBuffer.isView(source)) {
    bytes = source;
  } else {
    const response = await fetch(source);
    if (!response.ok) throw new Error(`xls2llm wasm load failed: ${response.status}`);
    bytes = await response.arrayBuffer();
  }

  const module = await WebAssembly.compile(bytes);
  const instance = await WebAssembly.instantiate(module, wasmImports(module));
  const e = instance.exports;
  const memory = e.memory;
  const decoder = new TextDecoder('utf-8');

  function call(fn, input) {
    const data = input instanceof Uint8Array ? input : new Uint8Array(input);
    const inPtr = e.xls2llm_alloc(data.length);
    try {
      new Uint8Array(memory.buffer, inPtr, data.length).set(data);
      const packed = BigInt(e[fn](inPtr, data.length));
      const outPtr = Number((packed >> 32n) & 0xffffffffn);
      const outLen = Number(packed & 0xffffffffn);
      try {
        return decoder.decode(new Uint8Array(memory.buffer, outPtr, outLen));
      } finally {
        e.xls2llm_free_result(outPtr, outLen);
      }
    } finally {
      e.xls2llm_free(inPtr, data.length);
    }
  }

  return {
    renderMarkdown(input) {
      return call('xls2llm_render_markdown', input);
    },
    parseWorkbook(input) {
      return JSON.parse(call('xls2llm_parse_workbook', input));
    },
    readFormControls(input) {
      const text = call('xls2llm_read_form_controls', input);
      const value = JSON.parse(text);
      if (!Array.isArray(value)) {
        throw new Error(value && value.error ? value.error : 'failed to read form controls');
      }
      return value;
    },
    evalFormula(input, expression, sheet = null) {
      const data = input instanceof Uint8Array ? input : new Uint8Array(input);
      const enc = new TextEncoder();
      const sheetBytes = sheet == null ? new Uint8Array(0) : enc.encode(String(sheet));
      const exprBytes = enc.encode(String(expression));
      const dataPtr = e.xls2llm_alloc(data.length);
      const sheetPtr = e.xls2llm_alloc(sheetBytes.length);
      const exprPtr = e.xls2llm_alloc(exprBytes.length);
      try {
        new Uint8Array(memory.buffer, dataPtr, data.length).set(data);
        if (sheetBytes.length) new Uint8Array(memory.buffer, sheetPtr, sheetBytes.length).set(sheetBytes);
        if (exprBytes.length) new Uint8Array(memory.buffer, exprPtr, exprBytes.length).set(exprBytes);
        const packed = BigInt(e.xls2llm_eval_formula(
          dataPtr, data.length, sheetPtr, sheetBytes.length, exprPtr, exprBytes.length
        ));
        const outPtr = Number((packed >> 32n) & 0xffffffffn);
        const outLen = Number(packed & 0xffffffffn);
        let text;
        try {
          text = decoder.decode(new Uint8Array(memory.buffer, outPtr, outLen));
        } finally {
          e.xls2llm_free_result(outPtr, outLen);
        }
        const value = JSON.parse(text);
        if (!value.ok) throw new Error(value.error || 'formula evaluation failed');
        return value.value;
      } finally {
        e.xls2llm_free(dataPtr, data.length);
        e.xls2llm_free(sheetPtr, sheetBytes.length);
        e.xls2llm_free(exprPtr, exprBytes.length);
      }
    },
  };
}
