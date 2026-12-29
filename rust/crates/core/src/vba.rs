use crate::xls_forms::Cfb;

#[derive(Debug, Clone)]
pub struct VbaModuleMeta {
    pub name: String,
    pub stream: String,
    pub offset: u32,
    pub kind: u8, // 0 = standard, 1 = other (class/document/form)
    pub read_only: bool,
    pub private: bool,
}

#[derive(Debug, Clone)]
pub struct VbaProjectMeta {
    pub code_page: u16,
    pub project_name: String,
    pub modules: Vec<VbaModuleMeta>,
}

fn read_u16(b: &[u8], pos: &mut usize) -> Option<u16> {
    if *pos + 2 > b.len() {
        return None;
    }
    let v = u16::from_le_bytes([b[*pos], b[*pos + 1]]);
    *pos += 2;
    Some(v)
}

fn read_u32(b: &[u8], pos: &mut usize) -> Option<u32> {
    if *pos + 4 > b.len() {
        return None;
    }
    let v = u32::from_le_bytes([b[*pos], b[*pos + 1], b[*pos + 2], b[*pos + 3]]);
    *pos += 4;
    Some(v)
}

fn decode(b: &[u8], code_page: u16) -> String {
    match codepage::to_encoding(code_page) {
        Some(enc) => {
            let (s, _, _) = enc.decode(b);
            s.into_owned()
        }
        None => String::from_utf8_lossy(b).into_owned(),
    }
}

fn decode_utf16le(b: &[u8]) -> String {
    let mut units = Vec::with_capacity(b.len() / 2);
    let mut i = 0;
    while i + 1 < b.len() {
        units.push(u16::from_le_bytes([b[i], b[i + 1]]));
        i += 2;
    }
    String::from_utf16_lossy(&units)
}

fn ceil_log2(mut n: usize) -> usize {
    let mut r = 0;
    if n == 0 {
        return 0;
    }
    n -= 1;
    while n > 0 {
        n >>= 1;
        r += 1;
    }
    r
}

fn add_self(out: &mut Vec<u8>, src: usize, count: usize) {
    for i in 0..count {
        let b = out[src + i];
        out.push(b);
    }
}

pub fn decompress(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.is_empty() || data[0] != 0x01 {
        return Err("MS-OVBA: missing 0x01 signature".to_string());
    }
    let mut out = Vec::with_capacity(data.len() * 3);
    let mut pos = 1usize;
    let n = data.len();
    while pos < n {
        if pos + 2 > n {
            return Err("MS-OVBA: truncated chunk header".to_string());
        }
        let header = data[pos] as usize | ((data[pos + 1] as usize) << 8);
        let chunk_size = (header & 0x0FFF) + 1;
        let signature = (header >> 12) & 0x7;
        let compressed = (header >> 15) & 0x1;
        pos += 2;
        if signature != 3 {
            return Err("MS-OVBA: bad chunk signature".to_string());
        }
        let chunk_end = pos + chunk_size;
        if chunk_end > n {
            return Err("MS-OVBA: truncated chunk".to_string());
        }
        let chunk_start = out.len();
        if compressed == 0 {
            if chunk_size != 4096 {
                return Err("MS-OVBA: raw chunk is not 4096 bytes".to_string());
            }
            out.extend_from_slice(&data[pos..pos + 4096]);
            pos += 4096;
        } else {
            while pos < chunk_end {
                let flag = data[pos];
                pos += 1;
                let mut bit = 0usize;
                while bit < 8 {
                    if pos >= chunk_end || pos >= n {
                        break;
                    }
                    if ((flag >> bit) & 1) == 1 {
                        if pos + 2 > n {
                            return Err("MS-OVBA: truncated copy token".to_string());
                        }
                        let token = data[pos] as usize | ((data[pos + 1] as usize) << 8);
                        pos += 2;
                        let difference = std::cmp::max(1, out.len() - chunk_start);
                        let bit_count = std::cmp::max(4, ceil_log2(difference));
                        let length_mask = 0xFFFFusize >> bit_count;
                        let offset_mask = (!length_mask) & 0xFFFF;
                        let length = (token & length_mask) + 3;
                        let offset = ((token & offset_mask) >> (16 - bit_count)) + 1;
                        if offset > out.len() - chunk_start {
                            return Err("MS-OVBA: copy token out of range".to_string());
                        }
                        let copy_src = out.len() - offset;
                        if offset >= length {
                            out.extend_from_within(copy_src..copy_src + length);
                        } else {
                            add_self(&mut out, copy_src, length);
                        }
                        bit += 1;
                    } else {
                        let run_start = pos;
                        while bit < 8 && ((flag >> bit) & 1) == 0 && pos < chunk_end && pos < n {
                            pos += 1;
                            bit += 1;
                        }
                        out.extend_from_slice(&data[run_start..pos]);
                    }
                }
            }
        }
    }
    Ok(out)
}

