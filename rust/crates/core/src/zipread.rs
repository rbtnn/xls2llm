//! 最小限の ZIP リーダー。
//!
//! xlsx / xlsm から `xl/vbaProject.bin` を取り出すためだけに使う。
//! 対応するのは単一ディスクのアーカイブで、エントリの圧縮方式は stored (0) と
//! raw DEFLATE (8) のみ。ZIP64 の EOCD / セントラルディレクトリ / エクストラ
//! フィールドも読む。暗号化・分割アーカイブ・データ記述子はセントラル
//! ディレクトリのサイズを使うのでデータ記述子自体は解釈しない。

const EOCD_SIG: u32 = 0x0605_4b50;
const ZIP64_EOCD_SIG: u32 = 0x0606_4b50;
const ZIP64_LOCATOR_SIG: u32 = 0x0706_4b50;
const CENTRAL_SIG: u32 = 0x0201_4b50;
const LOCAL_SIG: u32 = 0x0403_4b50;
const ZIP64_EXTRA_ID: u16 = 0x0001;
const DIGITAL_SIG: u32 = 0x0505_4b50;

/// 1 エントリの展開後サイズの上限（zip ボム対策）。
const MAX_ENTRY_BYTES: u64 = 256 * 1024 * 1024;

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    let s = b.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    let s = b.get(at..at.checked_add(8)?)?;
    let mut v = [0u8; 8];
    v.copy_from_slice(s);
    Some(u64::from_le_bytes(v))
}

const CRC32_TABLE: [u32; 256] = make_crc32_table();

const fn make_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut j = 0;
        while j < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
            j += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

pub(crate) fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc = (crc >> 8) ^ CRC32_TABLE[((crc ^ byte as u32) & 0xFF) as usize];
    }
    !crc
}

struct Directory {
    entries: u64,
    offset: u64,
    size: u64,
}

/// EOCD の 20 バイト前が本物の ZIP64 ロケータなら、その位置を返す。
///
/// 直前のバイトがたまたまロケータのシグネチャと一致するだけのケース
/// （例: 65,535 件のアーカイブのコメント末尾）を誤認しないよう、
/// 参照先の ZIP64 EOCD がロケータより前にありシグネチャも一致することを確かめる。
fn zip64_locator(data: &[u8], eocd: usize) -> Option<usize> {
    let pos = eocd.checked_sub(20)?;
    if u32_at(data, pos) != Some(ZIP64_LOCATOR_SIG) {
        return None;
    }
    let z64 = usize::try_from(u64_at(data, pos + 8)?).ok()?;
    if z64 >= pos || u32_at(data, z64) != Some(ZIP64_EOCD_SIG) {
        return None;
    }
    // ZIP64 EOCD の宣言サイズ（+4、それ以降のバイト数）が最小 44 以上で、
    // 本体がロケータの直前で終わること。
    let size = u64_at(data, z64 + 4)?;
    if size < 44 {
        return None;
    }
    let end = (z64 as u64).checked_add(12)?.checked_add(size)?;
    if end != pos as u64 {
        return None;
    }
    // 単一ディスクのロケータだけを受け付ける。
    if u32_at(data, pos + 16) != Some(1) {
        return None;
    }
    Some(pos)
}

