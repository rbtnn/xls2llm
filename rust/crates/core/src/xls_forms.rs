const FREE: u32 = 0xFFFF_FFFF;
const END: u32 = 0xFFFF_FFFE;
const FATSECT: u32 = 0xFFFF_FFFD;
const DIFSECT: u32 = 0xFFFF_FFFC;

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

pub(crate) struct Cfb {
    data: Vec<u8>,
    sector_size: usize,
    mini_sector_size: usize,
    mini_cutoff: u32,
    fat: Vec<u32>,
    minifat: Vec<u32>,
    entries: Vec<CfbEntry>,
    mini_stream: Vec<u8>,
}

#[derive(Clone)]
struct CfbEntry {
    name: String,
    typ: u8,
    left: i32,
    right: i32,
    child: i32,
    start: u32,
    size: u32,
}

fn read_chain(
    start: u32,
    table: &[u32],
    data: &[u8],
    sector_size: usize,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut cur = start;
    while cur != END && cur != FREE {
        if !seen.insert(cur) {
            return Err("CFB: FAT cycle".to_string());
        }
        let off = 512usize
            .checked_add(
                (cur as usize)
                    .checked_mul(sector_size)
                    .ok_or("CFB: overflow")?,
            )
            .ok_or("CFB: overflow")?;
        if off + sector_size > data.len() {
            return Err(format!("CFB: sector out of range: {}", cur));
        }
        out.extend_from_slice(&data[off..off + sector_size]);
        cur = *table.get(cur as usize).ok_or("CFB: bad FAT chain")?;
    }
    Ok(out)
}

fn read_mini_chain(
    start: u32,
    minifat: &[u32],
    mini_stream: &[u8],
    mini_sector_size: usize,
    size: usize,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(size);
    let mut seen = std::collections::HashSet::new();
    let mut cur = start;
    while cur != END && cur != FREE && out.len() < size {
        if !seen.insert(cur) {
            return Err("CFB: mini FAT cycle".to_string());
        }
        let off = (cur as usize)
            .checked_mul(mini_sector_size)
            .ok_or("CFB: mini overflow")?;
        if off + mini_sector_size > mini_stream.len() {
            return Err(format!("CFB: mini sector out of range: {}", cur));
        }
        let take = std::cmp::min(mini_sector_size, size - out.len());
        out.extend_from_slice(&mini_stream[off..off + take]);
        cur = *minifat.get(cur as usize).ok_or("CFB: bad mini FAT")?;
    }
    Ok(out)
}

impl Cfb {
    pub(crate) fn open(data: &[u8]) -> Result<Cfb, String> {
        if data.len() < 512
            || data[0] != 0xD0
            || data[1] != 0xCF
            || data[2] != 0x11
            || data[3] != 0xE0
            || data[4] != 0xA1
            || data[5] != 0xB1
            || data[6] != 0x1A
            || data[7] != 0xE1
        {
            return Err("CFB: bad magic".to_string());
        }

        let major = u16le(&data, 26).ok_or("CFB: truncated header")?;
        let sector_shift = u16le(&data, 30).ok_or("CFB: truncated header")? as usize;
        let mini_shift = u16le(&data, 32).ok_or("CFB: truncated header")? as usize;
        if major != 3 && major != 4 {
            return Err(format!("CFB: unsupported major version {}", major));
        }
        let sector_size = 1usize << sector_shift;
        let mini_sector_size = 1usize << mini_shift;
        let first_dir = u32le(&data, 48).ok_or("CFB: truncated header")?;
        let mini_cutoff = u32le(&data, 56).ok_or("CFB: truncated header")?;
        let first_minifat = u32le(&data, 60).ok_or("CFB: truncated header")?;
        let first_difat = u32le(&data, 68).ok_or("CFB: truncated header")?;

        let mut fat_sectors = Vec::new();
        for i in 0..109 {
            if let Some(v) = u32le(&data, 76 + i * 4) {
                if v != FREE && v != END && v != FATSECT && v != DIFSECT {
                    fat_sectors.push(v);
                }
            }
        }
        let mut difat = first_difat;
        let mut guard = 0usize;
        while difat != END && difat != FREE && guard < 10000 {
            guard += 1;
            let off = 512usize
                .checked_add(difat as usize * sector_size)
                .ok_or("CFB: DIFAT overflow")?;
            if off + sector_size > data.len() {
                return Err("CFB: DIFAT out of range".to_string());
            }
            let per = sector_size / 4;
            for i in 0..per.saturating_sub(1) {
                if let Some(v) = u32le(&data, off + i * 4) {
                    if v != FREE && v != END && v != FATSECT && v != DIFSECT {
                        fat_sectors.push(v);
                    }
                }
            }
            difat = u32le(&data, off + (per - 1) * 4).unwrap_or(END);
        }

        let mut fat = Vec::new();
        for s in fat_sectors {
            let off = 512usize
                .checked_add(s as usize * sector_size)
                .ok_or("CFB: FAT overflow")?;
            if off + sector_size > data.len() {
                return Err("CFB: FAT sector out of range".to_string());
            }
            for i in 0..sector_size / 4 {
                fat.push(u32le(&data, off + i * 4).unwrap_or(FREE));
            }
        }

        let dir_bytes = read_chain(first_dir, &fat, &data, sector_size)?;
        let mut entries = Vec::new();
        let count = dir_bytes.len() / 128;
        for i in 0..count {
            let off = i * 128;
            let name_len = u16le(&dir_bytes, off + 64).unwrap_or(0) as usize;
            let chars = if name_len >= 2 { name_len / 2 - 1 } else { 0 };
            let mut name = String::new();
            for j in 0..chars {
                if let Some(c) = u16le(&dir_bytes, off + j * 2) {
                    name.push(char::from_u32(c as u32).unwrap_or('\u{FFFD}'));
                }
            }
            let typ = *dir_bytes.get(off + 66).unwrap_or(&0);
            let left = u32le(&dir_bytes, off + 68).unwrap_or(0xFFFF_FFFF) as i32;
            let right = u32le(&dir_bytes, off + 72).unwrap_or(0xFFFF_FFFF) as i32;
            let child = u32le(&dir_bytes, off + 76).unwrap_or(0xFFFF_FFFF) as i32;
            let start = u32le(&dir_bytes, off + 116).unwrap_or(END);
            let size_low = u32le(&dir_bytes, off + 120).unwrap_or(0);
            let size_high = if major == 4 {
                u32le(&dir_bytes, off + 124).unwrap_or(0)
            } else {
                0
            };
            let size = if major == 4 {
                ((size_high as u64) << 32 | size_low as u64) as u32
            } else {
                size_low
            };
            entries.push(CfbEntry {
                name,
                typ,
                left,
                right,
                child,
                start,
                size,
            });
        }

        let mut mini_stream = Vec::new();
        if let Some(root) = entries.iter().find(|e| e.typ == 5) {
            if root.start != END && root.start != FREE && root.size > 0 {
                let raw = read_chain(root.start, &fat, &data, sector_size)?;
                let n = std::cmp::min(root.size as usize, raw.len());
                mini_stream.extend_from_slice(&raw[..n]);
            }
        }

        let mut minifat = Vec::new();
        if first_minifat != END && first_minifat != FREE {
            let raw = read_chain(first_minifat, &fat, &data, sector_size)?;
            for i in 0..raw.len() / 4 {
                minifat.push(u32le(&raw, i * 4).unwrap_or(FREE));
            }
        }

        Ok(Cfb {
            data: data.to_vec(),
            sector_size,
            mini_sector_size,
            mini_cutoff,
            fat,
            minifat,
            entries,
            mini_stream,
        })
    }

