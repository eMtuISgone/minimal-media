use super::*;
use std::io::Cursor;
use std::time::SystemTime;

// Little-endian IFD with orientation, author and a nested EXIF directory
// containing a camera serial number and ISO. Include unreferenced old text.
fn sample() -> Vec<u8> {
    let mut data = b"II*\0\x08\0\0\0\x03\0".to_vec();
    data.extend_from_slice(b"\x12\x01\x03\0\x01\0\0\0\x06\0\0\0");
    data.extend_from_slice(b"\x3b\x01\x02\0\x06\0\0\0\x50\0\0\0");
    data.extend_from_slice(b"\x69\x87\x04\0\x01\0\0\0\x32\0\0\0");
    data.extend_from_slice(&[0; 4]);
    data.extend_from_slice(b"\x02\0\x27\x88\x03\0\x01\0\0\0\xc8\0\0\0");
    data.extend_from_slice(b"\x31\xa4\x02\0\x06\0\0\0\x56\0\0\0");
    data.extend_from_slice(&[0; 4]);
    data.extend_from_slice(b"Alice\0SN123\0stale");
    data
}

fn jpeg() -> Vec<u8> {
    let tiff = sample();
    let mut bytes = vec![0xff, 0xd8, 0xff, 0xe1];
    bytes.extend_from_slice(&((tiff.len() + 8) as u16).to_be_bytes());
    bytes.extend_from_slice(b"Exif\0\0");
    bytes.extend_from_slice(&tiff);
    bytes.extend_from_slice(b"\xff\xda\0\x02abc\xff\0\xff\xd0def\xff\xd9");
    bytes
}

#[test]
fn wipes_private_payloads_and_preserves_orientation_and_iso() {
    let mut bytes = sample();
    let removed = tiff::clean(&mut bytes).unwrap();
    assert_eq!(removed.len(), 2);
    assert_eq!(bytes[18], 6);
    assert_eq!(bytes[60], 200);
    assert!(bytes[80..].iter().all(|b| *b == 0));
    assert!(tiff::clean(&mut bytes).unwrap().is_empty());
}

#[test]
fn big_endian_gps_and_embedded_preview_are_not_copied() {
    let mut bytes=b"MM\0*\0\0\0\x08\0\x02\x01\x12\0\x03\0\0\0\x01\0\x08\0\0\x88\x25\0\x04\0\0\0\x01\0\0\0\x26\0\0\0\x2c\0\0\0\0\0\0\0\0\0\0\0\0old preview".to_vec();
    let removed = tiff::clean(&mut bytes).unwrap();
    assert!(removed.iter().any(|s| s.contains("GPS")));
    assert_eq!(bytes[19], 8);
    assert!(bytes[22..].iter().all(|b| *b == 0));
}

#[test]
fn rejects_bad_offsets_duplicates_and_truncation() {
    let mut aliased = sample();
    aliased[10..12].copy_from_slice(&0x010fu16.to_le_bytes());
    aliased[12..22].copy_from_slice(&sample()[24..34]);
    assert!(tiff::clean(&mut aliased).is_err());
    for offset in [8u32, 10, u32::MAX] {
        let mut bytes = sample();
        bytes[42..46].copy_from_slice(&offset.to_le_bytes());
        assert!(tiff::clean(&mut bytes).is_err());
    }
    let bytes = jpeg();
    for n in 0..bytes.len() {
        assert!(container::locate(&mut Cursor::new(&bytes[..n])).is_err());
    }
    let mut double = bytes[..bytes.len() - 2].to_vec();
    double.extend_from_slice(&bytes[2..]);
    assert!(container::locate(&mut Cursor::new(double)).is_err());
}