fn read_directory(data: &[u8]) -> Result<Directory, String> {
    // EOCD はコメント付きでも末尾 22 + 65535 バイト以内にある。
    let len = data.len();
    if len < 22 {
        return Err("zip: archive is too small".to_string());
    }
    let min = len.saturating_sub(22 + 0xFFFF);
    let mut eocd = None;
    let mut at = len - 22;
    loop {
        if u32_at(data, at) == Some(EOCD_SIG) {
            let comment = u16_at(data, at + 20).unwrap_or(0) as usize;
            if at + 22 + comment == len {
                eocd = Some(at);
                break;
            }
        }
        if at == min {
            break;
        }
        at -= 1;
    }
    let eocd = eocd.ok_or_else(|| "zip: end of central directory not found".to_string())?;

    // 単一ディスクのアーカイブだけを扱う。
    if u16_at(data, eocd + 4) != Some(0) || u16_at(data, eocd + 6) != Some(0) {
        return Err("zip: multi-disk archives are not supported".to_string());
    }
    // このディスクの件数と総件数が一致しないアーカイブは拒否する。
    if u16_at(data, eocd + 8) != u16_at(data, eocd + 10) {
        return Err("zip: multi-disk archives are not supported".to_string());
    }
    let mut entries = u16_at(data, eocd + 10).unwrap_or(0) as u64;
    let mut cd_size = u32_at(data, eocd + 12).unwrap_or(0) as u64;
    let mut cd_offset = u32_at(data, eocd + 16).unwrap_or(0) as u64;

    // 件数 0xFFFF は「ちょうど 65,535 件の通常アーカイブ」でもあり得るので、
    // ロケータらしい位置に実在の ZIP64 EOCD を指すロケータがある場合だけ
    // ZIP64 として扱う（サイズ・オフセットのセンチネルはロケータ必須）。
    let locator_pos = zip64_locator(data, eocd);
    let need_zip64 = cd_size == 0xFFFF_FFFF
        || cd_offset == 0xFFFF_FFFF
        || (entries == 0xFFFF && locator_pos.is_some());
    if need_zip64 {
        let locator = locator_pos
            .ok_or_else(|| "zip: ZIP64 end of central directory locator not found".to_string())?;
        // locator: +4 がこの ZIP64 EOCD があるディスク番号、+16 が総ディスク数。
        if u32_at(data, locator + 4) != Some(0) || u32_at(data, locator + 16) != Some(1) {
            return Err("zip: multi-disk archives are not supported".to_string());
        }
        let z64 =
            u64_at(data, locator + 8).ok_or_else(|| "zip: truncated ZIP64 locator".to_string())?;
        let z64 = usize::try_from(z64).map_err(|_| "zip: bad ZIP64 offset".to_string())?;
        if u32_at(data, z64) != Some(ZIP64_EOCD_SIG) {
            return Err("zip: bad ZIP64 end of central directory".to_string());
        }
        if u32_at(data, z64 + 16) != Some(0) || u32_at(data, z64 + 20) != Some(0) {
            return Err("zip: multi-disk archives are not supported".to_string());
        }
        if u64_at(data, z64 + 24) != u64_at(data, z64 + 32) {
            return Err("zip: multi-disk archives are not supported".to_string());
        }
        entries = u64_at(data, z64 + 32)
            .ok_or_else(|| "zip: truncated ZIP64 end of central directory".to_string())?;
        cd_size = u64_at(data, z64 + 40)
            .ok_or_else(|| "zip: truncated ZIP64 end of central directory".to_string())?;
        cd_offset = u64_at(data, z64 + 48)
            .ok_or_else(|| "zip: truncated ZIP64 end of central directory".to_string())?;
    }

    let cd_offset = usize::try_from(cd_offset).map_err(|_| "zip: bad offset".to_string())?;
    let cd_size = usize::try_from(cd_size).map_err(|_| "zip: bad size".to_string())?;
    if cd_offset
        .checked_add(cd_size)
        .map(|end| end > len)
        .unwrap_or(true)
    {
        return Err("zip: central directory is out of bounds".to_string());
    }
    Ok(Directory {
        entries,
        offset: cd_offset as u64,
        size: cd_size as u64,
    })
}

struct Entry {
    method: u16,
    crc: u32,
    compressed: u64,
    uncompressed: u64,
    local_offset: u64,
    disk_start: u32,
}

fn read_extra_u64(body: &[u8], pos: &mut usize) -> Result<u64, String> {
    let v = u64_at(body, *pos).ok_or_else(|| "zip: truncated ZIP64 extra".to_string())?;
    *pos += 8;
    Ok(v)
}

fn read_extra_u32(body: &[u8], pos: &mut usize) -> Result<u32, String> {
    let v = u32_at(body, *pos).ok_or_else(|| "zip: truncated ZIP64 extra".to_string())?;
    *pos += 4;
    Ok(v)
}

/// ZIP64 エクストラフィールドの本体を探す。
fn zip64_extra_body(extra: &[u8]) -> Option<&[u8]> {
    let mut at = 0usize;
    while at + 4 <= extra.len() {
        let id = u16_at(extra, at).unwrap_or(0);
        let size = u16_at(extra, at + 2).unwrap_or(0) as usize;
        let body = extra.get(at + 4..at + 4 + size)?;
        if id == ZIP64_EXTRA_ID {
            return Some(body);
        }
        at += 4 + size;
    }
    None
}

fn zip64_extra(extra: &[u8], entry: &mut Entry, need: &mut [bool; 4]) -> Result<(), String> {
    let Some(body) = zip64_extra_body(extra) else {
        if need.iter().any(|&n| n) {
            return Err("zip: ZIP64 extra field not found".to_string());
        }
        return Ok(());
    };
    let mut pos = 0usize;
    if need[0] {
        entry.uncompressed = read_extra_u64(body, &mut pos)?;
    }
    if need[1] {
        entry.compressed = read_extra_u64(body, &mut pos)?;
    }
    if need[2] {
        entry.local_offset = read_extra_u64(body, &mut pos)?;
    }
    if need[3] {
        entry.disk_start = read_extra_u32(body, &mut pos)?;
    }
    Ok(())
}

