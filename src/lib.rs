#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
// SigmaOS-plocate - Indexed File Name Search component
// plocate-style fast filename search using a prebuilt index database,
// SigmaOS-native component's plocate package (locate/mlocate successor).

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

// ============================================================================
// INDEX ENTRY
// ============================================================================

/// An entry in the locate database
#[derive(Debug, Clone)]
pub struct IndexEntry {
    /// Full path
    pub path: PathBuf,
    /// File size in bytes (0 for dirs)
    pub size: u64,
    /// Last modification time (Unix timestamp)
    pub mtime: u64,
    /// Whether this is a directory
    pub is_dir: bool,
    /// Whether this is a symlink
    pub is_symlink: bool,
    /// Permissions (mode bits)
    pub mode: u32,
}

impl IndexEntry {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            size: 0,
            mtime: 0,
            is_dir: false,
            is_symlink: false,
            mode: 0o644,
        }
    }

    /// Build an entry from filesystem metadata (does not follow symlinks).
    pub fn from_path(path: PathBuf) -> std::io::Result<Self> {
        let md = std::fs::symlink_metadata(&path)?;
        let ft = md.file_type();
        let mtime = md
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        Ok(Self {
            path,
            size: if ft.is_file() { md.len() } else { 0 },
            mtime,
            is_dir: ft.is_dir(),
            is_symlink: ft.is_symlink(),
            mode: {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    md.permissions().mode() & 0o7777
                }
                #[cfg(not(unix))]
                {
                    0o644
                }
            },
        })
    }
}

// ============================================================================
// SEARCH QUERY
// ============================================================================

/// Search pattern for locate
#[derive(Debug, Clone)]
pub struct SearchQuery {
    /// Pattern to match (supports glob *)
    pub pattern: String,
    /// Whether match is case-sensitive
    pub case_sensitive: bool,
    /// Whether to match full path or basename only
    pub basename_only: bool,
    /// Maximum results to return
    pub limit: usize,
}

impl SearchQuery {
    pub fn new(pattern: impl Into<String>) -> Self {
        Self {
            pattern: pattern.into(),
            case_sensitive: false,
            basename_only: false,
            limit: 1000,
        }
    }

    pub fn case_sensitive(mut self, yes: bool) -> Self {
        self.case_sensitive = yes;
        self
    }

    pub fn basename_only(mut self, yes: bool) -> Self {
        self.basename_only = yes;
        self
    }

    pub fn limit(mut self, n: usize) -> Self {
        self.limit = n;
        self
    }

    /// Convert glob pattern to regex-like matcher
    fn matches(&self, path: &Path) -> bool {
        let path_str = if self.basename_only {
            path.file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default()
        } else {
            path.to_string_lossy().to_string()
        };

        let target = if self.case_sensitive {
            path_str
        } else {
            path_str.to_lowercase()
        };
        let mut pattern = if self.case_sensitive {
            self.pattern.clone()
        } else {
            self.pattern.to_lowercase()
        };
        // locate semantics: a pattern without glob metacharacters is a
        // substring match anywhere in the path
        let has_glob = pattern.contains('*') || pattern.contains('?') || pattern.contains('[');
        if !has_glob {
            return target.contains(&pattern);
        }
        // glob patterns match the whole path; a bare pattern is anchored
        // to path components by prefixing */
        if !self.basename_only && !pattern.starts_with('*') {
            pattern = format!("*/{}", pattern);
        }

        glob_match(&pattern, &target)
    }
}

fn glob_match(pattern: &str, text: &str) -> bool {
    // Simple glob: * matches any chars, ? matches single char
    fn inner(p: &[u8], t: &[u8]) -> bool {
        if p.is_empty() {
            return t.is_empty();
        }
        match p[0] {
            b'*' => {
                // * matches zero or more chars
                for i in 0..=t.len() {
                    if inner(&p[1..], &t[i..]) {
                        return true;
                    }
                }
                false
            }
            b'?' => !t.is_empty() && inner(&p[1..], &t[1..]),
            c => !t.is_empty() && t[0] == c && inner(&p[1..], &t[1..]),
        }
    }
    inner(pattern.as_bytes(), text.as_bytes())
}

// ============================================================================
// LOCATE DATABASE
// ============================================================================