fn parse_dir(raw: &[u8]) -> Result<VbaProjectMeta, String> {
    let mut meta = VbaProjectMeta {
        code_page: 1252,
        project_name: String::new(),
        modules: Vec::new(),
    };
    let mut cur: Option<VbaModuleMeta> = None;
    let mut pos = 0usize;
    while pos + 2 <= raw.len() {
        let id = read_u16(raw, &mut pos).ok_or("dir: truncated")?;
        if id == 0x0010 {
            break;
        }
        if id == 0x0009 {
            if pos + 10 > raw.len() {
                break;
            }
            pos += 10;
            continue;
        }
        if id == 0x0019 {
            if let Some(m) = cur.take() {
                meta.modules.push(m);
            }
            let size = read_u32(raw, &mut pos).ok_or("dir: truncated")? as usize;
            if pos + size > raw.len() {
                break;
            }
            let name = decode(&raw[pos..pos + size], meta.code_page);
            pos += size;
            cur = Some(VbaModuleMeta {
                name: name.trim_end_matches('\0').to_string(),
                stream: String::new(),
                offset: 0,
                kind: 0,
                read_only: false,
                private: false,
            });
            continue;
        }
        let sz = match read_u32(raw, &mut pos) {
            Some(v) => v as usize,
            None => break,
        };
        if pos + sz > raw.len() {
            break;
        }
        let data_start = pos;
        pos += sz;
        match id {
            0x0003 if sz >= 2 => {
                meta.code_page = u16::from_le_bytes([raw[data_start], raw[data_start + 1]]);
            }
            0x0004 => {
                meta.project_name = decode(&raw[data_start..data_start + sz], meta.code_page)
                    .trim_end_matches('\0')
                    .to_string();
            }
            0x0047 => {
                if let Some(ref mut m) = cur {
                    m.name = decode_utf16le(&raw[data_start..data_start + sz])
                        .trim_end_matches('\0')
                        .to_string();
                }
            }
            0x001A => {
                if let Some(ref mut m) = cur {
                    m.stream = decode(&raw[data_start..data_start + sz], meta.code_page)
                        .trim_end_matches('\0')
                        .to_string();
                }
            }
            0x0032 => {
                if let Some(ref mut m) = cur {
                    m.stream = decode_utf16le(&raw[data_start..data_start + sz])
                        .trim_end_matches('\0')
                        .to_string();
                }
            }
            0x0031 if sz >= 4 => {
                if let Some(ref mut m) = cur {
                    m.offset = u32::from_le_bytes([
                        raw[data_start],
                        raw[data_start + 1],
                        raw[data_start + 2],
                        raw[data_start + 3],
                    ]);
                }
            }
            0x0021 => {
                if let Some(ref mut m) = cur {
                    m.kind = 0;
                }
            }
            0x0022 => {
                if let Some(ref mut m) = cur {
                    m.kind = 1;
                }
            }
            0x0025 => {
                if let Some(ref mut m) = cur {
                    m.read_only = true;
                }
            }
            0x0028 => {
                if let Some(ref mut m) = cur {
                    m.private = true;
                }
            }
            0x002B => {
                if let Some(m) = cur.take() {
                    meta.modules.push(m);
                }
            }
            _ => {}
        }
    }
    if let Some(m) = cur {
        meta.modules.push(m);
    }
    for m in &mut meta.modules {
        if m.stream.is_empty() {
            m.stream = m.name.clone();
        }
    }
    Ok(meta)
}