/// ローカルヘッダの ZIP64 サイズ（0xFFFFFFFF のフィールドだけ解決する）。
fn local_zip64_sizes(
    extra: &[u8],
    need_uncompressed: bool,
    need_compressed: bool,
) -> Result<(Option<u64>, Option<u64>), String> {
    if !need_uncompressed && !need_compressed {
        return Ok((None, None));
    }
    let body =
        zip64_extra_body(extra).ok_or_else(|| "zip: ZIP64 extra field not found".to_string())?;
    let mut pos = 0usize;
    let uncompressed = if need_uncompressed {
        Some(read_extra_u64(body, &mut pos)?)
    } else {
        None
    };
    let compressed = if need_compressed {
        Some(read_extra_u64(body, &mut pos)?)
    } else {
        None
    };
    Ok((uncompressed, compressed))
}

/// アーカイブから `name` のエントリを取り出す。無ければ `Ok(None)`。
pub fn read_entry(data: &[u8], name: &str) -> Result<Option<Vec<u8>>, String> {
    let dir = read_directory(data)?;
    let cd_start = dir.offset as usize;
    let cd_end = cd_start
        .checked_add(dir.size as usize)
        .ok_or_else(|| "zip: bad central directory size".to_string())?;
    // セントラルディレクトリは宣言された cd_size の内側だけを読む。
    let cd = data
        .get(cd_start..cd_end)
        .ok_or_else(|| "zip: central directory is out of bounds".to_string())?;
    let mut at = 0usize;
    // 目的のエントリが見つかっても最後まで走査し、残りのレコードと件数も検証する。
    let mut target: Option<(Entry, u16, usize, usize)> = None;
    for _ in 0..dir.entries {
        if at.checked_add(46).map(|end| end > cd.len()).unwrap_or(true) {
            return Err("zip: truncated central directory entry".to_string());
        }
        if u32_at(cd, at) != Some(CENTRAL_SIG) {
            return Err("zip: bad central directory entry".to_string());
        }
        let flags = u16_at(cd, at + 8).unwrap_or(0);
        let method = u16_at(cd, at + 10).unwrap_or(0);
        let crc = u32_at(cd, at + 16).unwrap_or(0);
        let mut entry = Entry {
            method,
            crc,
            compressed: u32_at(cd, at + 20).unwrap_or(0) as u64,
            uncompressed: u32_at(cd, at + 24).unwrap_or(0) as u64,
            local_offset: u32_at(cd, at + 42).unwrap_or(0) as u64,
            disk_start: u16_at(cd, at + 34).unwrap_or(0) as u32,
        };
        let name_len = u16_at(cd, at + 28).unwrap_or(0) as usize;
        let extra_len = u16_at(cd, at + 30).unwrap_or(0) as usize;
        let comment_len = u16_at(cd, at + 32).unwrap_or(0) as usize;
        let name_at = at + 46;
        let entry_name = cd
            .get(name_at..name_at + name_len)
            .ok_or_else(|| "zip: truncated central directory entry".to_string())?;
        let extra = cd
            .get(name_at + name_len..name_at + name_len + extra_len)
            .ok_or_else(|| "zip: truncated central directory entry".to_string())?;
        // ZIP64 のセンチネル（サイズ・オフセット・開始ディスク）を extra から解決する。
        let mut need = [
            entry.uncompressed == 0xFFFF_FFFF,
            entry.compressed == 0xFFFF_FFFF,
            entry.local_offset == 0xFFFF_FFFF,
            entry.disk_start == 0xFFFF,
        ];
        if need.iter().any(|&n| n) {
            zip64_extra(extra, &mut entry, &mut need)?;
        }
        // エントリの開始ディスクは 0 のみ（単一ディスク）。
        if entry.disk_start != 0 {
            return Err("zip: multi-disk archives are not supported".to_string());
        }
        let next = name_at
            .checked_add(name_len)
            .and_then(|v| v.checked_add(extra_len))
            .and_then(|v| v.checked_add(comment_len))
            .ok_or_else(|| "zip: bad central directory entry".to_string())?;
        // レコード全体（名前・extra・コメント）が cd_size の内側に収まること。
        if next > cd.len() {
            return Err("zip: truncated central directory entry".to_string());
        }

        if target.is_none() && entry_name == name.as_bytes() {
            if flags & 0x1 != 0 {
                return Err("zip: encrypted entries are not supported".to_string());
            }
            target = Some((entry, flags, name_at, name_len));
        }
        at = next;
    }
    // 宣言件数を読み終えた後にセントラルレコードが残っていれば件数不一致。
    if at < cd.len() {
        let rest = &cd[at..];
        if rest.len() >= 4 && u32_at(rest, 0) == Some(CENTRAL_SIG) {
            return Err("zip: central directory entry count mismatch".to_string());
        }
        // ZIP 仕様で許される Digital Signature レコード（0x05054b50）は
        // 形式と宣言長を検証して読み飛ばす（件数には含まれない）。
        if rest.len() >= 6 && u32_at(rest, 0) == Some(DIGITAL_SIG) {
            let sig_len = u16_at(rest, 4).unwrap_or(0) as usize;
            if rest.len() == 6 + sig_len {
                return finish_read(target, cd, data, cd_start);
            }
            return Err("zip: bad digital signature record".to_string());
        }
        if rest.iter().any(|&b| b != 0) {
            return Err("zip: trailing bytes in central directory".to_string());
        }
    }
    finish_read(target, cd, data, cd_start)
}

