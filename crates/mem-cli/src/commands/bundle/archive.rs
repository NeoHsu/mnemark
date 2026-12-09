use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Cursor;
use std::path::{Component, Path};

use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use mem_core::artifact::validate_artifact_path;
use serde_json::Value;
use tar::{Archive, Builder, Header};

use super::*;

pub(super) fn unpack_bundle(file: &Path, temp: &Path) -> Result<Vec<String>> {
    fs::create_dir_all(temp)?;
    let file = File::open(file).with_context(|| format!("open {}", file.display()))?;
    let decoder = GzDecoder::new(file);
    let mut archive = Archive::new(decoder);
    let mut entries = Vec::new();
    let mut seen = BTreeSet::new();
    let mut total_bytes = 0_u64;
    for entry in archive.entries()? {
        if entries.len() >= MAX_BUNDLE_ENTRIES {
            bail!("bundle exceeds {MAX_BUNDLE_ENTRIES} entries");
        }
        let mut entry = entry?;
        let entry_type = entry.header().entry_type();
        if !entry_type.is_file() && !entry_type.is_dir() {
            bail!("bundle contains unsupported non-regular archive entry");
        }
        let entry_bytes = entry.header().size()?;
        if entry_bytes > MAX_BUNDLE_FILE_BYTES {
            bail!("bundle entry exceeds {MAX_BUNDLE_FILE_BYTES} bytes");
        }
        total_bytes = total_bytes
            .checked_add(entry_bytes)
            .filter(|total| *total <= MAX_BUNDLE_TOTAL_BYTES)
            .ok_or_else(|| anyhow!("bundle exceeds {MAX_BUNDLE_TOTAL_BYTES} unpacked bytes"))?;
        let path = entry.path()?.into_owned();
        if path.as_os_str().len() > MAX_BUNDLE_PATH_BYTES {
            bail!("bundle entry path exceeds {MAX_BUNDLE_PATH_BYTES} bytes");
        }
        validate_bundle_path(&path, entry_type.is_dir())?;
        let entry_name = path.to_string_lossy().to_string();
        if !seen.insert(entry_name.clone()) {
            bail!("bundle contains duplicate entry: {entry_name}");
        }
        entries.push(entry_name);
        entry.unpack(temp.join(path))?;
    }
    entries.sort();
    Ok(entries)
}

pub(super) fn validate_bundle_path(path: &Path, is_dir: bool) -> Result<()> {
    if path.is_absolute() {
        bail!("bundle entry uses absolute path: {}", path.display());
    }
    if path.components().any(|component| {
        matches!(
            component,
            Component::Prefix(_) | Component::RootDir | Component::ParentDir
        )
    }) {
        bail!("bundle entry escapes target: {}", path.display());
    }
    let path_text = path.to_string_lossy();
    if matches!(
        path_text.as_ref(),
        "bundle.json" | "memory.db" | "config.toml" | "manifest.toml"
    ) {
        return Ok(());
    }
    if path_text == "artifacts" || path_text.starts_with("artifacts/") {
        if is_dir {
            return Ok(());
        }
        validate_artifact_path(&path_text).map_err(|reason| anyhow::anyhow!(reason))?;
        return Ok(());
    }
    bail!("unsupported bundle entry: {}", path.display());
}

pub(super) fn read_bundle_metadata(root: &Path) -> Result<Value> {
    let path = root.join("bundle.json");
    let bytes = fs::metadata(&path)
        .with_context(|| format!("bundle metadata missing: {}", path.display()))?
        .len();
    if bytes > 1_048_576 {
        bail!("bundle metadata exceeds 1048576 bytes");
    }
    let text = fs::read_to_string(&path)
        .with_context(|| format!("read bundle metadata: {}", path.display()))?;
    let metadata: Value = serde_json::from_str(&text)?;
    if !metadata.is_object() {
        bail!("bundle metadata must be a JSON object");
    }
    let version = metadata.get("version").and_then(Value::as_i64).unwrap_or(1);
    if !(1..=BUNDLE_FORMAT_VERSION).contains(&version) {
        bail!("unsupported bundle format version: {version}");
    }
    Ok(metadata)
}

pub(super) fn append_file_if_exists(
    builder: &mut Builder<GzEncoder<File>>,
    source: &Path,
    name: &str,
) -> Result<()> {
    if source.exists() {
        builder.append_path_with_name(source, name)?;
    }
    Ok(())
}