fn project_from_cfb(cfb: &Cfb) -> Result<VbaProjectMeta, String> {
    let dir_compressed = cfb
        .stream_in_storage("VBA", &["dir"])
        .or_else(|_| cfb.stream(&["dir"]))?;
    let dir_raw = decompress(&dir_compressed)?;
    parse_dir(&dir_raw)
}

fn project_from_zip(data: &[u8]) -> Result<Option<VbaProjectMeta>, String> {
    let bin = match crate::zipread::read_entry(data, "xl/vbaProject.bin")? {
        Some(bin) => bin,
        None => return Ok(None),
    };
    let cfb = Cfb::open(&bin)?;
    Ok(Some(project_from_cfb(&cfb)?))
}

pub fn module_kind_name(kind: u8) -> &'static str {
    if kind == 0 {
        "standard"
    } else {
        "class/document/form"
    }
}

pub fn read_vba_metadata(data: &[u8]) -> Result<Option<VbaProjectMeta>, String> {
    if data.len() >= 4 && data[0] == b'P' && data[1] == b'K' {
        return project_from_zip(data);
    }
    if crate::xls_forms::is_xls_cfb_bytes(data) {
        let cfb = Cfb::open(data)?;
        return match project_from_cfb(&cfb) {
            Ok(p) => Ok(Some(p)),
            Err(e) => {
                if e == "CFB: storage not found: VBA" || e.contains("stream not found") {
                    Ok(None)
                } else {
                    Err(e)
                }
            }
        };
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_project_and_module_metadata() {
        let mut d = Vec::new();
        let mut rec = |id: u16, data: &[u8]| {
            d.extend_from_slice(&id.to_le_bytes());
            d.extend_from_slice(&(data.len() as u32).to_le_bytes());
            d.extend_from_slice(data);
        };
        rec(0x0003, &1252u16.to_le_bytes());
        rec(0x0004, b"Book1");
        rec(0x0019, b"Module1");
        rec(0x001A, b"Module1");
        rec(0x0031, &0x20u32.to_le_bytes());
        rec(0x0021, &[]);
        rec(0x002B, &[]);
        d.extend_from_slice(&0x0010u16.to_le_bytes());
        d.extend_from_slice(&[0, 0, 0, 0]);
        let meta = parse_dir(&d).unwrap();
        assert_eq!(meta.code_page, 1252);
        assert_eq!(meta.project_name, "Book1");
        assert_eq!(meta.modules.len(), 1);
        assert_eq!(meta.modules[0].name, "Module1");
        assert_eq!(meta.modules[0].stream, "Module1");
        assert_eq!(meta.modules[0].offset, 0x20);
        assert_eq!(meta.modules[0].kind, 0);
    }

    #[test]
    fn decompresses_raw_chunk() {
        let mut data = vec![0x01];
        let header = (3u16 << 12) | 0x0FFF;
        data.extend_from_slice(&header.to_le_bytes());
        data.extend_from_slice(&vec![0x55u8; 4096]);
        let out = decompress(&data).unwrap();
        assert_eq!(out.len(), 4096);
        assert_eq!(out[0], 0x55);
    }

    /// stored エントリだけを持つ最小の zip を作る（テスト用）。
    fn stored_zip(name: &str, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let crc = crate::zipread::crc32(payload);
        let name = name.as_bytes();
        let size = payload.len() as u32;
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(payload);
        let cd = out.len() as u32;
        out.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        out.extend_from_slice(&[20, 3, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(name);
        let cd_size = out.len() as u32 - cd;
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0]);
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn zip_without_vba_entry_is_none() {
        let zip = stored_zip("xl/workbook.xml", b"<workbook/>");
        assert!(read_vba_metadata(&zip).unwrap().is_none());
    }

    #[test]
    fn zip_with_broken_vba_entry_reports_error() {
        let zip = stored_zip("xl/vbaProject.bin", b"not a compound file");
        let err = read_vba_metadata(&zip).unwrap_err();
        assert!(err.contains("CFB"), "unexpected error: {}", err);
    }
}
