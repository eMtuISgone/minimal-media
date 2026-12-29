//! Lossless, on-demand EXIF cleanup. Never replace the source or another file.
mod container;
mod tiff;

use crate::atomic_output::{commit, temporary_path, TempFileGuard};
use crate::library::FileVersion;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub(crate) fn supported(path: &Path) -> bool {
    path.extension().and_then(|s| s.to_str()).is_some_and(|s| {
        ["jpg", "jpeg", "png", "webp"]
            .iter()
            .any(|ext| s.eq_ignore_ascii_case(ext))
    })
}

pub(crate) struct Review {
    pub destination: PathBuf,
    pub removed: Vec<&'static str>,
    input: File,
    stamp: FileVersion,
    length: u64,
    block: container::Block,
}

fn stamp(file: &File) -> io::Result<FileVersion> {
    FileVersion::from_metadata(&file.metadata()?).map_err(io::Error::other)
}

pub(crate) fn destination(path: &Path) -> Result<PathBuf, String> {
    let stem = path.file_stem().ok_or("Missing file name")?;
    let ext = path.extension().ok_or("Missing extension")?;
    for i in 1..=1000 {
        let suffix = if i == 1 {
            "_private".to_owned()
        } else {
            format!("_private_{i}")
        };
        let name = crate::atomic_output::copy_name(stem, &suffix, Some(ext));
        let candidate = path.with_file_name(name);
        match fs::symlink_metadata(&candidate) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(candidate),
            Err(e) => return Err(e.to_string()),
            Ok(_) => {}
        }
    }
    Err("No available copy name in this folder.".into())
}

pub(crate) fn inspect(path: &Path, expected: FileVersion) -> Result<Option<Review>, String> {
    if !supported(path) {
        return Err("Only JPEG, PNG and WebP are supported.".into());
    }
    let mut input = File::open(path).map_err(|e| e.to_string())?;
    let meta = input.metadata().map_err(|e| e.to_string())?;
    let stamp = FileVersion::from_metadata(&meta)?;
    if stamp != expected {
        return Err("The original changed on disk. Reopen it before cleaning EXIF.".into());
    }
    let Some(mut block) =
        container::locate(&mut BufReader::new(&mut input)).map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    let removed = tiff::clean(&mut block.bytes)?;
    if removed.is_empty() {
        return Ok(None);
    }
    Ok(Some(Review {
        input,
        stamp,
        length: meta.len(),
        block,
        removed,
        destination: destination(path)?,
    }))
}

impl Review {
    pub(crate) fn keeps_jpeg_extras(&self) -> bool {
        self.block.jpeg_extras
    }

    pub fn save(mut self) -> Result<PathBuf, String> {
        let temp = temporary_path(&self.destination)?;
        let (mut guard, output) = TempFileGuard::reserve_open(&temp)?;
        self.write_copy(output).map_err(|e| e.to_string())?;
        commit(&temp, &self.destination, false)?;
        guard.disarm();
        Ok(self.destination)
    }

    fn write_copy(&mut self, mut output: File) -> io::Result<()> {
        let changed =
            || io::Error::new(io::ErrorKind::InvalidData, "File changed. Review it again.");
        if stamp(&self.input)? != self.stamp {
            return Err(changed());
        }
        let block = &self.block;
        self.input.rewind()?;
        if io::copy(&mut (&mut self.input).take(block.offset), &mut output)? != block.offset {
            return Err(changed());
        }
        output.write_all(&block.bytes)?;
        if block.png {
            output.write_all(&container::crc(&block.bytes))?;
        }
        self.input
            .seek(SeekFrom::Start(output.stream_position()?))?;
        io::copy(&mut self.input, &mut output)?;
        if output.stream_position()? != self.length || stamp(&self.input)? != self.stamp {
            return Err(changed());
        }
        output.rewind()?;
        let check = container::locate(&mut BufReader::new(output))?.ok_or_else(changed)?;
        if check.offset != block.offset || check.bytes != block.bytes {
            return Err(changed());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