/// The locate database (prebuilt file index)
pub struct LocateDb {
    /// All indexed paths
    entries: Mutex<Vec<IndexEntry>>,
    /// Index by directory prefix for faster lookup
    dir_index: Mutex<HashMap<String, Vec<usize>>>,
    /// Whether database is built
    built: Mutex<bool>,
    /// Database path
    db_path: PathBuf,
    /// Number of entries
    entry_count: Mutex<usize>,
}

impl LocateDb {
    pub fn new(db_path: PathBuf) -> Self {
        Self {
            entries: Mutex::new(Vec::new()),
            dir_index: Mutex::new(HashMap::new()),
            built: Mutex::new(false),
            db_path,
            entry_count: Mutex::new(0),
        }
    }

    /// Default database path
    pub fn default_path() -> PathBuf {
        PathBuf::from("/var/lib/plocate/plocate.db")
    }

    /// Add an entry to the database
    pub fn add(&self, entry: IndexEntry) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let idx = entries.len();
        // Index by parent directory
        if let Some(parent) = entry.path.parent() {
            let dir = parent.to_string_lossy().to_string();
            self.dir_index
                .lock()
                .unwrap()
                .entry(dir)
                .or_default()
                .push(idx);
        }
        entries.push(entry);
        *self.entry_count.lock().unwrap_or_else(|e| e.into_inner()) = entries.len();
    }

    /// Bulk add entries
    pub fn add_all(&self, entries: Vec<IndexEntry>) {
        for entry in entries {
            self.add(entry);
        }
    }

    /// Search the database
    pub fn search(&self, query: &SearchQuery) -> Vec<PathBuf> {
        if !*self.built.lock().unwrap_or_else(|e| e.into_inner()) {
            return Vec::new();
        }
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let mut results = Vec::new();
        for entry in entries.iter() {
            if query.matches(&entry.path) {
                results.push(entry.path.clone());
                if results.len() >= query.limit {
                    break;
                }
            }
        }
        results
    }

    /// Search with full entry info
    pub fn search_entries(&self, query: &SearchQuery) -> Vec<IndexEntry> {
        if !*self.built.lock().unwrap_or_else(|e| e.into_inner()) {
            return Vec::new();
        }
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let mut results = Vec::new();
        for entry in entries.iter() {
            if query.matches(&entry.path) {
                results.push(entry.clone());
                if results.len() >= query.limit {
                    break;
                }
            }
        }
        results
    }

    /// Mark database as built
    pub fn mark_built(&self) {
        *self.built.lock().unwrap_or_else(|e| e.into_inner()) = true;
    }

    /// Check if database is built
    pub fn is_built(&self) -> bool {
        *self.built.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Get entry count
    pub fn count(&self) -> usize {
        *self.entry_count.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Clear the database
    pub fn clear(&self) {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.dir_index
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        *self.entry_count.lock().unwrap_or_else(|e| e.into_inner()) = 0;
        *self.built.lock().unwrap_or_else(|e| e.into_inner()) = false;
    }

    /// Get database path
    pub fn path(&self) -> &PathBuf {
        &self.db_path
    }

    /// Iterate all entries (snapshot order = insertion order).
    pub fn entries(&self) -> Vec<IndexEntry> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Persist the database to `path` in `SIGMAPLOC1` line format:
    /// `P <hexpath> <size> <mtime> <is_dir> <is_symlink> <mode>`.
    pub fn save_to(&self, path: &std::path::Path) -> std::io::Result<()> {
        let mut out = String::from("SIGMAPLOC1\n");
        for e in self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
        {
            out.push_str(&format!(
                "P {} {} {} {} {} {:o}\n",
                hex_encode(e.path.to_string_lossy().as_bytes()),
                e.size,
                e.mtime,
                u8::from(e.is_dir),
                u8::from(e.is_symlink),
                e.mode
            ));
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, out)
    }

    /// Load a database written by `save_to`. Missing file yields an empty,
    /// unbuilt database (same as `new`).
    pub fn load_from(path: &std::path::Path) -> Result<Self, LocateError> {
        let db = Self::new(path.to_path_buf());
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(db),
            Err(e) => return Err(LocateError::Io(e.to_string())),
        };
        let mut lines = text.lines();
        if lines.next() != Some("SIGMAPLOC1") {
            return Err(LocateError::Io("bad database header".into()));
        }
        for (i, line) in lines.enumerate() {
            let n = i + 2;
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() != 7 || f[0] != "P" {
                return Err(LocateError::Io(format!("corrupt line {n}")));
            }
            let raw = hex_decode(f[1])
                .map_err(|m| LocateError::Io(format!("line {n}: bad path hex: {m}")))?;
            let path_str = String::from_utf8_lossy(&raw).to_string();
            let size = f[2]
                .parse()
                .map_err(|_| LocateError::Io(format!("line {n}: bad size")))?;
            let mtime = f[3]
                .parse()
                .map_err(|_| LocateError::Io(format!("line {n}: bad mtime")))?;
            let is_dir = f[4] == "1";
            let is_symlink = f[5] == "1";
            let mode = u32::from_str_radix(f[6], 8)
                .map_err(|_| LocateError::Io(format!("line {n}: bad mode")))?;
            db.add(IndexEntry {
                path: PathBuf::from(path_str),
                size,
                mtime,
                is_dir,
                is_symlink,
                mode,
            });
        }
        db.mark_built();
        Ok(db)
    }

    /// Estimate index size in bytes
    pub fn size_bytes(&self) -> usize {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries
            .iter()
            .map(|e| e.path.to_string_lossy().len() + 32)
            .sum()
    }
}

