use std::io::Read;

/// CFB（OLE2）ファイル。`.xls` や `vbaProject.bin` の入れ物。
pub(crate) type CfbFile<'a> = cfb::CompoundFile<std::io::Cursor<&'a [u8]>>;

/// バイト列を CFB として開く。
pub(crate) fn cfb_open(data: &[u8]) -> Result<CfbFile<'_>, String> {
    cfb::CompoundFile::open(std::io::Cursor::new(data)).map_err(|e| format!("CFB: {}", e))
}

fn read_stream(stream: &mut impl Read) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    stream
        .read_to_end(&mut out)
        .map_err(|e| format!("CFB: {}", e))?;
    Ok(out)
}

/// `paths` を順に試して最初に見つかったストリームを読む。
pub(crate) fn cfb_stream(cfb: &mut CfbFile<'_>, paths: &[&str]) -> Result<Vec<u8>, String> {
    for path in paths {
        if let Ok(mut stream) = cfb.open_stream(path) {
            return read_stream(&mut stream);
        }
    }
    Err(format!("CFB: stream not found: {}", paths.join(" | ")))
}

/// VBA プロジェクトの `dir` ストリームを読む。
///
/// `.xls` の VBA プロジェクトは `/_VBA_PROJECT_CUR/VBA/dir` のように階層が
/// 異なることがあるため、既知のパスの後は `VBA` ストレージ配下の `dir` だけを
/// ツリー全体から探す（無関係な `dir` を拾わない）。
pub(crate) fn cfb_vba_dir(cfb: &mut CfbFile<'_>) -> Result<Vec<u8>, String> {
    let known = ["/VBA/dir", "/_VBA_PROJECT_CUR/VBA/dir", "/dir"];
    if let Ok(data) = cfb_stream(cfb, &known) {
        return Ok(data);
    }
    let mut candidates: Vec<std::path::PathBuf> = cfb
        .walk()
        .filter(|e| {
            e.is_stream()
                && e.name().eq_ignore_ascii_case("dir")
                && e.path()
                    .parent()
                    .and_then(|d| d.file_name())
                    .map(|n| n.to_string_lossy().eq_ignore_ascii_case("VBA"))
                    .unwrap_or(false)
        })
        .map(|e| e.path().to_path_buf())
        .collect();
    candidates.sort();
    for path in candidates {
        if let Ok(mut stream) = cfb.open_stream(&path) {
            return read_stream(&mut stream);
        }
    }
    Err(format!("CFB: stream not found: {}", known.join(" | ")))
}

#[derive(Debug, Clone)]
pub struct XlsFormControl {
    pub sheet: String,
    pub object_type: u16,
    pub object_id: u16,
    pub option_index: Option<usize>,
    pub checked: Option<bool>,
}

pub fn is_xls_cfb_bytes(data: &[u8]) -> bool {
    data.len() >= 8 && data[..8] == [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]
}

pub(crate) fn u16le(b: &[u8], pos: usize) -> Option<u16> {
    if pos + 2 > b.len() {
        return None;
    }
    Some(u16::from_le_bytes([b[pos], b[pos + 1]]))
}

pub(crate) fn u32le(b: &[u8], pos: usize) -> Option<u32> {
    if pos + 4 > b.len() {
        return None;
    }
    Some(u32::from_le_bytes([
        b[pos],
        b[pos + 1],
        b[pos + 2],
        b[pos + 3],
    ]))
}

fn read_short_unicode(data: &[u8], pos: usize) -> Option<String> {
    let cch = *data.get(pos)? as usize;
    let flags = *data.get(pos + 1)?;
    let mut p = pos + 2;
    let mut out = String::new();
    if (flags & 1) != 0 {
        for _ in 0..cch {
            let c = u16le(data, p)?;
            out.push(char::from_u32(c as u32).unwrap_or('\u{FFFD}'));
            p += 2;
        }
    } else {
        for _ in 0..cch {
            out.push(*data.get(p)? as char);
            p += 1;
        }
    }
    Some(out)
}

