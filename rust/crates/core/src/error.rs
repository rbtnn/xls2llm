//! 公開 API が返すエラー型。

use std::fmt;

/// xls2llm の公開 API が返すエラー。
#[derive(Debug)]
pub enum Error {
    /// `--sheet` で指定されたシートが見つからない。
    SheetNotFound(String),
    /// ブックを開けない・読めない。
    Workbook(calamine::Error),
    /// 数式を評価できない（`#VALUE!` などの Excel エラーや構文エラー）。
    Formula(String),
    /// 出力が大きすぎる（セル展開数の上限超過など）。
    TooLarge(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::SheetNotFound(name) => write!(f, "sheet not found: {}", name),
            Error::Workbook(e) => write!(f, "{}", e),
            Error::Formula(message) => write!(f, "{}", message),
            Error::TooLarge(message) => write!(f, "{}", message),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Workbook(e) => Some(e),
            _ => None,
        }
    }
}

impl From<calamine::Error> for Error {
    fn from(e: calamine::Error) -> Error {
        Error::Workbook(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn displays_messages() {
        assert_eq!(
            Error::SheetNotFound("Nope".to_string()).to_string(),
            "sheet not found: Nope"
        );
        assert_eq!(Error::Formula("#VALUE!".to_string()).to_string(), "#VALUE!");
    }
}
