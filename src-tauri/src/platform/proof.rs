//! Deterministic, versioned content proof for files and directory trees.
//!
//! Algorithm `sha256-tree-v1`:
//! - Domain separator: `b"sha256-tree-v1\0"`.
//! - Directory: `b"D" || entry_count(u64 LE) || sorted entries`.
//!   Entries are sorted by relative path (UTF-8 byte order) and encoded as
//!   `b"F" || path_len(u32 LE) || path || size(u64 LE) || content_sha256(32) || executable(u8)`.
//!   An empty directory is therefore `SHA256(domain || "D" || 0u64)`.
//! - Single file: `b"F" || 0u32 || size(u64 LE) || content_sha256(32) || executable(u8)`
//!   with an empty relative path, so the proof is independent of file name and location.
//! - Relative paths are UTF-8, `/`-separated, and must be non-empty, not `.`/`..`,
//!   and free of `\` and NUL. Symlinks, special file types and special permission
//!   bits (setuid/setgid/sticky) are rejected. mtime, absolute paths, directory
//!   enumeration order, umask and non-exec permission bits are not part of the proof.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, File, Metadata};
use std::io::Read;
use std::path::Path;

use serde::Serialize;
use sha2::{Digest, Sha256};

pub const ALGORITHM: &str = "sha256-tree-v1";
pub const MAX_ENTRIES: u64 = 65_536;
pub const MAX_TOTAL_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub const MAX_PATH_BYTES: usize = 1024;
pub const MAX_DEPTH: usize = 64;

const DOMAIN: &[u8] = b"sha256-tree-v1\0";
const READ_CHUNK: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Proof {
    pub algorithm: &'static str,
    pub digest: String,
    pub size: u64,
    pub file_count: u64,
}

#[derive(Debug)]
pub enum ProofError {
    Io(std::io::Error),
    Symlink(String),
    UnsupportedFileType(String),
    SpecialPermissionBits(String),
    InvalidPath(String),
    NonUtf8Path(String),
    LimitExceeded(&'static str),
}

impl fmt::Display for ProofError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProofError::Io(e) => write!(f, "io error: {e}"),
            ProofError::Symlink(p) => write!(f, "symlink not allowed: {p}"),
            ProofError::UnsupportedFileType(p) => write!(f, "unsupported file type: {p}"),
            ProofError::SpecialPermissionBits(p) => write!(f, "special permission bits: {p}"),
            ProofError::InvalidPath(p) => write!(f, "invalid path: {p}"),
            ProofError::NonUtf8Path(p) => write!(f, "non-UTF-8 path: {p}"),
            ProofError::LimitExceeded(what) => write!(f, "limit exceeded: {what}"),
        }
    }
}

impl std::error::Error for ProofError {}

impl From<std::io::Error> for ProofError {
    fn from(e: std::io::Error) -> Self {
        ProofError::Io(e)
    }
}

/// Compute the `sha256-tree-v1` proof of a directory tree or a single file.
pub fn prove_path(path: &Path) -> Result<Proof, ProofError> {
    let entries = collect_entries(path)?;
    prove_entries(entries)
}

/// A hashed regular file. The release consumer may replace `exec` with the
/// executable bit declared by the frozen provenance before calculating a proof.
/// This keeps a Unix release digest stable on hosts without Unix execute bits.
#[derive(Debug, Clone)]
pub(crate) struct Entry {
    pub(crate) path: String,
    pub(crate) size: u64,
    pub(crate) content: [u8; 32],
    pub(crate) exec: bool,
    #[cfg(unix)]
    pub(crate) unix_mode: u32,
}

/// Collect a regular file or directory without following links.
pub(crate) fn collect_entries(path: &Path) -> Result<Vec<Entry>, ProofError> {
    let meta = fs::symlink_metadata(path)?;
    check_meta(&meta, ".")?;
    if meta.is_file() {
        let (size, content) = hash_file(path)?;
        let exec = is_executable(&meta);
        return Ok(vec![Entry {
            path: String::new(),
            size,
            content,
            exec,
            #[cfg(unix)]
            unix_mode: unix_mode(&meta),
        }]);
    }
    if !meta.is_dir() {
        return Err(ProofError::UnsupportedFileType(".".into()));
    }
    let mut entries = Vec::new();
    let mut total_size: u64 = 0;
    walk(path, "", 0, &mut entries, &mut total_size)?;
    reject_collisions(&entries)?;
    Ok(entries)
}

