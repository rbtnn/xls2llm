// Minimal WebAssembly loader for xls2llm-core. No wasm-bindgen runtime is required.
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

  const { instance } = await WebAssembly.instantiate(bytes, {});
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
  };
}