    fn subtree(&self, root: i32) -> Vec<usize> {
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            if node < 0 || node as usize >= self.entries.len() || !seen.insert(node) {
                continue;
            }
            out.push(node as usize);
            let e = &self.entries[node as usize];
            if e.left >= 0 {
                stack.push(e.left);
            }
            if e.right >= 0 {
                stack.push(e.right);
            }
        }
        out
    }

    pub(crate) fn stream_in_storage(
        &self,
        storage: &str,
        names: &[&str],
    ) -> Result<Vec<u8>, String> {
        let parent = self
            .entries
            .iter()
            .position(|e| e.typ == 1 && e.name.eq_ignore_ascii_case(storage))
            .ok_or_else(|| format!("CFB: storage not found: {}", storage))?;
        let children = self.subtree(self.entries[parent].child);
        for name in names {
            for idx in &children {
                let e = &self.entries[*idx];
                if e.typ != 2 || !e.name.eq_ignore_ascii_case(name) {
                    continue;
                }
                return self.read_entry(e);
            }
        }
        Err(format!(
            "CFB: stream not found: {}/{}",
            storage,
            names.join("/")
        ))
    }

    fn read_entry(&self, e: &CfbEntry) -> Result<Vec<u8>, String> {
        let size = e.size as usize;
        if size == 0 {
            return Ok(Vec::new());
        }
        if (e.size < self.mini_cutoff) && e.typ != 5 {
            return read_mini_chain(
                e.start,
                &self.minifat,
                &self.mini_stream,
                self.mini_sector_size,
                size,
            );
        }
        let mut raw = read_chain(e.start, &self.fat, &self.data, self.sector_size)?;
        raw.truncate(size);
        Ok(raw)
    }

    pub(crate) fn stream(&self, names: &[&str]) -> Result<Vec<u8>, String> {
        for name in names {
            for e in &self.entries {
                if e.typ != 2 || !e.name.eq_ignore_ascii_case(name) {
                    continue;
                }
                let size = e.size as usize;
                if size == 0 {
                    return Ok(Vec::new());
                }
                if (e.size < self.mini_cutoff) && e.typ != 5 {
                    return read_mini_chain(
                        e.start,
                        &self.minifat,
                        &self.mini_stream,
                        self.mini_sector_size,
                        size,
                    );
                }
                let mut raw = read_chain(e.start, &self.fat, &self.data, self.sector_size)?;
                raw.truncate(size);
                return Ok(raw);
            }
        }
        Err(format!("CFB: stream not found: {}", names.join("/")))
    }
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
    let cfb = Cfb::open(data)?;
    let wb = cfb.stream(&["Workbook", "Book"])?;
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