/// Hash already collected entries with the unchanged `sha256-tree-v1` encoding.
pub(crate) fn prove_entries(mut entries: Vec<Entry>) -> Result<Proof, ProofError> {
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    reject_collisions(&entries)?;
    if entries.len() as u64 > MAX_ENTRIES {
        return Err(ProofError::LimitExceeded("entry count"));
    }
    let single_file = entries.len() == 1 && entries[0].path.is_empty();
    let mut h = new_hasher();
    if !single_file {
        h.update(b"D");
        h.update((entries.len() as u64).to_le_bytes());
    }
    let mut total_size = 0u64;
    for entry in &entries {
        if !single_file && entry.path.is_empty() {
            return Err(ProofError::InvalidPath(entry.path.clone()));
        }
        total_size = total_size
            .checked_add(entry.size)
            .ok_or(ProofError::LimitExceeded("total size"))?;
        write_entry(&mut h, &entry.path, entry.size, &entry.content, entry.exec);
    }
    if total_size > MAX_TOTAL_BYTES {
        return Err(ProofError::LimitExceeded("total size"));
    }
    Ok(Proof {
        algorithm: ALGORITHM,
        digest: finish_hex(h),
        size: total_size,
        file_count: entries.len() as u64,
    })
}

fn reject_collisions(entries: &[Entry]) -> Result<(), ProofError> {
    let mut full_paths = HashSet::new();
    let mut folded_prefixes = HashMap::<String, String>::new();
    for entry in entries {
        if !full_paths.insert(&entry.path) {
            return Err(ProofError::InvalidPath(format!(
                "duplicate path: {}",
                entry.path
            )));
        }
        let components: Vec<&str> = entry.path.split('/').collect();
        for end in 1..=components.len() {
            let prefix = components[..end].join("/");
            // Full Unicode lowercasing is deterministic and needs no host locale.
            // The release consumer additionally restricts its portable paths to
            // ASCII, so normalization-equivalent names cannot alias there.
            if let Some(existing) = folded_prefixes.insert(prefix.to_lowercase(), prefix.clone()) {
                if existing != prefix {
                    return Err(ProofError::InvalidPath(format!(
                        "case-folded path collision: {existing} and {prefix}"
                    )));
                }
            }
        }
    }
    Ok(())
}

fn walk(
    dir: &Path,
    prefix: &str,
    depth: usize,
    entries: &mut Vec<Entry>,
    total_size: &mut u64,
) -> Result<(), ProofError> {
    if depth > MAX_DEPTH {
        return Err(ProofError::LimitExceeded("depth"));
    }
    for item in fs::read_dir(dir)? {
        let item = item?;
        let name_os = item.file_name();
        let name = name_os.to_str().ok_or_else(|| {
            let shown = shown_rel(prefix, "<non-utf8>");
            ProofError::NonUtf8Path(shown)
        })?;
        validate_component(name)?;
        let rel = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        };
        if rel.len() > MAX_PATH_BYTES {
            return Err(ProofError::LimitExceeded("path length"));
        }
        let full = item.path();
        let meta = fs::symlink_metadata(&full)?;
        check_meta(&meta, &rel)?;
        if meta.is_dir() {
            walk(&full, &rel, depth + 1, entries, total_size)?;
        } else if meta.is_file() {
            if entries.len() as u64 >= MAX_ENTRIES {
                return Err(ProofError::LimitExceeded("entry count"));
            }
            let (size, content) = hash_file(&full)?;
            *total_size = total_size
                .checked_add(size)
                .ok_or(ProofError::LimitExceeded("total size"))?;
            if *total_size > MAX_TOTAL_BYTES {
                return Err(ProofError::LimitExceeded("total size"));
            }
            entries.push(Entry {
                path: rel,
                size,
                content,
                exec: is_executable(&meta),
                #[cfg(unix)]
                unix_mode: unix_mode(&meta),
            });
        } else {
            return Err(ProofError::UnsupportedFileType(rel));
        }
    }
    Ok(())
}

