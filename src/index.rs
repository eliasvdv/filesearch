//! Whole-filesystem index kept in memory: every entry stores its name and a
//! link to its parent, so ~1M paths fit in a few tens of MB and a full
//! substring scan over all names takes a few milliseconds.

use memchr::memmem::Finder;
use rayon::prelude::*;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const FLAG_DIR: u8 = 1;
/// Inside a hidden folder, a cache, or a build/dependency folder.
pub const FLAG_CLUTTER: u8 = 2;
/// Outside the home folder and removable drives: /usr, /etc, /var, ...
pub const FLAG_SYSTEM: u8 = 4;

const NO_PARENT: u32 = u32::MAX;

/// Folders that are never indexed: virtual filesystems, btrfs snapshots
/// (a full copy of everything), and portals that can hang when read.
const SKIP_ABSOLUTE: &[&str] = &["/proc", "/sys", "/dev", "/run", "/.snapshots", "/var/lib/snapper", "/lost+found"];
/// Mount points under the skipped /run that hold real user files.
const EXTRA_ROOTS: &[&str] = &["/run/media"];
const SKIP_NAMES: &[&str] = &[".snapshots"];
const CLUTTER_NAMES: &[&str] = &["node_modules", "target", "__pycache__", "site-packages", "venv"];

#[derive(Clone, Copy)]
struct Entry {
    parent: u32,
    name_off: u32,
    name_len: u16,
    depth: u8,
    flags: u8,
}

pub struct Index {
    entries: Vec<Entry>,
    names: Vec<u8>,
    lower: Vec<u8>,
    pub built_at: Instant,
    pub build_ms: u128,
}

pub struct Hit {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
}

