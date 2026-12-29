use std::slice;
use xls2llm_core::xls_forms::{form_type_name, read_xls_form_controls_bytes};
use xls2llm_core::formula::eval_formula;
use xls2llm_core::{parse_workbook_json, render_workbook, Options};

fn pack_string(s: String) -> u64 {
    let mut bytes = s.into_bytes().into_boxed_slice();
    let len = bytes.len();
    let ptr = bytes.as_mut_ptr();
    std::mem::forget(bytes);
    ((ptr as u64) << 32) | (len as u64 & 0xFFFF_FFFF)
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

#[no_mangle]
pub extern "C" fn xls2llm_alloc(len: usize) -> *mut u8 {
    let mut v = vec![0u8; len];
    let boxed = v.as_mut_slice().to_vec().into_boxed_slice();
    Box::into_raw(boxed) as *mut u8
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
/// `ptr` は `len` バイト以上の読み取り可能な領域を指すこと（`len == 0` なら NULL でもよい）。
#[no_mangle]
pub unsafe extern "C" fn xls2llm_render_markdown(ptr: *const u8, len: usize) -> u64 {
    let data = if len == 0 || ptr.is_null() {
        &[][..]
    } else {
        slice::from_raw_parts(ptr, len)
    };
    match render_workbook(data, "", &Options::default()) {
        Ok(md) => pack_string(md),
        Err(e) => pack_string(format!("{{\"error\":\"{}\"}}", json_escape(&e.to_string()))),
    }
}

/// # Safety
/// `ptr` は `len` バイト以上の読み取り可能な領域を指すこと（`len == 0` なら NULL でもよい）。
#[no_mangle]
pub unsafe extern "C" fn xls2llm_read_form_controls(ptr: *const u8, len: usize) -> u64 {
    let data = if len == 0 || ptr.is_null() {
        &[][..]
    } else {
        slice::from_raw_parts(ptr, len)
    };
    match read_xls_form_controls_bytes(data) {
        Ok(controls) => {
            let mut out = String::from("[");
            for (i, c) in controls.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str("{\"sheet\":\"");
                out.push_str(&json_escape(&c.sheet));
                out.push_str("\",\"objectId\":");
                out.push_str(&c.object_id.to_string());
                out.push_str(",\"objectType\":");
                out.push_str(&c.object_type.to_string());
                out.push_str(",\"kind\":\"");
                out.push_str(&json_escape(&form_type_name(c.object_type)));
                out.push_str("\",\"optionIndex\":");
                match c.option_index {
                    Some(v) => out.push_str(&v.to_string()),
                    None => out.push_str("null"),
                }
                out.push_str(",\"checked\":");
                match c.checked {
                    Some(true) => out.push_str("true"),
                    Some(false) => out.push_str("false"),
                    None => out.push_str("null"),
                }
                out.push('}');
            }
            out.push(']');
            pack_string(out)
        }
        Err(e) => pack_string(format!("{{\"error\":\"{}\"}}", json_escape(&e))),
    }
}

/// # Safety
/// `ptr` は `len` バイト以上の読み取り可能な領域を指すこと（`len == 0` なら NULL でもよい）。
#[no_mangle]
pub unsafe extern "C" fn xls2llm_parse_workbook(ptr: *const u8, len: usize) -> u64 {
    let data = if len == 0 || ptr.is_null() {
        &[][..]
    } else {
        slice::from_raw_parts(ptr, len)
    };
    match parse_workbook_json(data) {
        Ok(json) => pack_string(json),
        Err(e) => pack_string(format!("{{\"error\":\"{}\"}}", json_escape(&e.to_string()))),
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
    let data = if len == 0 || ptr.is_null() {
        &[][..]
    } else {
        slice::from_raw_parts(ptr, len)
    };
    let sheet = if sheet_len == 0 || sheet_ptr.is_null() {
        None
    } else {
        std::str::from_utf8(slice::from_raw_parts(sheet_ptr, sheet_len)).ok()
    };
    let expr = if expr_len == 0 || expr_ptr.is_null() {
        ""
    } else {
        match std::str::from_utf8(slice::from_raw_parts(expr_ptr, expr_len)) {
            Ok(v) => v,
            Err(_) => {
                return pack_string(
                    "{\"ok\":false,\"error\":\"expression is not valid UTF-8\"}".to_string(),
                )
            }
        }
    };
    match eval_formula(data, sheet, expr) {
        Ok(value) => pack_string(format!(
            "{{\"ok\":true,\"value\":\"{}\"}}",
            json_escape(&value)
        )),
        Err(e) => pack_string(format!(
            "{{\"ok\":false,\"error\":\"{}\"}}",
            json_escape(&e)
        )),
    }
}