fn shown_rel(prefix: &str, last: &str) -> String {
    if prefix.is_empty() {
        last.to_string()
    } else {
        format!("{prefix}/{last}")
    }
}

fn new_hasher() -> Sha256 {
    let mut h = Sha256::new();
    h.update(DOMAIN);
    h
}

fn write_entry(h: &mut Sha256, path: &str, size: u64, content: &[u8; 32], exec: bool) {
    h.update(b"F");
    h.update((path.len() as u32).to_le_bytes());
    h.update(path.as_bytes());
    h.update(size.to_le_bytes());
    h.update(content);
    h.update([u8::from(exec)]);
}

fn finish_hex(h: Sha256) -> String {
    format!("{:x}", h.finalize())
}

/// Validate a path segment. Slash and backslash can never be part of a single
/// path component on the platforms we walk, but reject them anyway.
fn validate_component(name: &str) -> Result<(), ProofError> {
    if name.is_empty() || name == "." || name == ".." {
        return Err(ProofError::InvalidPath(name.escape_default().collect()));
    }
    if name.contains('/') || name.contains('\\') || name.contains('\0') {
        return Err(ProofError::InvalidPath(name.escape_default().collect()));
    }
    Ok(())
}

fn check_meta(meta: &Metadata, rel: &str) -> Result<(), ProofError> {
    let ty = meta.file_type();
    if ty.is_symlink() {
        return Err(ProofError::Symlink(rel.to_string()));
    }
    if !ty.is_file() && !ty.is_dir() {
        return Err(ProofError::UnsupportedFileType(rel.to_string()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o7000 != 0 {
            return Err(ProofError::SpecialPermissionBits(rel.to_string()));
        }
    }
    Ok(())
}

fn is_executable(meta: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}

#[cfg(unix)]
fn unix_mode(meta: &Metadata) -> u32 {
    use std::os::unix::fs::MetadataExt;
    meta.mode()
}

fn hash_file(path: &Path) -> Result<(u64, [u8; 32]), ProofError> {
    let mut file = File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; READ_CHUNK];
    let mut size: u64 = 0;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        size = size
            .checked_add(n as u64)
            .ok_or(ProofError::LimitExceeded("file size"))?;
        if size > MAX_TOTAL_BYTES {
            return Err(ProofError::LimitExceeded("file size"));
        }
        h.update(&buf[..n]);
    }
    Ok((size, h.finalize().into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File};
    use std::io::Write;

    fn write(path: &Path, data: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut f = File::create(path).unwrap();
        f.write_all(data).unwrap();
    }

    fn tmp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn ref_hash_dir(root: &Path) -> String {
        // Independent reference implementation of the spec to cross-check golden vector.
        fn hash_file(p: &Path) -> [u8; 32] {
            use sha2::{Digest, Sha256};
            let mut h = Sha256::new();
            h.update(fs::read(p).unwrap());
            h.finalize().into()
        }
        fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, u64, [u8; 32], bool)>) {
            for e in fs::read_dir(dir).unwrap() {
                let e = e.unwrap();
                let full = e.path();
                let rel = full
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                let m = fs::symlink_metadata(&full).unwrap();
                if m.is_dir() {
                    walk(root, &full, out);
                } else {
                    #[cfg(unix)]
                    let exec = {
                        use std::os::unix::fs::MetadataExt;
                        m.mode() & 0o111 != 0
                    };
                    #[cfg(not(unix))]
                    let exec = false;
                    out.push((rel, m.len(), hash_file(&full), exec));
                }
            }
        }
        let mut v = Vec::new();
        walk(root, root, &mut v);
        v.sort_by(|a, b| a.0.cmp(&b.0));
        let mut h = Sha256::new();
        h.update(b"sha256-tree-v1\0D");
        h.update((v.len() as u64).to_le_bytes());
        for (p, size, c, exec) in v {
            h.update(b"F");
            h.update((p.len() as u32).to_le_bytes());
            h.update(p.as_bytes());
            h.update(size.to_le_bytes());
            h.update(c);
            h.update([u8::from(exec)]);
        }
        format!("{:x}", h.finalize())
    }

    #[test]
    fn golden_vector_exact() {
        // Independently pinned constant for a fixed fixture.
        let t = tmp();
        write(&t.path().join("sub/b.sh"), b"#!/bin/sh\necho hi\n");
        write(&t.path().join("a.txt"), b"hello\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(t.path().join("sub/b.sh"), fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        let p = prove_path(t.path()).unwrap();
        assert_eq!(p.algorithm, "sha256-tree-v1");
        assert_eq!(p.file_count, 2);
        assert_eq!(p.size, 24);
        assert_eq!(p.digest, ref_hash_dir(t.path()));
        #[cfg(unix)]
        assert_eq!(
            p.digest,
            "45fd21899a5e8afe0e4fef94b2c01b2f72ddb3786b21735a40deb03fa5a7647a"
        );
        #[cfg(not(unix))]
        assert_eq!(
            p.digest,
            "9dc411fecd37eca5e6d37250e53f3613969bde342b54f7c662a1e66c1db61da8"
        );
    }

    #[test]
    fn empty_directory_is_stable() {
        let t = tmp();
        let p = prove_path(t.path()).unwrap();
        assert_eq!(p.file_count, 0);
        assert_eq!(p.size, 0);
        let mut h = Sha256::new();
        h.update(b"sha256-tree-v1\0D");
        h.update(0u64.to_le_bytes());
        assert_eq!(p.digest, format!("{:x}", h.finalize()));
        assert_eq!(p.digest, ref_hash_dir(t.path()));
    }

    #[test]
    fn creation_order_mtime_and_root_do_not_change_digest() {
        let t1 = tmp();
        let t2 = tmp();
        write(&t1.path().join("x/one.txt"), b"1");
        write(&t1.path().join("two.txt"), b"22");
        write(&t1.path().join("x/y/three.txt"), b"333");
        write(&t2.path().join("x/y/three.txt"), b"333");
        write(&t2.path().join("two.txt"), b"22");
        write(&t2.path().join("x/one.txt"), b"1");
        let p1 = prove_path(t1.path()).unwrap();
        let p2 = prove_path(t2.path()).unwrap();
        assert_eq!(p1, p2);
        assert_eq!(p1.size, 6);
        assert_eq!(p1.file_count, 3);
    }

    #[test]
    fn content_path_and_exec_changes_change_digest() {
        let base = tmp();
        write(&base.path().join("a.txt"), b"aaa");
        let p0 = prove_path(base.path()).unwrap();

        let c = tmp();
        write(&c.path().join("a.txt"), b"aab");
        assert_ne!(p0.digest, prove_path(c.path()).unwrap().digest);

        let r = tmp();
        write(&r.path().join("b.txt"), b"aaa");
        assert_ne!(p0.digest, prove_path(r.path()).unwrap().digest);

        #[cfg(unix)]
        {
            let e = tmp();
            write(&e.path().join("a.txt"), b"aaa");
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(e.path().join("a.txt"), fs::Permissions::from_mode(0o744)).unwrap();
            assert_ne!(p0.digest, prove_path(e.path()).unwrap().digest);
        }
    }

    #[test]
    fn sibling_ui_files_outside_tree_do_not_matter() {
        let t = tmp();
        write(&t.path().join("skills/s1/SKILL.md"), b"skill");
        let before = prove_path(&t.path().join("skills")).unwrap();
        write(&t.path().join("ui/bypass.js"), b"changed ui");
        write(&t.path().join("skills-extra/other.md"), b"other");
        let after = prove_path(&t.path().join("skills")).unwrap();
        assert_eq!(before, after);
    }

    #[test]
    fn single_file_proof_is_location_independent() {
        let t1 = tmp();
        let t2 = tmp();
        write(&t1.path().join("one.bin"), b"same");
        write(&t2.path().join("other.bin"), b"same");
        let p1 = prove_path(&t1.path().join("one.bin")).unwrap();
        let p2 = prove_path(&t2.path().join("other.bin")).unwrap();
        assert_eq!(p1, p2);
        assert_eq!(p1.file_count, 1);
        assert_eq!(p1.size, 4);
        write(&t2.path().join("other.bin"), b"diff");
        assert_ne!(
            p1.digest,
            prove_path(&t2.path().join("other.bin")).unwrap().digest
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_special_bits_and_non_utf8() {
        use std::os::unix::fs::PermissionsExt;

        let t = tmp();
        write(&t.path().join("real.txt"), b"x");
        std::os::unix::fs::symlink(t.path().join("real.txt"), t.path().join("link.txt")).unwrap();
        assert!(matches!(prove_path(t.path()), Err(ProofError::Symlink(_))));

        let s = tmp();
        write(&s.path().join("f"), b"x");
        fs::set_permissions(s.path().join("f"), fs::Permissions::from_mode(0o4755)).unwrap();
        assert!(matches!(
            prove_path(s.path()),
            Err(ProofError::SpecialPermissionBits(_))
        ));

        // APFS cannot store non-UTF-8 names; exercise this on Linux filesystems.
        #[cfg(target_os = "linux")]
        {
            use std::ffi::OsString;
            use std::os::unix::ffi::OsStringExt;
            let n = tmp();
            let bad = OsString::from_vec(vec![b'b', 0xff, b'd']);
            write(&n.path().join(bad), b"x");
            assert!(matches!(
                prove_path(n.path()),
                Err(ProofError::NonUtf8Path(_))
            ));
        }
    }

    #[test]
    fn declared_executable_metadata_reproduces_unix_golden() {
        let t = tmp();
        write(&t.path().join("sub/b.sh"), b"#!/bin/sh\necho hi\n");
        write(&t.path().join("a.txt"), b"hello\n");
        let mut entries = collect_entries(t.path()).unwrap();
        for entry in &mut entries {
            entry.exec = entry.path == "sub/b.sh";
        }
        let proof = prove_entries(entries).unwrap();
        assert_eq!(
            proof.digest,
            "45fd21899a5e8afe0e4fef94b2c01b2f72ddb3786b21735a40deb03fa5a7647a"
        );
    }

    #[test]
    fn rejects_case_folded_path_collisions_even_on_case_sensitive_hosts() {
        let entry = |path: &str| Entry {
            path: path.to_string(),
            size: 0,
            content: [0; 32],
            exec: false,
            #[cfg(unix)]
            unix_mode: 0o100644,
        };
        assert!(matches!(
            prove_entries(vec![entry("Docs/A"), entry("docs/a")]),
            Err(ProofError::InvalidPath(_))
        ));
        assert!(matches!(
            prove_entries(vec![entry("Docs/a"), entry("docs/b")]),
            Err(ProofError::InvalidPath(_))
        ));
        assert!(prove_entries(vec![entry("Docs/a"), entry("Docs/b")]).is_ok());
    }

    #[test]
    fn rejects_invalid_components() {
        for bad in ["", ".", "..", "a/b", "a\\b", "a\0b"] {
            assert!(matches!(
                validate_component(bad),
                Err(ProofError::InvalidPath(_))
            ));
        }
        assert!(validate_component("ok-name.txt").is_ok());
    }

    #[test]
    fn rejects_unsupported_type() {
        // A regular directory holding a fifo (unix only) must be rejected.
        #[cfg(unix)]
        {
            let t = tmp();
            let fifo = t.path().join("pipe");
            let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
            let rc = unsafe { libc::mkfifo(c.as_ptr(), 0o644) };
            if rc == 0 {
                assert!(matches!(
                    prove_path(t.path()),
                    Err(ProofError::UnsupportedFileType(_))
                ));
            }
        }
        let missing = tmp();
        let _ = missing; // placeholder to keep tmp alive on non-unix
    }
}