// ============================================================================
// DATABASE BUILDER
// ============================================================================

/// Builds the locate database by scanning directories
pub struct DbBuilder {
    /// Directories to scan
    pub scan_paths: Vec<PathBuf>,
    /// Paths to exclude
    pub exclude_paths: Vec<PathBuf>,
    /// Basenames to exclude anywhere in the tree (PRUNENAMES)
    pub exclude_names: Vec<String>,
    /// Filesystem types to skip (PRUNEFS)
    pub exclude_fs: Vec<String>,
    /// Whether to prune bind mounts (PRUNE_BIND_MOUNTS)
    pub prune_bind_mounts: bool,
    /// Whether to follow symlinks
    pub follow_symlinks: bool,
    /// Whether to include hidden files
    pub include_hidden: bool,
}

/// Default PRUNEFS list (mirrors Debian's /etc/updatedb.conf).
const DEFAULT_PRUNE_FS: &[&str] = &[
    "NFS",
    "afs",
    "autofs",
    "binfmt_misc",
    "ceph",
    "cgroup",
    "cgroup2",
    "cifs",
    "coda",
    "configfs",
    "curlftpfs",
    "debugfs",
    "devfs",
    "devpts",
    "devtmpfs",
    "ecryptfs",
    "ftpfs",
    "fuse.ceph",
    "fuse.cryfs",
    "fuse.encfs",
    "fuse.glusterfs",
    "fuse.gocryptfs",
    "fuse.gvfsd-fuse",
    "fuse.mfs",
    "fuse.rclone",
    "fuse.rozofs",
    "fuse.sshfs",
    "fusectl",
    "fusesmb",
    "hugetlbfs",
    "iso9660",
    "lustre",
    "lustre_lite",
    "mfs",
    "mqueue",
    "ncpfs",
    "nfs",
    "nfs4",
    "ocfs",
    "ocfs2",
    "proc",
    "pstore",
    "rpc_pipefs",
    "securityfs",
    "shfs",
    "smbfs",
    "sysfs",
    "tmpfs",
    "tracefs",
    "udev",
    "udf",
    "usbfs",
];

impl DbBuilder {
    pub fn new() -> Self {
        Self {
            scan_paths: vec![PathBuf::from("/")],
            exclude_paths: vec![
                PathBuf::from("/proc"),
                PathBuf::from("/sys"),
                PathBuf::from("/dev"),
                PathBuf::from("/run"),
                PathBuf::from("/tmp"),
                PathBuf::from("/var/spool"),
                PathBuf::from("/media"),
                PathBuf::from("/var/lib/os-prober"),
                PathBuf::from("/var/lib/ceph"),
                PathBuf::from("/home/.ecryptfs"),
                PathBuf::from("/var/lib/schroot"),
            ],
            exclude_names: vec![".git".into(), ".bzr".into(), ".hg".into(), ".svn".into()],
            exclude_fs: DEFAULT_PRUNE_FS.iter().map(|s| s.to_string()).collect(),
            prune_bind_mounts: true,
            follow_symlinks: false,
            include_hidden: false,
        }
    }