pub(super) fn append_json(
    builder: &mut Builder<GzEncoder<File>>,
    name: &str,
    value: &Value,
) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    let mut header = Header::new_gnu();
    header.set_size(bytes.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    builder.append_data(&mut header, name, Cursor::new(bytes))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_path_allowlist_rejects_escape_and_unknown_entries() {
        for (path, is_dir) in [
            ("../memory.db", false),
            ("artifacts/../../memory.db", false),
            ("unknown.txt", false),
            ("index/meta.json", false),
            ("artifacts", false),
            ("artifacts/unknown/file.txt", false),
            ("artifacts/scripts", false),
        ] {
            assert!(
                validate_bundle_path(Path::new(path), is_dir).is_err(),
                "unsafe bundle path was accepted: {path}"
            );
        }
    }

    /// xorshift64*: a fixed seed builds the same archives on every run, so a
    /// failing case number replays.
    struct Cases(u64);

    impl Cases {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }

        fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
            &items[(self.next() % items.len() as u64) as usize]
        }
    }

    const NAMES: &[&str] = &[
        "bundle.json",
        "memory.db",
        "config.toml",
        "manifest.toml",
        "artifacts",
        "artifacts/scripts",
        "artifacts/scripts/check.sh",
    ];
    const PIECES: &[&str] = &[
        "../",
        "/",
        "..",
        "./",
        "//",
        "\\",
        "artifacts/",
        "index/",
        "memory.db",
        "",
    ];
    /// A climb of one level reaches the case directory, which the test owns
    /// and lists. Nothing climbs further or starts at `/`, so even a broken
    /// check cannot write outside the test's own directory.
    const CLIMBS: &[&str] = &["", "", "", "./", "../", "../"];
    const TYPES: &[tar::EntryType] = &[
        tar::EntryType::Regular,
        tar::EntryType::Regular,
        tar::EntryType::Regular,
        tar::EntryType::Directory,
        tar::EntryType::Symlink,
        tar::EntryType::Link,
        tar::EntryType::Fifo,
        tar::EntryType::Char,
    ];

    /// One to four entries of any type, links pointing out of the bundle. Half
    /// keep a valid name; the rest get a piece spliced in after the first byte
    /// and a climb in front. The name is written into the header directly,
    /// past the builder's own path checks.
    fn hostile_archive(cases: &mut Cases) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for _ in 0..=cases.next() % 4 {
            let mut name = (*cases.pick(NAMES)).to_string();
            if cases.next().is_multiple_of(2) {
                let at = 1 + (cases.next() % name.len() as u64) as usize;
                name.insert_str(at, cases.pick(PIECES));
                name = format!("{}{name}", cases.pick(CLIMBS));
                name.truncate(99);
            }
            let entry_type = *cases.pick(TYPES);
            let contents: &[u8] = if entry_type == tar::EntryType::Regular {
                b"payload"
            } else {
                b""
            };
            let mut header = tar::Header::new_gnu();
            header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
            header.set_entry_type(entry_type);
            header.set_size(contents.len() as u64);
            header.set_mode(0o644);
            if matches!(entry_type, tar::EntryType::Symlink | tar::EntryType::Link) {
                header.set_link_name("../../escape").expect("link name");
            }
            header.set_cksum();
            builder.append(&header, contents).expect("append entry");
        }
        builder.into_inner().expect("finish archive")
    }

    /// Every path under `root`, which must hold only files and directories.
    fn assert_only_files_and_directories(root: &Path, case: usize) {
        let Ok(entries) = fs::read_dir(root) else {
            return;
        };
        for entry in entries {
            let path = entry.expect("entry").path();
            let kind = fs::symlink_metadata(&path).expect("metadata").file_type();
            assert!(kind.is_file() || kind.is_dir(), "case {case}: {path:?}");
            if kind.is_dir() {
                assert_only_files_and_directories(&path, case);
            }
        }
    }

    #[test]
    fn hostile_archives_unpack_only_files_inside_the_target() {
        use std::io::Write;

        let mut cases = Cases(0x9E37_79B9_7F4A_7C15);
        for case in 0..400 {
            let directory = tempfile::tempdir().expect("case directory");
            let bundle = directory.path().join("bundle.tgz");
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            encoder
                .write_all(&hostile_archive(&mut cases))
                .expect("compress archive");
            fs::write(&bundle, encoder.finish().expect("finish gzip")).expect("write bundle");
            let target = directory.path().join("unpacked");

            let _ = unpack_bundle(&bundle, &target);

            let mut names = fs::read_dir(directory.path())
                .expect("list case directory")
                .map(|entry| entry.expect("entry").file_name())
                .collect::<Vec<_>>();
            names.sort();
            assert_eq!(names, ["bundle.tgz", "unpacked"], "case {case}");
            assert_only_files_and_directories(&target, case);
        }
    }

    #[test]
    fn bundle_path_allowlist_accepts_only_durable_layout() {
        for (path, is_dir) in [
            ("bundle.json", false),
            ("memory.db", false),
            ("config.toml", false),
            ("manifest.toml", false),
            ("artifacts", true),
            ("artifacts/scripts", true),
            ("artifacts/scripts/check.sh", false),
            ("artifacts/templates/release.md", false),
        ] {
            validate_bundle_path(Path::new(path), is_dir)
                .unwrap_or_else(|error| panic!("valid bundle path {path} was rejected: {error}"));
        }
    }
}
