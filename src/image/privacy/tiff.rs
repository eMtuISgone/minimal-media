//! Rebuild the directory tables into a zeroed buffer of identical size.
//! Offsets stay stable. Removed values, thumbnail pixels and padding are
//! never copied, even when a reader ignores directory boundaries.
use std::collections::BTreeSet;

type Result<T> = std::result::Result<T, &'static str>;
const INVALID: &str = "Malformed or overlapping EXIF fields. No copy created.";

fn sensitive(tag: u16) -> Option<&'static str> {
    Some(match tag {
        0x8825 => "GPS location and GPS time",
        0x0132 | 0x9003 | 0x9004 | 0x9010..=0x9012 | 0x9290..=0x9292 | 0x882a => {
            "Dates, times and time zones"
        }
        0x013b | 0x9c9d => "Author name",
        0x8298 => "Copyright text",
        0xa430 => "Camera owner",
        0xa431 | 0xc62f => "Camera serial number",
        0xa435 => "Lens serial number",
        0xa420 => "Unique image identifier",
        0x010d | 0x010e | 0x011d | 0x013c | 0x9286 | 0x9c9b..=0x9c9f | 0xa004 => {
            "Descriptions, comments or file names"
        }
        0x927c => "Manufacturer notes",
        0x0131 => "Software history",
        0xa40b => "Device settings",
        0x014a | 0x0201 | 0x0202 | 0x0111 | 0x0117 => "Embedded previews",
        0x02bc | 0x83bb | 0x8649 => "Embedded text or editing records inside EXIF",
        _ => return None,
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Directory {
    Main,
    Exif,
    Interop,
    Discard,
}

struct Builder<'a> {
    src: &'a [u8],
    dst: Vec<u8>,
    used: Vec<bool>,
    little: bool,
    removed: BTreeSet<&'static str>,
}

impl Builder<'_> {
    fn short(&self, pos: usize) -> Result<u16> {
        let b = self.src.get(pos..pos + 2).ok_or(INVALID)?;
        Ok(if self.little {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        })
    }

    fn long(&self, pos: usize) -> Result<usize> {
        let b = self.src.get(pos..pos + 4).ok_or(INVALID)?;
        let bytes = [b[0], b[1], b[2], b[3]];
        let value = if self.little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        };
        usize::try_from(value).map_err(|_| INVALID)
    }

    fn reserve(&mut self, offset: usize, len: usize) -> Result<()> {
        let range = self
            .used
            .get_mut(offset..offset.checked_add(len).ok_or(INVALID)?)
            .ok_or(INVALID)?;
        if range.contains(&true) {
            return Err(INVALID);
        }
        range.fill(true);
        Ok(())
    }

    // Read SHORT/LONG offset and byte-count arrays, including inline values.
    fn numbers(&self, entry: usize) -> Result<Vec<usize>> {
        let width = match self.short(entry + 2)? {
            3 => 2,
            4 | 13 => 4,
            _ => return Err(INVALID),
        };
        let count = self.long(entry + 4)?;
        let start = if count * width <= 4 {
            entry + 8
        } else {
            self.long(entry + 8)?
        };
        // The entry's complete value range has already been reserved.
        (0..count)
            .map(|n| {
                let pos = start + n * width;
                if width == 2 {
                    self.short(pos).map(usize::from)
                } else {
                    self.long(pos)
                }
            })
            .collect()
    }

    fn directory(&mut self, at: usize, depth: Directory, level: u8) -> Result<()> {
        if level > 12 || at >= self.src.len() {
            return Err(INVALID);
        }
        let count = usize::from(self.short(at)?);
        let end = at + 2 + count * 12;
        self.reserve(at, 6 + count * 12)?;
        let next = self.long(end)?;
        if next != 0 {
            self.directory(next, Directory::Discard, level + 1)?;
            self.removed
                .insert("Embedded preview or additional image directory");
        }
        let mut previews = [(None, None); 2];
        let mut kept = 0u16;
        let mut seen = BTreeSet::new();
        for i in (at + 2..end).step_by(12) {
            let tag = self.short(i)?;
            if !seen.insert(tag) {
                return Err(INVALID);
            }
            let kind = self.short(i + 2)?;
            let count = self.long(i + 4)?;
            let unit = match kind {
                1 | 2 | 6 | 7 | 129 => 1,
                3 | 8 => 2,
                4 | 9 | 11 | 13 => 4,
                5 | 10 | 12 => 8,
                _ => return Err(INVALID),
            };
            let len = count.checked_mul(unit).ok_or(INVALID)?;
            // Reject aliases between removed data and retained values.
            if len > 4 {
                self.reserve(self.long(i + 8)?, len)?;
            }
            match tag {
                0x0201 => previews[0].0 = Some(i),
                0x0202 => previews[0].1 = Some(i),
                0x0111 => previews[1].0 = Some(i),
                0x0117 => previews[1].1 = Some(i),
                _ => {}
            }
            // Removed directories still own their referenced bytes. Walk them
            // without copying anything so a retained field cannot alias them.
            if tag == 0x8825
                || tag == 0x014a
                || (depth == Directory::Discard && matches!(tag, 0x8769 | 0xa005))
                || (kind == 13 && !matches!(tag, 0x8769 | 0xa005))
            {
                if !matches!(kind, 4 | 13) || count == 0 || (tag == 0x8825 && count != 1) {
                    return Err(INVALID);
                }
                for child in self.numbers(i)? {
                    self.directory(child, Directory::Discard, level + 1)?;
                }
                self.removed
                    .insert(sensitive(tag).unwrap_or("Additional image directory"));
                continue;
            }
            if depth == Directory::Discard {
                continue;
            }
            if let Some(reason) = sensitive(tag) {
                self.removed.insert(reason);
                continue;
            }
            if matches!(tag, 0x8769 | 0xa005) {
                if !matches!(
                    (tag, depth),
                    (0x8769, Directory::Main) | (0xa005, Directory::Exif)
                ) || !matches!(kind, 4 | 13)
                    || count != 1
                {
                    return Err(INVALID);
                }
                let child = if tag == 0x8769 {
                    Directory::Exif
                } else {
                    Directory::Interop
                };
                self.directory(self.long(i + 8)?, child, level + 1)?;
            }
            let out = at + 2 + usize::from(kept) * 12;
            let size = 8 + len.min(4);
            self.dst[out..out + size].copy_from_slice(&self.src[i..i + size]);
            if len > 4 {
                let pos = self.long(i + 8)?;
                self.dst[pos..pos + len].copy_from_slice(&self.src[pos..pos + len]);
            }
            kept += 1;
        }
        for pair in previews {
            match pair {
                (None, None) => {}
                (Some(offsets), Some(sizes)) => {
                    let offsets = self.numbers(offsets)?;
                    let sizes = self.numbers(sizes)?;
                    if offsets.len() != sizes.len() {
                        return Err(INVALID);
                    }
                    for (offset, len) in offsets.into_iter().zip(sizes) {
                        self.reserve(offset, len)?;
                    }
                }
                _ => return Err(INVALID),
            }
        }
        let bytes = if self.little {
            kept.to_le_bytes()
        } else {
            kept.to_be_bytes()
        };
        self.dst[at..at + 2].copy_from_slice(&bytes);
        Ok(())
    }
}

pub(super) fn clean(bytes: &mut [u8]) -> Result<Vec<&'static str>> {
    // Some WebP encoders include the JPEG EXIF prefix.
    let data = if bytes.starts_with(b"Exif\0\0") {
        &mut bytes[6..]
    } else {
        bytes
    };
    let little = match data.get(..4) {
        Some(b"II*\0") => true,
        Some(b"MM\0*") => false,
        _ => return Err(INVALID),
    };
    let mut builder = Builder {
        src: data,
        dst: vec![0; data.len()],
        used: vec![false; data.len()],
        little,
        removed: BTreeSet::new(),
    };
    builder.reserve(0, 8)?;
    builder.dst[..8].copy_from_slice(&data[..8]);
    builder.directory(builder.long(4)?, Directory::Main, 0)?;
    let Builder { dst, removed, .. } = builder;
    data.copy_from_slice(&dst);
    Ok(removed.into_iter().collect())
}