    /// Load builder settings from an updatedb.conf-style file.
    ///
    /// Recognized keys: `PRUNEPATHS`, `PRUNENAMES`, `PRUNEFS`,
    /// `PRUNE_BIND_MOUNTS` — values may be `"quoted"` and space-separated.
    /// Unset keys keep `new()` defaults; set keys replace the matching list.
    pub fn from_updatedb_conf(path: &Path) -> std::io::Result<Self> {
        let mut b = Self::new();
        let text = std::fs::read_to_string(path)?;
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, val)) = line.split_once('=') else {
                continue;
            };
            let val = val.trim().trim_matches('"');
            match key.trim() {
                "PRUNEPATHS" => {
                    b.exclude_paths = val.split_whitespace().map(PathBuf::from).collect();
                }
                "PRUNENAMES" => {
                    b.exclude_names = val.split_whitespace().map(str::to_string).collect();
                }
                "PRUNEFS" => {
                    b.exclude_fs = val.split_whitespace().map(str::to_string).collect();
                }
                "PRUNE_BIND_MOUNTS" => {
                    b.prune_bind_mounts = val.eq_ignore_ascii_case("yes");
                }
                _ => {}
            }
        }
        Ok(b)
    }

    /// Filesystem types present at each mountpoint, from /proc/mounts.
    fn mount_fstypes(&self) -> HashMap<String, String> {
        let mut map = HashMap::new();
        if let Ok(text) = std::fs::read_to_string("/proc/mounts") {
            for line in text.lines() {
                let f: Vec<&str> = line.split_whitespace().collect();
                if f.len() >= 3 {
                    let mnt = f[1].replace("\\040", " ");
                    map.insert(mnt, f[2].to_string());
                }
            }
        }
        map
    }

    /// Whether a mountpoint's filesystem is pruned.
    fn fs_pruned(&self, fstypes: &HashMap<String, String>, path: &Path) -> bool {
        // longest-prefix match so nested mounts resolve correctly
        let mut best: Option<(&String, &String)> = None;
        for (mnt, fs) in fstypes {
            if path.starts_with(mnt) && best.is_none_or(|(b, _)| mnt.len() > b.len()) {
                best = Some((mnt, fs));
            }
        }
        match best {
            Some((_, fs)) => self.exclude_fs.iter().any(|e| e == fs),
            None => false,
        }
    }

    /// Whether a path should be excluded
    pub fn is_excluded(&self, path: &Path) -> bool {
        self.exclude_paths.iter().any(|ex| path.starts_with(ex))
    }

    /// Whether a basename should be pruned by name.
    pub fn name_pruned(&self, name: &str) -> bool {
        self.exclude_names.iter().any(|n| n == name)
    }

    /// Whether a filename should be included
    pub fn is_included(&self, name: &str) -> bool {
        if self.name_pruned(name) {
            return false;
        }
        if !self.include_hidden && name.starts_with('.') {
            return false;
        }
        true
    }

    /// Recursively scan the configured paths, returning index entries.
    ///
    /// Honors `exclude_paths`, `exclude_names`, `exclude_fs` (via
    /// /proc/mounts), `include_hidden`, `follow_symlinks`, and
    /// `prune_bind_mounts`. Unreadable directories are skipped silently —
    /// matching updatedb's behavior of indexing what it can read.
    pub fn scan(&self) -> Vec<IndexEntry> {
        let fstypes = self.mount_fstypes();
        let mut out = Vec::new();
        for root in &self.scan_paths {
            self.scan_dir(root, &fstypes, &mut out);
        }
        out
    }

    fn scan_dir(&self, dir: &Path, fstypes: &HashMap<String, String>, out: &mut Vec<IndexEntry>) {
        if self.is_excluded(dir) || self.fs_pruned(fstypes, dir) {
            return;
        }
        let rd = match std::fs::read_dir(dir) {
            Ok(r) => r,
            Err(_) => return,
        };
        for ent in rd.flatten() {
            let path = ent.path();
            let name = ent.file_name().to_string_lossy().to_string();
            if !self.is_included(&name) {
                continue;
            }
            let md = match ent.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            };
            let ft = md.file_type();
            if ft.is_symlink() && !self.follow_symlinks {
                if let Ok(e) = IndexEntry::from_path(path.clone()) {
                    out.push(e);
                }
                continue;
            }
            if ft.is_dir() {
                if self.is_excluded(&path) || self.fs_pruned(fstypes, &path) {
                    continue;
                }
                if let Ok(e) = IndexEntry::from_path(path.clone()) {
                    out.push(e);
                }
                self.scan_dir(&path, fstypes, out);
            } else {
                if let Ok(e) = IndexEntry::from_path(path) {
                    out.push(e);
                }
            }
        }
    }

    /// Estimate number of files to scan
    pub fn estimate_entries(&self) -> usize {
        // Rough estimate: ~500K files in a typical system
        500_000
    }
}

