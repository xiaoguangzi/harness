//! Validation applied before an Office zip package is opened or written back.
use anyhow::{Context, Result, bail, ensure};
use std::collections::HashSet;
use std::io::Cursor;

pub const MAX_ENTRIES: usize = 4096;
pub const MAX_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_TOTAL_BYTES: u64 = 128 * 1024 * 1024;
pub const MAX_RATIO: u64 = 200;

#[derive(Clone, Copy, Debug)]
pub struct ZipLimits {
    pub max_entries: usize,
    pub max_entry_bytes: u64,
    pub max_total_bytes: u64,
    pub max_ratio: u64,
    pub ratio_min_bytes: u64,
}

pub const DEFAULT_LIMITS: ZipLimits = ZipLimits {
    max_entries: MAX_ENTRIES,
    max_entry_bytes: MAX_ENTRY_BYTES,
    max_total_bytes: MAX_TOTAL_BYTES,
    max_ratio: MAX_RATIO,
    ratio_min_bytes: 1024 * 1024,
};

pub fn validate_zip(bytes: &[u8]) -> Result<()> {
    validate_zip_with_limits(bytes, DEFAULT_LIMITS)
}

pub fn validate_zip_with_limits(bytes: &[u8], limits: ZipLimits) -> Result<()> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).context("无效的 Office 压缩包")?;
    ensure!(archive.len() <= limits.max_entries, "压缩包条目过多");
    let mut names = HashSet::new();
    let mut total: u64 = 0;
    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        let name = entry.name().to_owned();
        validate_name(&name)?;
        ensure!(names.insert(name.clone()), "压缩包包含重复条目: {name}");
        let size = entry.size();
        let compressed = entry.compressed_size();
        ensure!(size <= limits.max_entry_bytes, "压缩包条目过大");
        total = total.saturating_add(size);
        ensure!(total <= limits.max_total_bytes, "压缩包解压后过大");
        if size > limits.ratio_min_bytes {
            if compressed == 0 {
                bail!("压缩比异常");
            }
            ensure!(size / compressed <= limits.max_ratio, "压缩比异常");
        }
    }
    Ok(())
}

fn validate_name(name: &str) -> Result<()> {
    ensure!(!name.is_empty(), "压缩包包含空条目名");
    ensure!(!name.contains('\0'), "压缩包条目名无效");
    ensure!(!name.starts_with('/'), "压缩包条目使用绝对路径");
    ensure!(!name.contains('\\'), "压缩包条目名无效");
    ensure!(
        !name.chars().any(|c| c.is_control()),
        "压缩包条目名包含控制字符"
    );
    for part in name.split('/') {
        ensure!(part != ".." && part != ".", "压缩包条目路径越界: {name}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::CompressionMethod;
    use zip::write::SimpleFileOptions;

    fn package(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, body) in entries {
            writer
                .start_file(*name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(body).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn deflated(name: &str, body: &[u8]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer
            .start_file(
                name,
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated),
            )
            .unwrap();
        writer.write_all(body).unwrap();
        writer.finish().unwrap().into_inner()
    }

    fn limits() -> ZipLimits {
        ZipLimits {
            max_entries: 4,
            max_entry_bytes: 2048,
            max_total_bytes: 4096,
            max_ratio: 20,
            ratio_min_bytes: 0,
        }
    }

    #[test]
    fn accepts_normal_package_and_rejects_non_zip() {
        let bytes = package(&[
            ("word/document.xml", b"<w:document/>"),
            ("word/styles.xml", b"styles"),
        ]);
        validate_zip(&bytes).unwrap();
        validate_zip_with_limits(&bytes, limits()).unwrap();
        assert!(validate_zip(b"not a zip").is_err());
    }

    #[test]
    fn rejects_unsafe_names_and_duplicates() {
        for name in ["../evil", "/abs", "a/../b", "a\\b", "bad\0name"] {
            let bytes = package(&[(name, b"x")]);
            assert!(
                validate_zip_with_limits(&bytes, limits()).is_err(),
                "name {name:?}"
            );
        }
        assert!(validate_zip_with_limits(&raw_duplicate_zip("a.xml"), limits()).is_err());
    }

    // ZipWriter refuses duplicate names, so build a tiny stored archive with
    // two identical central-directory entries by hand.
    fn raw_duplicate_zip(name: &str) -> Vec<u8> {
        let mut out = Vec::new();
        let mut offsets = Vec::new();
        for _ in 0..2 {
            offsets.push(out.len() as u32);
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
        }
        let central_start = out.len() as u32;
        for offset in &offsets {
            out.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            out.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&offset.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
        }
        let central_size = out.len() as u32 - central_start;
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&central_size.to_le_bytes());
        out.extend_from_slice(&central_start.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn rejects_entry_count_size_total_and_ratio_limits() {
        let many: Vec<(String, Vec<u8>)> = (0..5)
            .map(|i| (format!("f{i}.xml"), b"x".to_vec()))
            .collect();
        let refs: Vec<(&str, &[u8])> = many
            .iter()
            .map(|(n, b)| (n.as_str(), b.as_slice()))
            .collect();
        assert!(validate_zip_with_limits(&package(&refs), limits()).is_err());

        let big = vec![b'x'; 3000];
        assert!(validate_zip_with_limits(&package(&[("big.xml", &big)]), limits()).is_err());

        let medium = vec![b'x'; 1500];
        let mut total_limits = limits();
        total_limits.max_entries = 8;
        assert!(
            validate_zip_with_limits(
                &package(&[
                    ("a.xml", &medium),
                    ("b.xml", &medium),
                    ("c.xml", &medium),
                    ("d.xml", &medium)
                ]),
                total_limits
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_compression_ratio_bombs() {
        let zeros = vec![0u8; 8192];
        let mut ratio = limits();
        ratio.max_entry_bytes = 100_000;
        ratio.max_total_bytes = 100_000;
        ratio.max_ratio = 2;
        ratio.ratio_min_bytes = 1024;
        assert!(validate_zip_with_limits(&deflated("zeros.xml", &zeros), ratio).is_err());
    }
}
