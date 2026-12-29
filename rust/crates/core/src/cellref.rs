//! A1 形式のセル参照まわりのユーティリティ。

/// `"A1"` 形式（`$A$1` のような絶対参照も可）を 1 始まりの `(行, 列)` に変換する。
pub(crate) fn parse_a1(s: &str) -> Option<(u32, u32)> {
    let mut t = s.trim();
    if let Some(rest) = t.strip_prefix('$') {
        t = rest;
    }
    let bytes = t.as_bytes();
    let mut col = 0u32;
    let mut i = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
        // 長い英字列で u32 がオーバーフローしないように checked 演算を使う。
        col = col
            .checked_mul(26)?
            .checked_add((bytes[i].to_ascii_uppercase() - b'A' + 1) as u32)?;
        i += 1;
    }
    if col == 0 || i == bytes.len() {
        return None;
    }
    if bytes[i] == b'$' {
        i += 1;
    }
    let start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == start || i != bytes.len() {
        return None;
    }
    let row: u32 = t[start..].parse().ok()?;
    if row == 0 {
        return None;
    }
    Some((row, col))
}

/// `"2"` / `"$2"` を 1 始まりの行番号に変換する（`2:2` の全行参照用）。
pub(crate) fn parse_row(s: &str) -> Option<u32> {
    let t = s.trim().strip_prefix('$').unwrap_or(s.trim());
    if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let row: u32 = t.parse().ok()?;
    if row == 0 || row > 1_048_576 {
        return None;
    }
    Some(row)
}

/// `"F"` / `"$F"` を 1 始まりの列番号に変換する。
pub(crate) fn parse_col(s: &str) -> Option<u32> {
    let t = s.trim().trim_start_matches('$');
    if t.is_empty() || !t.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let mut col = 0u32;
    for b in t.bytes() {
        col = col
            .checked_mul(26)?
            .checked_add((b.to_ascii_uppercase() - b'A' + 1) as u32)?;
    }
    Some(col)
}

/// 0 始まりの `(行, 列)` から `"A1"` 形式を作る。
pub(crate) fn cell_ref(row: u32, col: u32) -> String {
    format!("{}{}", column_name(col as usize + 1), row + 1)
}

/// 1 始まりの列番号から列名（`"A"`..`"XFD"`）を作る。
pub(crate) fn column_name(mut n: usize) -> String {
    let mut bytes = Vec::new();
    while n > 0 {
        let r = (n - 1) % 26;
        bytes.push(b'A' + r as u8);
        n = (n - 1) / 26;
    }
    bytes.reverse();
    String::from_utf8(bytes).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats_references() {
        assert_eq!(parse_a1("A1"), Some((1, 1)));
        assert_eq!(parse_a1("$AB$12"), Some((12, 28)));
        assert_eq!(parse_a1("A"), None);
        assert_eq!(parse_a1("1"), None);
        assert_eq!(parse_a1("A1B"), None);
        assert_eq!(parse_row("2"), Some(2));
        assert_eq!(parse_row("$12"), Some(12));
        assert_eq!(parse_row("0"), None);
        assert_eq!(parse_row("A1"), None);
        assert_eq!(parse_row("1048577"), None);
        assert_eq!(parse_col("F"), Some(6));
        assert_eq!(parse_col("$AA"), Some(27));
        assert_eq!(parse_col("A1"), None);
        assert_eq!(cell_ref(0, 0), "A1");
        assert_eq!(cell_ref(9, 27), "AB10");
        assert_eq!(column_name(1), "A");
        assert_eq!(column_name(28), "AB");
        assert_eq!(column_name(16384), "XFD");
        // 極端に長い英字列でもオーバーフローせず None になる
        assert_eq!(parse_col("AAAAAAAAAAAAAAAAAAAAAAAA"), None);
        assert_eq!(parse_a1("AAAAAAAAAAAAAAAAAAAAAAAA1"), None);
    }
}