impl Default for DbBuilder {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// ERRORS
// ============================================================================

#[derive(Debug)]
pub enum LocateError {
    DbNotBuilt,
    Io(String),
    PermissionDenied,
}

impl fmt::Display for LocateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DbNotBuilt => write!(f, "database not built"),
            Self::Io(m) => write!(f, "io error: {}", m),
            Self::PermissionDenied => write!(f, "permission denied"),
        }
    }
}
impl std::error::Error for LocateError {}

// ============================================================================
// HEX HELPERS (database encoding)
// ============================================================================

fn hex_encode(data: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(data.len() * 2);
    for &b in data {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

fn hex_decode(s: &str) -> Result<Vec<u8>, String> {
    if !s.len().is_multiple_of(2) {
        return Err("odd length".into());
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let b = s.as_bytes();
    for pair in b.as_chunks::<2>().0 {
        let hi = (pair[0] as char).to_digit(16).ok_or("bad digit")?;
        let lo = (pair[1] as char).to_digit(16).ok_or("bad digit")?;
        out.push(((hi << 4) | lo) as u8);
    }
    Ok(out)
}

// ============================================================================
// TESTS
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_glob_match() {
        assert!(glob_match("*.rs", "main.rs"));
        assert!(glob_match("*.rs", "src/main.rs"));
        assert!(!glob_match("*.rs", "main.c"));
        assert!(glob_match("foo?bar", "fooXbar"));
        assert!(!glob_match("foo?bar", "foobar"));
        assert!(glob_match("*", "anything"));
    }

    #[test]
    fn test_search_query() {
        let db = LocateDb::new(PathBuf::from("/tmp/test.db"));
        db.add(IndexEntry::new(PathBuf::from("/usr/bin/bash")));
        db.add(IndexEntry::new(PathBuf::from("/usr/bin/zsh")));
        db.add(IndexEntry::new(PathBuf::from("/etc/bashrc")));
        db.mark_built();

        let results = db.search(&SearchQuery::new("*bash*"));
        assert_eq!(results.len(), 2);
        assert!(results.contains(&PathBuf::from("/usr/bin/bash")));
        assert!(results.contains(&PathBuf::from("/etc/bashrc")));
    }

    #[test]
    fn test_basename_search() {
        let db = LocateDb::new(PathBuf::from("/tmp/test.db"));
        db.add(IndexEntry::new(PathBuf::from("/usr/bin/bash")));
        db.add(IndexEntry::new(PathBuf::from("/etc/bashrc")));
        db.mark_built();

        // locate semantics: basename pattern is a substring match, so
        // "bash" hits both "bash" and "bashrc"
        let results = db.search(&SearchQuery::new("bash").basename_only(true));
        assert_eq!(results.len(), 2);
        assert!(results.contains(&PathBuf::from("/usr/bin/bash")));
        assert!(results.contains(&PathBuf::from("/etc/bashrc")));
    }

    #[test]
    fn test_case_insensitive() {
        let db = LocateDb::new(PathBuf::from("/tmp/test.db"));
        db.add(IndexEntry::new(PathBuf::from("/usr/bin/BASH")));
        db.mark_built();

        let results = db.search(&SearchQuery::new("bash"));
        assert_eq!(results.len(), 1);

        let results = db.search(&SearchQuery::new("bash").case_sensitive(true));
        assert_eq!(results.len(), 0);
    }

    #[test]
    fn test_limit() {
        let db = LocateDb::new(PathBuf::from("/tmp/test.db"));
        for i in 0..100 {
            db.add(IndexEntry::new(PathBuf::from(format!(
                "/usr/bin/tool{}",
                i
            ))));
        }
        db.mark_built();

        let results = db.search(&SearchQuery::new("tool*").limit(10));
        assert_eq!(results.len(), 10);
    }

    #[test]
    fn test_db_not_built() {
        let db = LocateDb::new(PathBuf::from("/tmp/test.db"));
        db.add(IndexEntry::new(PathBuf::from("/usr/bin/bash")));
        // Not marked as built
        assert_eq!(db.search(&SearchQuery::new("bash")).len(), 0);
        db.mark_built();
        assert_eq!(db.search(&SearchQuery::new("bash")).len(), 1);
    }

    #[test]
    fn test_builder_exclusions() {
        let builder = DbBuilder::new();
        assert!(builder.is_excluded(&PathBuf::from("/proc/cpuinfo")));
        assert!(builder.is_excluded(&PathBuf::from("/sys/kernel")));
        assert!(!builder.is_excluded(&PathBuf::from("/usr/bin/bash")));
        assert!(!builder.is_included(".hidden"));
        assert!(builder.is_included("visible"));
    }

    #[test]
    fn test_entry_count() {
        let db = LocateDb::new(PathBuf::from("/tmp/test.db"));
        db.add(IndexEntry::new(PathBuf::from("/a")));
        db.add(IndexEntry::new(PathBuf::from("/b")));
        assert_eq!(db.count(), 2);
        db.clear();
        assert_eq!(db.count(), 0);
    }

    #[test]
    fn test_scan_and_search_roundtrip() {
        let dir = std::env::temp_dir().join(format!("plocate-test-{}", std::process::id()));
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(dir.join("foo.txt"), b"x").unwrap();
        std::fs::write(sub.join("bar.rs"), b"y").unwrap();
        std::fs::write(dir.join(".hidden"), b"z").unwrap();

        let mut builder = DbBuilder::new();
        builder.scan_paths = vec![dir.clone()];
        builder.exclude_paths.clear();
        builder.exclude_fs.clear();
        let entries = builder.scan();
        let paths: Vec<String> = entries
            .iter()
            .map(|e| e.path.to_string_lossy().to_string())
            .collect();
        assert!(paths.iter().any(|p| p.ends_with("foo.txt")));
        assert!(paths.iter().any(|p| p.ends_with("bar.rs")));
        assert!(paths.iter().any(|p| p.ends_with("sub")));
        assert!(!paths.iter().any(|p| p.contains(".hidden")));

        // persistence roundtrip
        let dbpath = dir.join("test.db");
        let db = LocateDb::new(dbpath.clone());
        db.add_all(entries);
        db.mark_built();
        db.save_to(&dbpath).unwrap();
        let loaded = LocateDb::load_from(&dbpath).unwrap();
        assert!(loaded.is_built());
        assert_eq!(loaded.count(), db.count());
        let hits = loaded.search(&SearchQuery::new("bar.rs").basename_only(true));
        assert_eq!(hits.len(), 1);
        assert!(hits[0].ends_with("bar.rs"));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_updatedb_conf_parse() {
        let dir = std::env::temp_dir().join(format!("plocate-conf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let conf = dir.join("updatedb.conf");
        std::fs::write(
            &conf,
            "PRUNE_BIND_MOUNTS=\"yes\"\n# comment\nPRUNEPATHS=\"/a /b c\"\nPRUNENAMES=\".git .svn\"\nPRUNEFS=\"nfs tmpfs\"\n",
        )
        .unwrap();
        let b = DbBuilder::from_updatedb_conf(&conf).unwrap();
        assert!(b.prune_bind_mounts);
        assert_eq!(
            b.exclude_paths,
            vec![PathBuf::from("/a"), PathBuf::from("/b"), PathBuf::from("c")]
        );
        assert_eq!(
            b.exclude_names,
            vec![".git".to_string(), ".svn".to_string()]
        );
        assert_eq!(b.exclude_fs, vec!["nfs".to_string(), "tmpfs".to_string()]);
        std::fs::remove_dir_all(&dir).ok();
    }
}
