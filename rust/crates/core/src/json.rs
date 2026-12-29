//! 最小の JSON エンコーダ。
//!
//! serde_json の代わりに使う。出力は serde_json の既定と同じ形式に合わせる：
//! オブジェクトのキーは辞書順に並べ、区切りに空白を入れず、f64 は最短の
//! 往復表現（10 進表記は指数 -5..=15、それ以外は `1.5e+20` 形式）で書く。
//! 最短表現が同点になるごく一部の値では最終桁が 1 ずれることがあるが、
//! どちらも同じ f64 に読み戻せる。

pub enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    pub fn str<S: Into<String>>(s: S) -> Json {
        Json::Str(s.into())
    }

    pub fn int<N: Into<i64>>(n: N) -> Json {
        Json::Int(n.into())
    }

    pub fn size(n: usize) -> Json {
        Json::Int(n as i64)
    }

    pub fn opt_size(n: Option<usize>) -> Json {
        match n {
            Some(v) => Json::Int(v as i64),
            None => Json::Null,
        }
    }

    pub fn float(f: f64) -> Json {
        Json::Float(f)
    }

    pub fn bool(b: bool) -> Json {
        Json::Bool(b)
    }

    pub fn array(items: Vec<Json>) -> Json {
        Json::Array(items)
    }

    pub fn object(pairs: Vec<(&str, Json)>) -> Json {
        Json::Object(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    }

    pub fn opt_str(s: Option<&str>) -> Json {
        match s {
            Some(v) => Json::Str(v.to_string()),
            None => Json::Null,
        }
    }

    pub fn opt_int<N: Into<i64>>(n: Option<N>) -> Json {
        match n {
            Some(v) => Json::Int(v.into()),
            None => Json::Null,
        }
    }

    pub fn to_json_string(&self) -> String {
        let mut out = String::new();
        self.write(&mut out);
        out
    }

    fn write(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(true) => out.push_str("true"),
            Json::Bool(false) => out.push_str("false"),
            Json::Int(n) => out.push_str(&n.to_string()),
            Json::Float(f) => write_f64(out, *f),
            Json::Str(s) => write_str(out, s),
            Json::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write(out);
                }
                out.push(']');
            }
            Json::Object(pairs) => {
                let mut sorted: Vec<&(String, Json)> = pairs.iter().collect();
                sorted.sort_by(|a, b| a.0.cmp(&b.0));
                out.push('{');
                for (i, (key, value)) in sorted.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_str(out, key);
                    out.push(':');
                    value.write(out);
                }
                out.push('}');
            }
        }
    }
}

fn write_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str("\\u");
                out.push_str(&format!("{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// f64 を serde_json（ryu）と同じ配置で書く。非有限値は `null`。
pub fn write_f64(out: &mut String, v: f64) {
    if !v.is_finite() {
        out.push_str("null");
        return;
    }
    if v == 0.0 {
        out.push_str(if v.is_sign_negative() { "-0.0" } else { "0.0" });
        return;
    }
    if v.is_sign_negative() {
        out.push('-');
    }
    // Rust の Debug 表記は最短の往復表現を返す（例: "1.5e-7", "100.0"）。
    let repr = format!("{:?}", v.abs());
    let (mantissa, exp_part) = match repr.split_once('e') {
        Some((m, e)) => (m, e.parse::<i32>().unwrap_or(0)),
        None => (repr.as_str(), 0),
    };
    let dot = mantissa
        .find('.')
        .map(|p| p as i32)
        .unwrap_or(mantissa.len() as i32);
    let mut digits: Vec<u8> = mantissa.bytes().filter(|b| *b != b'.').collect();
    let mut exp = exp_part + dot - 1;
    let mut start = 0;
    while start + 1 < digits.len() && digits[start] == b'0' {
        start += 1;
        exp -= 1;
    }
    digits.drain(..start);
    while digits.len() > 1 && digits[digits.len() - 1] == b'0' {
        digits.pop();
    }
    let digits: String = digits.iter().map(|b| *b as char).collect();

    if (-5..16).contains(&exp) {
        if exp >= 0 {
            let int_len = (exp + 1) as usize;
            if digits.len() <= int_len {
                out.push_str(&digits);
                for _ in 0..(int_len - digits.len()) {
                    out.push('0');
                }
                out.push_str(".0");
            } else {
                out.push_str(&digits[..int_len]);
                out.push('.');
                out.push_str(&digits[int_len..]);
            }
        } else {
            out.push_str("0.");
            for _ in 0..(-exp - 1) {
                out.push('0');
            }
            out.push_str(&digits);
        }
    } else {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        out.push(if exp < 0 { '-' } else { '+' });
        out.push_str(&exp.abs().to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(v: f64) -> String {
        let mut out = String::new();
        write_f64(&mut out, v);
        out
    }

    #[test]
    fn formats_floats_like_serde_json() {
        assert_eq!(f(0.0), "0.0");
        assert_eq!(f(-0.0), "-0.0");
        assert_eq!(f(1.0), "1.0");
        assert_eq!(f(0.1), "0.1");
        assert_eq!(f(1e15), "1000000000000000.0");
        assert_eq!(f(1e16), "1e+16");
        assert_eq!(f(1e-4), "0.0001");
        assert_eq!(f(1e-5), "0.00001");
        assert_eq!(f(1e-6), "1e-6");
        assert_eq!(f(1.5e-7), "1.5e-7");
        assert_eq!(f(f64::MAX), "1.7976931348623157e+308");
        assert_eq!(f(f64::NAN), "null");
        assert_eq!(f(f64::INFINITY), "null");
    }

    #[test]
    fn escapes_strings() {
        let j = Json::str("a\"b\\c\nd\u{01}é");
        assert_eq!(j.to_json_string(), "\"a\\\"b\\\\c\\nd\\u0001é\"");
    }

    #[test]
    fn sorts_object_keys() {
        let j = Json::object(vec![
            ("b", Json::Int(1)),
            ("a", Json::array(vec![Json::Null, Json::Bool(true)])),
        ]);
        assert_eq!(j.to_json_string(), "{\"a\":[null,true],\"b\":1}");
    }
}
