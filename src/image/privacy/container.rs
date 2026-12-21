//! Locate EXIF without loading the compressed image or allocating pixel buffers.
use std::io::{self, BufRead, Read, Seek, SeekFrom};

const LIMIT: usize = 2 * 1024 * 1024;
pub(super) struct Block {
    pub offset: u64,
    pub bytes: Vec<u8>,
    pub png: bool,
    pub jpeg_extras: bool,
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Invalid or unsupported image structure",
    )
}

fn read<const N: usize>(r: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    r.read_exact(&mut bytes)?;
    Ok(bytes)
}

pub(super) fn crc(data: &[u8]) -> [u8; 4] {
    let mut crc = !0u32;
    for byte in b"eXIf".iter().chain(data) {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb88320 & (0u32.wrapping_sub(crc & 1)));
        }
    }
    (!crc).to_be_bytes()
}

fn capture(
    r: &mut (impl Read + Seek),
    found: &mut Option<Block>,
    len: usize,
    png: bool,
) -> io::Result<()> {
    if found.is_some() || len > LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Multiple or oversized EXIF blocks",
        ));
    }
    let offset = r.stream_position()?;
    let mut bytes = vec![0; len];
    r.read_exact(&mut bytes)?;
    if png && read::<4>(r)? != crc(&bytes) {
        return Err(invalid());
    }
    *found = Some(Block {
        offset,
        bytes,
        png,
        jpeg_extras: false,
    });
    Ok(())
}

// Entropy-coded scans may contain stuffed FF bytes and restart markers.
// Continue through all scans so a second EXIF segment cannot go unnoticed.
fn jpeg(r: &mut (impl BufRead + Seek)) -> io::Result<Option<Block>> {
    let mut found: Option<Block> = None;
    let mut scan = false;
    let mut comment = false;
    loop {
        if scan {
            loop {
                let data = r.fill_buf()?;
                if data.is_empty() {
                    return Err(invalid());
                }
                let pos = data.iter().position(|&b| b == 0xff);
                let n = pos.unwrap_or(data.len());
                r.consume(n);
                if pos.is_some() {
                    break;
                }
            }
        }
        if read::<1>(r)? != [0xff] {
            return Err(invalid());
        }
        let mut marker = read::<1>(r)?[0];
        while marker == 0xff {
            marker = read::<1>(r)?[0];
        }
        match marker {
            0xd9 => {
                if let Some(block) = &mut found {
                    block.jpeg_extras = comment || !r.fill_buf()?.is_empty();
                }
                return Ok(found);
            }
            0x00 | 0xd0..=0xd7 if scan => continue,
            0x01 => continue,
            0x00 | 0xd0..=0xd8 => return Err(invalid()),
            _ => {}
        }
        comment |= marker == 0xfe;
        scan = marker == 0xda;
        let len = u16::from_be_bytes(read(r)?)
            .checked_sub(2)
            .ok_or_else(invalid)?;
        let end = r.stream_position()? + u64::from(len);
        if marker == 0xe1 && len >= 6 && &read::<6>(r)? == b"Exif\0\0" {
            capture(r, &mut found, usize::from(len) - 6, false)?;
        }
        r.seek(SeekFrom::Start(end))?;
    }
}

pub(super) fn locate(r: &mut (impl BufRead + Seek)) -> io::Result<Option<Block>> {
    let header = read::<8>(r)?;
    if header.starts_with(&[0xff, 0xd8]) {
        r.seek(SeekFrom::Start(2))?;
        return jpeg(r);
    }
    let png = &header == b"\x89PNG\r\n\x1a\n";
    let end = r.seek(SeekFrom::End(0))?;
    r.seek(SeekFrom::Start(8))?;
    if !png
        && (&header[..4] != b"RIFF"
            || &read::<4>(r)? != b"WEBP"
            || u64::from(u32::from_le_bytes([
                header[4], header[5], header[6], header[7],
            ])) + 8
                != end)
    {
        return Err(invalid());
    }
    let mut found = None;
    while r.stream_position()? < end {
        let first = read::<4>(r)?;
        let second = read::<4>(r)?;
        let (kind, len) = if png {
            (second, u32::from_be_bytes(first))
        } else {
            (first, u32::from_le_bytes(second))
        };
        let next = r.stream_position()? + u64::from(len) + if png { 4 } else { u64::from(len % 2) };
        if next > end {
            return Err(invalid());
        }
        if (png && &kind == b"eXIf") || (!png && &kind == b"EXIF") {
            capture(r, &mut found, len as usize, png)?;
        }
        r.seek(SeekFrom::Start(next))?;
        if png && &kind == b"IEND" && len == 0 {
            return Ok(found);
        }
    }
    if png {
        Err(invalid())
    } else {
        Ok(found)
    }
}