fn finish_read(
    target: Option<(Entry, u16, usize, usize)>,
    cd: &[u8],
    data: &[u8],
    cd_start: usize,
) -> Result<Option<Vec<u8>>, String> {
    match target {
        Some((entry, flags, name_at, name_len)) => {
            let entry_name = &cd[name_at..name_at + name_len];
            read_local(data, &entry, entry_name, flags, cd_start).map(Some)
        }
        None => Ok(None),
    }
}

fn read_local(
    data: &[u8],
    entry: &Entry,
    expected_name: &[u8],
    central_flags: u16,
    cd_start: usize,
) -> Result<Vec<u8>, String> {
    let at = usize::try_from(entry.local_offset)
        .map_err(|_| "zip: bad local header offset".to_string())?;
    if u32_at(data, at) != Some(LOCAL_SIG) {
        return Err("zip: bad local header".to_string());
    }
    // ローカルヘッダの方式・フラグ（暗号化・データ記述子）・名前が一致するか確認する。
    let local_flags =
        u16_at(data, at + 6).ok_or_else(|| "zip: truncated local header".to_string())?;
    if (local_flags ^ central_flags) & 0x1 != 0
        || (local_flags ^ central_flags) & 0x8 != 0
        || u16_at(data, at + 8) != Some(entry.method)
    {
        return Err("zip: local header disagrees with central directory".to_string());
    }
    let name_len =
        u16_at(data, at + 26).ok_or_else(|| "zip: truncated local header".to_string())? as usize;
    let extra_len =
        u16_at(data, at + 28).ok_or_else(|| "zip: truncated local header".to_string())? as usize;
    let name_at = at
        .checked_add(30)
        .ok_or_else(|| "zip: bad local header".to_string())?;
    let local_name = data
        .get(name_at..name_at + name_len)
        .ok_or_else(|| "zip: truncated local header".to_string())?;
    if local_name != expected_name {
        return Err("zip: local header name disagrees with central directory".to_string());
    }
    let local_extra = data
        .get(name_at + name_len..name_at + name_len + extra_len)
        .ok_or_else(|| "zip: truncated local header".to_string())?;
    // データ記述子を使わない場合は、ローカルの CRC・サイズが中央と一致すること。
    if local_flags & 0x8 == 0 {
        let local_crc = u32_at(data, at + 14).unwrap_or(0);
        let local_compressed_raw = u32_at(data, at + 18).unwrap_or(0) as u64;
        let local_uncompressed_raw = u32_at(data, at + 22).unwrap_or(0) as u64;
        // 0xFFFFFFFF のセンチネルはローカルの ZIP64 extra から実値を解決して照合する。
        let (local_uncompressed, local_compressed) = {
            let (u, c) = local_zip64_sizes(
                local_extra,
                local_uncompressed_raw == 0xFFFF_FFFF,
                local_compressed_raw == 0xFFFF_FFFF,
            )?;
            (
                u.unwrap_or(local_uncompressed_raw),
                c.unwrap_or(local_compressed_raw),
            )
        };
        if local_crc != entry.crc
            || local_compressed != entry.compressed
            || local_uncompressed != entry.uncompressed
        {
            return Err("zip: local header disagrees with central directory".to_string());
        }
    }
    let start = name_at
        .checked_add(name_len)
        .and_then(|v| v.checked_add(extra_len))
        .ok_or_else(|| "zip: bad local header".to_string())?;
    let compressed_len =
        usize::try_from(entry.compressed).map_err(|_| "zip: bad compressed size".to_string())?;
    let data_end = start
        .checked_add(compressed_len)
        .ok_or_else(|| "zip: bad compressed size".to_string())?;
    // エントリのデータはセントラルディレクトリより前に収まること。
    if cd_start > 0 && data_end > cd_start {
        return Err("zip: entry data overlaps the central directory".to_string());
    }
    let raw = data
        .get(start..data_end)
        .ok_or_else(|| "zip: entry data is out of bounds".to_string())?;
    if entry.uncompressed > MAX_ENTRY_BYTES {
        return Err("zip: entry is too large".to_string());
    }
    let out = match entry.method {
        0 => {
            // stored は圧縮サイズと非圧縮サイズが一致していなければコピーしない。
            if entry.compressed != entry.uncompressed {
                return Err("zip: uncompressed size mismatch".to_string());
            }
            raw.to_vec()
        }
        8 => {
            let limit = entry.uncompressed.min(MAX_ENTRY_BYTES) as usize;
            miniz_oxide::inflate::decompress_to_vec_with_limit(raw, limit.max(1))
                .map_err(|_| "zip: deflate error".to_string())?
        }
        method => return Err(format!("zip: unsupported compression method {}", method)),
    };
    if out.len() as u64 != entry.uncompressed {
        return Err("zip: uncompressed size mismatch".to_string());
    }
    if crc32(&out) != entry.crc {
        return Err("zip: CRC mismatch".to_string());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_ZIP: &[u8] = &[
        0x50, 0x4b, 0x03, 0x04, 0x14, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x21, 0x00, 0xbd,
        0x77, 0xc0, 0xfd, 0x16, 0x00, 0x00, 0x00, 0x44, 0x00, 0x00, 0x00, 0x11, 0x00, 0x00, 0x00,
        0x78, 0x6c, 0x2f, 0x76, 0x62, 0x61, 0x50, 0x72, 0x6f, 0x6a, 0x65, 0x63, 0x74, 0x2e, 0x62,
        0x69, 0x6e, 0x2b, 0x4b, 0x4a, 0xd4, 0x2d, 0x28, 0xca, 0xcf, 0x4a, 0x4d, 0x2e, 0xd1, 0x4d,
        0xaa, 0x2c, 0x49, 0x2d, 0x2e, 0x23, 0x5d, 0x00, 0x00, 0x50, 0x4b, 0x03, 0x04, 0x14, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x21, 0x00, 0x82, 0xd5, 0x9b, 0x8a, 0x06, 0x00, 0x00,
        0x00, 0x06, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x64, 0x6f, 0x63, 0x50, 0x72, 0x6f,
        0x70, 0x73, 0x2f, 0x61, 0x70, 0x70, 0x2e, 0x78, 0x6d, 0x6c, 0x3c, 0x61, 0x70, 0x70, 0x2f,
        0x3e, 0x50, 0x4b, 0x01, 0x02, 0x14, 0x03, 0x14, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00,
        0x21, 0x00, 0xbd, 0x77, 0xc0, 0xfd, 0x16, 0x00, 0x00, 0x00, 0x44, 0x00, 0x00, 0x00, 0x11,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0x01, 0x00, 0x00,
        0x00, 0x00, 0x78, 0x6c, 0x2f, 0x76, 0x62, 0x61, 0x50, 0x72, 0x6f, 0x6a, 0x65, 0x63, 0x74,
        0x2e, 0x62, 0x69, 0x6e, 0x50, 0x4b, 0x01, 0x02, 0x14, 0x03, 0x14, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x21, 0x00, 0x82, 0xd5, 0x9b, 0x8a, 0x06, 0x00, 0x00, 0x00, 0x06, 0x00,
        0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80,
        0x01, 0x45, 0x00, 0x00, 0x00, 0x64, 0x6f, 0x63, 0x50, 0x72, 0x6f, 0x70, 0x73, 0x2f, 0x61,
        0x70, 0x70, 0x2e, 0x78, 0x6d, 0x6c, 0x50, 0x4b, 0x05, 0x06, 0x00, 0x00, 0x00, 0x00, 0x02,
        0x00, 0x02, 0x00, 0x7d, 0x00, 0x00, 0x00, 0x79, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];

    const SAMPLE_ZIP_DD: &[u8] = &[
        0x50, 0x4b, 0x03, 0x04, 0x14, 0x00, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x21, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x11, 0x00, 0x00, 0x00,
        0x78, 0x6c, 0x2f, 0x76, 0x62, 0x61, 0x50, 0x72, 0x6f, 0x6a, 0x65, 0x63, 0x74, 0x2e, 0x62,
        0x69, 0x6e, 0x64, 0x61, 0x74, 0x61, 0x2d, 0x64, 0x65, 0x73, 0x63, 0x72, 0x69, 0x70, 0x74,
        0x6f, 0x72, 0x2d, 0x65, 0x6e, 0x74, 0x72, 0x79, 0x50, 0x4b, 0x07, 0x08, 0xae, 0x94, 0x88,
        0xfa, 0x15, 0x00, 0x00, 0x00, 0x15, 0x00, 0x00, 0x00, 0x50, 0x4b, 0x01, 0x02, 0x14, 0x03,
        0x14, 0x00, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x21, 0x00, 0xae, 0x94, 0x88, 0xfa, 0x15,
        0x00, 0x00, 0x00, 0x15, 0x00, 0x00, 0x00, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x78, 0x6c, 0x2f, 0x76, 0x62,
        0x61, 0x50, 0x72, 0x6f, 0x6a, 0x65, 0x63, 0x74, 0x2e, 0x62, 0x69, 0x6e, 0x50, 0x4b, 0x05,
        0x06, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x3f, 0x00, 0x00, 0x00, 0x54, 0x00,
        0x00, 0x00, 0x00, 0x00,
    ];

    const SAMPLE_ZIP64: &[u8] = &[
        0x50, 0x4b, 0x03, 0x04, 0x2d, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x21, 0x00, 0x6d,
        0x36, 0x5f, 0x9b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x11, 0x00, 0x14, 0x00,
        0x78, 0x6c, 0x2f, 0x76, 0x62, 0x61, 0x50, 0x72, 0x6f, 0x6a, 0x65, 0x63, 0x74, 0x2e, 0x62,
        0x69, 0x6e, 0x01, 0x00, 0x10, 0x00, 0x39, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x18,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xab, 0xca, 0x2c, 0x30, 0x33, 0xd1, 0x4d, 0xcd,
        0x2b, 0x29, 0xaa, 0xd4, 0x2d, 0x48, 0xac, 0xcc, 0xc9, 0x4f, 0x4c, 0xa9, 0x22, 0x4a, 0x08,
        0x00, 0x50, 0x4b, 0x01, 0x02, 0x2d, 0x03, 0x2d, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00,
        0x21, 0x00, 0x6d, 0x36, 0x5f, 0x9b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x11,
        0x00, 0x20, 0x00, 0x00, 0x00, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x78, 0x6c, 0x2f, 0x76, 0x62, 0x61, 0x50, 0x72, 0x6f, 0x6a, 0x65, 0x63, 0x74,
        0x2e, 0x62, 0x69, 0x6e, 0x01, 0x00, 0x1c, 0x00, 0x39, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x18, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x50, 0x4b, 0x06, 0x06, 0x2c, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x2d, 0x00, 0x2d, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x5f, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x5b, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x50, 0x4b, 0x06, 0x07, 0x00, 0x00, 0x00, 0x00, 0xba, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x50, 0x4b, 0x05, 0x06, 0x00, 0x00, 0x00, 0x00,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00, 0x00,
    ];

    const SAMPLE_ZIP64_EXT: &[u8] = &[
        0x50, 0x4b, 0x03, 0x04, 0x2d, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x21, 0x00, 0x97,
        0x88, 0xdd, 0xc1, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x11, 0x00, 0x14, 0x00,
        0x78, 0x6c, 0x2f, 0x76, 0x62, 0x61, 0x50, 0x72, 0x6f, 0x6a, 0x65, 0x63, 0x74, 0x2e, 0x62,
        0x69, 0x6e, 0x01, 0x00, 0x10, 0x00, 0x26, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x18,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xab, 0xca, 0x2c, 0x30, 0x33, 0xd1, 0x4d, 0xad,
        0x28, 0x49, 0xcd, 0x4b, 0x49, 0x4d, 0xd1, 0x4d, 0x49, 0x2c, 0x49, 0xac, 0xc2, 0x14, 0x02,
        0x00, 0x50, 0x4b, 0x01, 0x02, 0x2d, 0x03, 0x2d, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00,
        0x21, 0x00, 0x97, 0x88, 0xdd, 0xc1, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x11,
        0x00, 0x20, 0x00, 0x00, 0x00, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x78, 0x6c, 0x2f, 0x76, 0x62, 0x61, 0x50, 0x72, 0x6f, 0x6a, 0x65, 0x63, 0x74,
        0x2e, 0x62, 0x69, 0x6e, 0x01, 0x00, 0x1c, 0x00, 0x26, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x18, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x50, 0x4b, 0x06, 0x06, 0x38, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x2d, 0x00, 0x2d, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x5f, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x5b, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x34, 0x12, 0x06, 0x00, 0x00, 0x00, 0x45, 0x58, 0x54, 0x45, 0x4e, 0x44, 0x50,
        0x4b, 0x06, 0x07, 0x00, 0x00, 0x00, 0x00, 0xba, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x01, 0x00, 0x00, 0x00, 0x50, 0x4b, 0x05, 0x06, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00, 0x00,
    ];

    #[test]
    fn reads_deflated_entry() {
        let got = read_entry(SAMPLE_ZIP, "xl/vbaProject.bin")
            .unwrap()
            .unwrap();
        assert_eq!(got, b"vba-project-bytes".repeat(4));
    }

    #[test]
    fn reads_stored_entry() {
        let got = read_entry(SAMPLE_ZIP, "docProps/app.xml").unwrap().unwrap();
        assert_eq!(got, b"<app/>");
    }

    #[test]
    fn missing_entry_is_none() {
        assert!(read_entry(SAMPLE_ZIP, "xl/missing.bin").unwrap().is_none());
    }

    #[test]
    fn rejects_non_zip() {
        assert!(read_entry(b"not a zip archive at all", "x").is_err());
    }

    #[test]
    fn crc_matches_known_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    fn eocd_offset(zip: &[u8]) -> usize {
        zip.len() - 22
    }

    #[test]
    fn reads_data_descriptor_entry() {
        let got = read_entry(SAMPLE_ZIP_DD, "xl/vbaProject.bin")
            .unwrap()
            .unwrap();
        assert_eq!(got, b"data-descriptor-entry");
    }

    #[test]
    fn reads_zip64_entry() {
        let got = read_entry(SAMPLE_ZIP64, "xl/vbaProject.bin")
            .unwrap()
            .unwrap();
        assert_eq!(got, b"zip64-entry-payload".repeat(3));
    }

    #[test]
    fn reads_zip64_entry_with_extended_eocd_data() {
        // ZIP64 EOCD に拡張データ（固定部 44 + 拡張レコード 12 = 宣言長 56）がある正常なアーカイブ。
        let got = read_entry(SAMPLE_ZIP64_EXT, "xl/vbaProject.bin")
            .unwrap()
            .unwrap();
        assert_eq!(got, b"zip64-extended-data".repeat(2));
    }

    #[test]
    fn accepts_digital_signature_record() {
        // セントラルディレクトリ末尾の Digital Signature レコード（0x05054b50）を許容する。
        let zip = SAMPLE_ZIP.to_vec();
        let eocd = eocd_offset(&zip);
        let mut record = Vec::new();
        record.extend_from_slice(&DIGITAL_SIG.to_le_bytes());
        record.extend_from_slice(&0u16.to_le_bytes());
        let cd_size = u32::from_le_bytes([
            zip[eocd + 12],
            zip[eocd + 13],
            zip[eocd + 14],
            zip[eocd + 15],
        ]);
        let mut out = zip[..eocd].to_vec();
        out.extend_from_slice(&record);
        out.extend_from_slice(&zip[eocd..]);
        let new_eocd = eocd + record.len();
        out[new_eocd + 12..new_eocd + 16]
            .copy_from_slice(&(cd_size + record.len() as u32).to_le_bytes());
        let got = read_entry(&out, "xl/vbaProject.bin").unwrap().unwrap();
        assert_eq!(got, b"vba-project-bytes".repeat(4));
    }

    #[test]
    fn rejects_understated_entry_count() {
        // 2 件のアーカイブで件数だけ 1 に減らす（残りにセントラルレコードが残る）。
        let mut zip = SAMPLE_ZIP.to_vec();
        let eocd = eocd_offset(&zip);
        zip[eocd + 8] = 1;
        zip[eocd + 10] = 1;
        let err = read_entry(&zip, "xl/vbaProject.bin").unwrap_err();
        assert!(err.contains("count"), "unexpected error: {}", err);
    }

    #[test]
    fn rejects_zip64_local_size_without_extra() {
        // ZIP64 フィクスチャのローカル extra を消す（サイズ 0xFFFFFFFF を解決できない）。
        let mut zip = SAMPLE_ZIP64.to_vec();
        let extra_len_at = 28usize;
        zip[extra_len_at] = 0;
        zip[extra_len_at + 1] = 0;
        assert!(read_entry(&zip, "xl/vbaProject.bin").is_err());
    }

    #[test]
    fn rejects_zip64_with_bad_declared_size() {
        let mut zip = SAMPLE_ZIP64.to_vec();
        // ZIP64 EOCD のサイズ（z64+4）を 44 未満にする → ロケータとして認めない。
        let z64 = 0xbausize;
        zip[z64 + 4] = 40;
        assert!(read_entry(&zip, "xl/vbaProject.bin").is_err());
    }

    #[test]
    fn rejects_zip64_locator_position_mismatch() {
        // ZIP64 EOCD とロケータの間に 4 バイト挟む → ロケータの直前で終わらない。
        let zip = SAMPLE_ZIP64.to_vec();
        let locator = zip.len() - 20 - 22; // locator の位置
        let mut out = zip[..locator].to_vec();
        out.extend_from_slice(&[0u8; 4]);
        out.extend_from_slice(&zip[locator..]);
        assert!(read_entry(&out, "xl/vbaProject.bin").is_err());
    }

    #[test]
    fn rejects_entry_count_mismatch() {
        let mut zip = SAMPLE_ZIP.to_vec();
        let eocd = eocd_offset(&zip);
        zip[eocd + 10] = 3; // 総件数だけ 3 に書き換える（ディスク内件数は 2）
        assert!(read_entry(&zip, "xl/vbaProject.bin").is_err());
    }

    #[test]
    fn rejects_truncated_central_directory_after_target() {
        let mut zip = SAMPLE_ZIP.to_vec();
        let eocd = eocd_offset(&zip);
        // cd_size を 1 レコード分（46 + 17）に縮め、2 レコード目を読めなくする。
        zip[eocd + 12..eocd + 16].copy_from_slice(&63u32.to_le_bytes());
        let err = read_entry(&zip, "xl/vbaProject.bin").unwrap_err();
        assert!(err.contains("truncated"), "unexpected error: {}", err);
    }

    #[test]
    fn rejects_data_overlapping_central_directory() {
        let mut zip = SAMPLE_ZIP.to_vec();
        let eocd = eocd_offset(&zip);
        let cd_start = u32::from_le_bytes([
            zip[eocd + 16],
            zip[eocd + 17],
            zip[eocd + 18],
            zip[eocd + 19],
        ]) as usize;
        // 1 レコード目のローカルヘッダ位置を中央ディレクトリ直前へずらす。
        let cd = cd_start;
        zip[cd + 42..cd + 46].copy_from_slice(&((cd_start - 8) as u32).to_le_bytes());
        let err = read_entry(&zip, "xl/vbaProject.bin").unwrap_err();
        assert!(
            err.contains("overlap") || err.contains("local header"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn rejects_multi_disk_archives() {
        let mut zip = SAMPLE_ZIP.to_vec();
        let eocd = eocd_offset(&zip);
        zip[eocd + 4] = 1; // このディスク番号
        assert!(read_entry(&zip, "xl/vbaProject.bin").is_err());
    }

    #[test]
    fn rejects_central_directory_out_of_bounds() {
        let mut zip = SAMPLE_ZIP.to_vec();
        let eocd = eocd_offset(&zip);
        zip[eocd + 16..eocd + 20].copy_from_slice(&0xFFFF_0000u32.to_le_bytes());
        assert!(read_entry(&zip, "xl/vbaProject.bin").is_err());
    }

    #[test]
    fn rejects_local_header_mismatch() {
        let mut zip = SAMPLE_ZIP.to_vec();
        zip[8] = 0; // ローカルヘッダの圧縮方式を deflate → stored に書き換える
        let err = read_entry(&zip, "xl/vbaProject.bin").unwrap_err();
        assert!(err.contains("local header"), "unexpected error: {}", err);
    }

    #[test]
    fn rejects_data_descriptor_flag_mismatch() {
        // 中央ディレクトリはデータ記述子なし、ローカルはあり → 不一致
        let mut zip = SAMPLE_ZIP.to_vec();
        zip[6] |= 0x8;
        let err = read_entry(&zip, "xl/vbaProject.bin").unwrap_err();
        assert!(err.contains("local header"), "unexpected error: {}", err);
    }

    #[test]
    fn rejects_local_crc_mismatch() {
        let mut zip = SAMPLE_ZIP.to_vec();
        zip[14] ^= 0xFF; // ローカルヘッダの CRC-32 を壊す
        let err = read_entry(&zip, "xl/vbaProject.bin").unwrap_err();
        assert!(err.contains("local header"), "unexpected error: {}", err);
    }

    #[test]
    fn rejects_stored_size_mismatch() {
        // 2 つ目のエントリ（stored の docProps/app.xml）のセントラル側の非圧縮サイズを壊す。
        let mut zip = SAMPLE_ZIP.to_vec();
        let cd_sig = 0x0201_4b50u32.to_le_bytes();
        let name = b"docProps/app.xml";
        let mut at = 0usize;
        let mut cd = None;
        while let Some(rel) = zip[at..].windows(4).position(|w| w == cd_sig) {
            let p = at + rel;
            let name_len = u16::from_le_bytes([zip[p + 28], zip[p + 29]]) as usize;
            let name_at = p + 46;
            if zip.get(name_at..name_at + name_len) == Some(name) {
                cd = Some(p);
                break;
            }
            at = p + 4;
        }
        let cd = cd.expect("central entry");
        let size = u32::from_le_bytes([zip[cd + 24], zip[cd + 25], zip[cd + 26], zip[cd + 27]]);
        zip[cd + 24..cd + 28].copy_from_slice(&(size + 1).to_le_bytes());
        let err = read_entry(&zip, "docProps/app.xml").unwrap_err();
        assert!(
            err.contains("size") || err.contains("local header"),
            "unexpected error: {}",
            err
        );
    }
}