impl Index {
    pub fn empty() -> Self {
        Index { entries: Vec::new(), names: Vec::new(), lower: Vec::new(), built_at: Instant::now(), build_ms: 0 }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn build(home: &Path) -> Self {
        let start = Instant::now();
        let mut idx = Index::empty();
        idx.entries.reserve(1 << 20);
        idx.names.reserve(24 << 20);
        idx.add_root(Path::new("/"), home);
        for extra in EXTRA_ROOTS {
            let p = Path::new(extra);
            if p.is_dir() {
                idx.add_root(p, home);
            }
        }
        idx.lower = idx.names.to_ascii_lowercase();
        idx.entries.shrink_to_fit();
        idx.names.shrink_to_fit();
        idx.built_at = Instant::now();
        idx.build_ms = start.elapsed().as_millis();
        idx
    }

    fn push(&mut self, parent: u32, name: &[u8], depth: u8, flags: u8) -> u32 {
        let name = &name[..name.len().min(u16::MAX as usize)];
        let id = self.entries.len() as u32;
        self.entries.push(Entry { parent, name_off: self.names.len() as u32, name_len: name.len() as u16, depth, flags });
        self.names.extend_from_slice(name);
        id
    }

    fn add_root(&mut self, root: &Path, home: &Path) {
        use std::os::unix::ffi::OsStrExt;

        // The root itself is an entry ("/" has an empty name, others their full path)
        // so parent chains end in a real path prefix.
        let root_name: &[u8] = if root == Path::new("/") { b"" } else { root.as_os_str().as_bytes() };
        let root_flags = FLAG_DIR | if root.starts_with(home) || root.starts_with("/run/media") { 0 } else { FLAG_SYSTEM };
        let root_id = self.push(NO_PARENT, root_name, 0, root_flags);

        let walker = jwalk::WalkDir::new(root)
            .follow_links(false)
            .skip_hidden(false)
            .sort(false)
            .process_read_dir(move |_, dir, _, children| {
                children.retain(|c| match c {
                    Ok(e) => {
                        let full = dir.join(&e.file_name);
                        !(SKIP_ABSOLUTE.iter().any(|s| full == Path::new(s))
                            || SKIP_NAMES.iter().any(|s| e.file_name == *s))
                    }
                    Err(_) => false,
                });
            });

        // jwalk yields entries depth-first with each folder before its contents,
        // so a stack of the latest folder id per depth gives every parent.
        let mut stack: Vec<(u32, u8)> = vec![(root_id, root_flags)];
        for entry in walker.into_iter().skip(1).flatten() {
            let depth = entry.depth;
            if depth == 0 || depth > 250 {
                continue;
            }
            stack.truncate(depth);
            let Some(&(parent, parent_flags)) = stack.last() else { continue };
            let name = entry.file_name.as_bytes();
            let is_dir = entry.file_type.is_dir();

            let mut flags = parent_flags & (FLAG_CLUTTER | FLAG_SYSTEM);
            if depth == 1 && root == Path::new("/") {
                // Top level: only /home and /mnt count as personal space.
                flags = if name == b"home" || name == b"mnt" { 0 } else { FLAG_SYSTEM };
            }
            if name.first() == Some(&b'.') || CLUTTER_NAMES.iter().any(|c| c.as_bytes() == name) {
                flags |= FLAG_CLUTTER;
            }
            if is_dir {
                flags |= FLAG_DIR;
            }
            let id = self.push(parent, name, depth as u8, flags);
            if is_dir {
                stack.push((id, flags & !FLAG_DIR));
            }
        }
    }

    fn name(&self, i: usize) -> &[u8] {
        let e = &self.entries[i];
        &self.names[e.name_off as usize..e.name_off as usize + e.name_len as usize]
    }

    fn lower_name(&self, i: usize) -> &[u8] {
        let e = &self.entries[i];
        &self.lower[e.name_off as usize..e.name_off as usize + e.name_len as usize]
    }

    pub fn path(&self, i: usize) -> PathBuf {
        use std::os::unix::ffi::OsStrExt;
        let mut parts: Vec<&[u8]> = Vec::with_capacity(16);
        let mut cur = i as u32;
        while cur != NO_PARENT {
            parts.push(self.name(cur as usize));
            cur = self.entries[cur as usize].parent;
        }
        let mut out: Vec<u8> = Vec::with_capacity(128);
        for (n, part) in parts.iter().rev().enumerate() {
            if n > 0 && !out.ends_with(b"/") {
                out.push(b'/');
            }
            out.extend_from_slice(part);
        }
        if out.is_empty() {
            out.push(b'/');
        }
        PathBuf::from(std::ffi::OsStr::from_bytes(&out))
    }

    /// Every whitespace-separated word must appear in the name (case-insensitive).
    /// Best matches first: exact name, then prefix, then word start, then anywhere;
    /// personal files before hidden/cache files before system files.
    pub fn search(&self, query: &str, limit: usize) -> Vec<Hit> {
        let q = query.trim().to_lowercase();
        if q.is_empty() || self.entries.is_empty() {
            return Vec::new();
        }
        let words: Vec<&str> = q.split_whitespace().collect();
        let finders: Vec<Finder> = words.iter().map(|w| Finder::new(w.as_bytes())).collect();
        let whole = q.as_bytes();
        let first = words[0].as_bytes();

        let mut scored: Vec<(u32, u32)> = (0..self.entries.len())
            .into_par_iter()
            .with_min_len(4096)
            .filter_map(|i| {
                let name = self.lower_name(i);
                if name.len() < first.len() {
                    return None;
                }
                let mut first_pos = usize::MAX;
                for (n, f) in finders.iter().enumerate() {
                    let pos = f.find(name)?;
                    if n == 0 {
                        first_pos = pos;
                    }
                }
                let e = &self.entries[i];
                let rank: u32 = if name == whole {
                    0
                } else if name.starts_with(whole) || first_pos == 0 {
                    1
                } else if !name[first_pos - 1].is_ascii_alphanumeric() {
                    2
                } else {
                    3
                };
                let place: u32 = if e.flags & FLAG_CLUTTER != 0 {
                    1600
                } else if e.flags & FLAG_SYSTEM != 0 {
                    1000
                } else {
                    0
                };
                let score = rank * 1000 + place + (e.depth as u32).min(30) * 12 + (name.len() as u32).min(120);
                Some((score, i as u32))
            })
            .collect();

        if scored.len() > limit {
            scored.select_nth_unstable(limit);
            scored.truncate(limit);
        }
        scored.sort_unstable();
        scored
            .into_iter()
            .map(|(_, i)| {
                let i = i as usize;
                Hit {
                    path: self.path(i),
                    name: String::from_utf8_lossy(self.name(i)).into_owned(),
                    is_dir: self.entries[i].flags & FLAG_DIR != 0,
                }
            })
            .collect()
    }
}
