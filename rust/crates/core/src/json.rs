//! 最小の JSON エンコーダ。
//!
//! serde_json の代わりに使う。出力は serde_json の既定と同じ形式に合わせる：
//! オブジェクトのキーは辞書順に並べ、区切りに空白を入れず、f64 は
//! serde_json と同じ `zmij` で書く（10 進表記は指数 -5..=15、それ以外は
//! `1.5e+20` 形式）。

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
        Json::Int(i64::try_from(n).unwrap_or(i64::MAX))
    }

    pub fn opt_size(n: Option<usize>) -> Json {
        match n {
            Some(v) => Json::size(v),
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
                // serde_json と同じくキーは辞書順。重複キーは後勝ちにする。
                let mut sorted: Vec<&(String, Json)> = pairs.iter().collect();
                sorted.sort_by(|a, b| a.0.cmp(&b.0));
                let mut merged: Vec<&(String, Json)> = Vec::with_capacity(sorted.len());
                for item in sorted {
                    match merged.last_mut() {
                        Some(last) if last.0 == item.0 => *last = item,
                        _ => merged.push(item),
                    }
                }
                let sorted = merged;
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

/// f64 を serde_json と同じ表記で書く。非有限値は `null`。
pub fn write_f64(out: &mut String, v: f64) {
    if !v.is_finite() {
        out.push_str("null");
        return;
    }
    let mut buf = zmij::Buffer::new();
    out.push_str(buf.format_finite(v));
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
    fn matches_serde_json_for_many_values() {
        let mut state = 0x1234_5678u64;
        for _ in 0..100_000 {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let v = f64::from_bits(state);
            if !v.is_finite() {
                continue;
            }
            assert_eq!(f(v), serde_json::to_string(&v).unwrap(), "value {v:?}");
        }
    }

    #[test]
    fn escapes_strings() {
        let j = Json::str("a\"b\\c\nd\u{01}é");
        assert_eq!(j.to_json_string(), "\"a\\\"b\\\\c\\nd\\u0001é\"");
    }

    #[test]
    fn duplicate_keys_keep_last_value() {
        let j = Json::object(vec![
            ("a", Json::Int(1)),
            ("b", Json::Int(2)),
            ("a", Json::Int(3)),
        ]);
        assert_eq!(j.to_json_string(), "{\"a\":3,\"b\":2}");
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
