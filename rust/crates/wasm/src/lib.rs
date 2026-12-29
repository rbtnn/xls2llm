use std::slice;
use xls2llm_core::formula::eval_formula;
use xls2llm_core::json::Json;
use xls2llm_core::xls_forms::read_xls_form_controls_bytes;
use xls2llm_core::{form_control_json, parse_workbook_json, render_workbook, Options};

/// 32 ビットのポインタと 32 ビットの長さを 1 つの u64 に詰める（wasm32 専用の ABI）。
fn pack_string(s: String) -> u64 {
    let mut bytes = s.into_bytes().into_boxed_slice();
    let len = bytes.len();
    let ptr = bytes.as_mut_ptr();
    std::mem::forget(bytes);
    ((ptr as u64) << 32) | (len as u64 & 0xFFFF_FFFF)
}

fn error_json(message: &str) -> u64 {
    pack_string(Json::object(vec![("error", Json::str(message))]).to_json_string())
}

#[no_mangle]
pub extern "C" fn xls2llm_alloc(len: usize) -> *mut u8 {
    Box::into_raw(vec![0u8; len].into_boxed_slice()) as *mut u8
}

/// # Safety
/// `ptr` は `xls2llm_alloc` が返したポインタか NULL で、`len` は確保時の長さと一致していること。
#[no_mangle]
pub unsafe extern "C" fn xls2llm_free(ptr: *mut u8, len: usize) {
    if ptr.is_null() {
        return;
    }
    let slice = std::ptr::slice_from_raw_parts_mut(ptr, len);
    drop(Box::from_raw(slice));
}

/// # Safety
/// `ptr` は `xls2llm_*` が返した結果ポインタか NULL で、`len` はその結果の長さと一致していること。
#[no_mangle]
pub unsafe extern "C" fn xls2llm_free_result(ptr: *mut u8, len: usize) {
    xls2llm_free(ptr, len);
}

/// # Safety
/// `ptr` は `len` バイト以上の読み取り可能な領域を指し、返すスライスの生存期間中
/// 有効で、他の可変参照と重ならないこと（`len == 0` なら NULL でもよい）。
unsafe fn input_slice<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if len == 0 || ptr.is_null() {
        &[]
    } else {
        slice::from_raw_parts(ptr, len)
    }
}

/// # Safety
/// `ptr` は `len` バイト以上の読み取り可能な領域を指すこと（`len == 0` なら NULL でもよい）。
#[no_mangle]
pub unsafe extern "C" fn xls2llm_render_markdown(ptr: *const u8, len: usize) -> u64 {
    let data = unsafe { input_slice(ptr, len) };
    match render_workbook(data, "", &Options::default()) {
        Ok(md) => pack_string(md),
        Err(e) => error_json(&e.to_string()),
    }
}

/// # Safety
/// `ptr` は `len` バイト以上の読み取り可能な領域を指すこと（`len == 0` なら NULL でもよい）。
#[no_mangle]
pub unsafe extern "C" fn xls2llm_read_form_controls(ptr: *const u8, len: usize) -> u64 {
    let data = unsafe { input_slice(ptr, len) };
    match read_xls_form_controls_bytes(data) {
        Ok(controls) => {
            let items: Vec<Json> = controls.iter().map(form_control_json).collect();
            pack_string(Json::array(items).to_json_string())
        }
        Err(e) => error_json(&e),
    }
}

/// # Safety
/// `ptr` は `len` バイト以上の読み取り可能な領域を指すこと（`len == 0` なら NULL でもよい）。
#[no_mangle]
pub unsafe extern "C" fn xls2llm_parse_workbook(ptr: *const u8, len: usize) -> u64 {
    let data = unsafe { input_slice(ptr, len) };
    match parse_workbook_json(data) {
        Ok(json) => pack_string(json),
        Err(e) => error_json(&e.to_string()),
    }
}

/// # Safety
/// `ptr` / `sheet_ptr` / `expr_ptr` はそれぞれの長さ以上の読み取り可能な領域を指すこと（長さ 0 なら NULL でもよい）。
#[no_mangle]
pub unsafe extern "C" fn xls2llm_eval_formula(
    ptr: *const u8,
    len: usize,
    sheet_ptr: *const u8,
    sheet_len: usize,
    expr_ptr: *const u8,
    expr_len: usize,
) -> u64 {
    let data = unsafe { input_slice(ptr, len) };
    let sheet = if sheet_len == 0 || sheet_ptr.is_null() {
        None
    } else {
        std::str::from_utf8(unsafe { input_slice(sheet_ptr, sheet_len) }).ok()
    };
    let expr = if expr_len == 0 || expr_ptr.is_null() {
        ""
    } else {
        match std::str::from_utf8(unsafe { input_slice(expr_ptr, expr_len) }) {
            Ok(v) => v,
            Err(_) => {
                return pack_string(
                    Json::object(vec![
                        ("ok", Json::bool(false)),
                        ("error", Json::str("expression is not valid UTF-8")),
                    ])
                    .to_json_string(),
                )
            }
        }
    };
    match eval_formula(data, sheet, expr) {
        Ok(value) => pack_string(
            Json::object(vec![("ok", Json::bool(true)), ("value", Json::str(value))])
                .to_json_string(),
        ),
        Err(e) => pack_string(
            Json::object(vec![
                ("ok", Json::bool(false)),
                ("error", Json::str(e.to_string())),
            ])
            .to_json_string(),
        ),
    }
}