#[test]
fn validates_png_crc_and_webp_padding() {
    let tiff = sample();
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(&(tiff.len() as u32).to_be_bytes());
    png.extend_from_slice(b"eXIf");
    png.extend_from_slice(&tiff);
    png.extend_from_slice(&container::crc(&tiff));
    png.extend_from_slice(b"\0\0\0\0IEND\xaeB\x60\x82");
    assert_eq!(
        container::locate(&mut Cursor::new(&png))
            .unwrap()
            .unwrap()
            .bytes,
        tiff
    );
    png[17] ^= 1;
    assert!(container::locate(&mut Cursor::new(&png)).is_err());

    let mut webp = b"RIFF\0\0\0\0WEBPEXIF".to_vec();
    webp.extend_from_slice(&(tiff.len() as u32).to_le_bytes());
    webp.extend_from_slice(&tiff);
    if !webp.len().is_multiple_of(2) {
        webp.push(0);
    }
    let len = (webp.len() - 8) as u32;
    webp[4..8].copy_from_slice(&len.to_le_bytes());
    assert_eq!(
        container::locate(&mut Cursor::new(webp))
            .unwrap()
            .unwrap()
            .bytes,
        tiff
    );
}

#[test]
fn review_and_save_never_overwrite_and_reject_changes() {
    let folder = std::env::temp_dir().join(format!(
        "mm-exif-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&folder).unwrap();
    let source = folder.join("photo.JPG");
    fs::write(&source, b"previous image").unwrap();
    let old = FileVersion::read(&source).unwrap();
    fs::write(&source, jpeg()).unwrap();
    assert!(inspect(&source, old).is_err());
    let version = FileVersion::read(&source).unwrap();
    let plan = inspect(&source, version).unwrap().unwrap();
    let first = plan.destination.clone();
    assert!(!first.exists());
    fs::write(&first, b"another file").unwrap();
    assert!(plan.save().is_err());
    assert_eq!(fs::read(&first).unwrap(), b"another file");
    let second = inspect(&source, version).unwrap().unwrap().save().unwrap();
    assert_ne!(second, first);
    assert!(inspect(&second, FileVersion::read(&second).unwrap())
        .unwrap()
        .is_none());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&second).unwrap().permissions().mode() & 0o077,
            0
        );
    }
    assert_eq!(fs::read(&source).unwrap(), jpeg());
    let plan = inspect(&source, version).unwrap().unwrap();
    fs::write(&source, b"changed").unwrap();
    assert!(plan.save().is_err());
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 3);
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn reserves_discarded_directories_and_thumbnail_data() {
    for sub in [false, true] {
        let mut data = vec![0; 96];
        data[..8].copy_from_slice(b"II*\0\x08\0\0\0");
        data[8] = if sub { 2 } else { 1 };
        let entry = |data: &mut [u8], at: usize, tag: u16, kind: u16, count: u32, value: u32| {
            data[at..at + 2].copy_from_slice(&tag.to_le_bytes());
            data[at + 2..at + 4].copy_from_slice(&kind.to_le_bytes());
            data[at + 4..at + 8].copy_from_slice(&count.to_le_bytes());
            data[at + 8..at + 12].copy_from_slice(&value.to_le_bytes());
        };
        if sub {
            entry(&mut data, 22, 0x14a, 13, 1, 40);
        } else {
            data[22] = 40;
        }
        data[40] = 2;
        entry(&mut data, 42, 0x201, 4, 1, 80);
        entry(&mut data, 54, 0x202, 4, 1, 8);
        data[80..88].fill(42);
        for alias in [40, 80] {
            entry(&mut data, 10, 0x10f, 129, 6, alias);
            assert!(tiff::clean(&mut data.clone()).is_err());
        }
        entry(&mut data, 10, 0x10f, 129, 6, 90);
        data[90..].copy_from_slice(b"Model\0");
        tiff::clean(&mut data).unwrap();
        assert_eq!(&data[90..], b"Model\0");
        assert!(data[40..90].iter().all(|v| *v == 0));
    }
}

#[test]
fn warns_on_comments_or_appended_jpeg_payloads() {
    for (comment, tail) in [(false, false), (false, true), (true, false)] {
        let mut bytes = jpeg();
        if comment {
            bytes.splice(2..2, [255, 254, 0, 3, 65]);
        }
        if tail {
            bytes.extend_from_slice(b"extra");
        }
        let block = container::locate(&mut Cursor::new(bytes)).unwrap().unwrap();
        assert_eq!(block.jpeg_extras, comment || tail);
    }
}