fn parse_boundsheets(wb: &[u8]) -> Vec<(String, u32)> {
    let mut sheets = Vec::new();
    let mut pos = 0usize;
    while pos + 4 <= wb.len() {
        let id = match u16le(wb, pos) {
            Some(v) => v,
            None => break,
        };
        let len = match u16le(wb, pos + 2) {
            Some(v) => v as usize,
            None => break,
        };
        let body = pos + 4;
        if body + len > wb.len() {
            break;
        }
        pos = body + len;
        if id == 0x000A {
            break;
        }
        if id == 0x0085 && len >= 8 {
            let off = u32le(wb, body).unwrap_or(0);
            if let Some(name) = read_short_unicode(wb, body + 6) {
                sheets.push((name, off));
            }
        }
    }
    sheets
}

pub fn parse_sheet_controls(sheet: &str, wb: &[u8], offset: u32) -> Vec<XlsFormControl> {
    let mut out = Vec::new();
    let mut pos = offset as usize;
    let mut option_index = 0usize;
    let mut guard = 0usize;
    while pos + 4 <= wb.len() && guard < 5_000_000 {
        guard += 1;
        let id = match u16le(wb, pos) {
            Some(v) => v,
            None => break,
        };
        let len = match u16le(wb, pos + 2) {
            Some(v) => v as usize,
            None => break,
        };
        let body = pos + 4;
        if body + len > wb.len() {
            break;
        }
        pos = body + len;
        if id == 0x000A {
            break;
        }
        if id != 0x005D || len < 27 {
            continue;
        }
        let object_type = u16le(wb, body + 4).unwrap_or(0);
        let object_id = u16le(wb, body + 6).unwrap_or(0);

        if !matches!(
            object_type,
            0x0006 | 0x0009 | 0x000A | 0x000B | 0x000C | 0x000D | 0x000E
        ) {
            continue;
        }
        let checked = if matches!(object_type, 0x000B | 0x000C) {
            Some(wb[body + 26] == 1)
        } else {
            None
        };

        // The msd-document-validator radio template uses OBJ type 0x000C
        // (OptionButton) in order. Keep the option ordinal for each sheet.
        let idx = if object_type == 0x000C {
            let i = option_index;
            option_index += 1;
            Some(i)
        } else {
            None
        };
        out.push(XlsFormControl {
            sheet: sheet.to_string(),
            object_type,
            object_id,
            option_index: idx,
            checked,
        });
    }
    out
}

pub fn read_xls_form_controls_bytes(data: &[u8]) -> Result<Vec<XlsFormControl>, String> {
    let mut cfb = cfb_open(data)?;
    let wb = cfb_stream(&mut cfb, &["/Workbook", "/Book"])?;
    let sheets = parse_boundsheets(&wb);
    let mut out = Vec::new();
    for (name, off) in sheets {
        out.extend(parse_sheet_controls(&name, &wb, off));
    }
    Ok(out)
}

pub fn form_type_name(t: u16) -> String {
    match t {
        0x0006 => "Button".to_string(),
        0x0009 => "ListBox".to_string(),
        0x000A => "ComboBox".to_string(),
        0x000B => "CheckBox".to_string(),
        0x000C => "OptionButton".to_string(),
        0x000D => "EditBox".to_string(),
        0x000E => "Label".to_string(),
        _ => format!("0x{:04X}", t),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_short_unicode() {
        let b = [2u8, 0, b'a', b'b'];
        assert_eq!(read_short_unicode(&b, 0).as_deref(), Some("ab"));
        let u = [1u8, 1, 0x42, 0x30];
        assert_eq!(read_short_unicode(&u, 0).as_deref(), Some("あ"));
    }

    #[test]
    fn parses_option_button_checked_state() {
        let mut wb = Vec::new();
        // OBJ record with a 30-byte payload. Type is at payload+4,
        // checked is at payload+26.
        wb.extend_from_slice(&0x005Du16.to_le_bytes());
        wb.extend_from_slice(&30u16.to_le_bytes());
        let mut payload = vec![0u8; 30];
        payload[4..6].copy_from_slice(&0x000Cu16.to_le_bytes());
        payload[6..8].copy_from_slice(&0x1234u16.to_le_bytes());
        payload[26] = 1;
        wb.extend_from_slice(&payload);
        wb.extend_from_slice(&0x000Au16.to_le_bytes());
        wb.extend_from_slice(&0u16.to_le_bytes());

        let controls = parse_sheet_controls("Sheet1", &wb, 0);
        assert_eq!(controls.len(), 1);
        assert_eq!(controls[0].object_type, 0x000C);
        assert_eq!(controls[0].option_index, Some(0));
        assert_eq!(controls[0].checked, Some(true));
    }
}
