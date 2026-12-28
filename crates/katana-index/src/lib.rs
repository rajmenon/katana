//! In-memory filename index. Search never walks the tree.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum IndexError {
    #[error("privilege or journal lost; rebuild required")]
    NeedsRebuild,
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Msg(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileHit {
    pub name: String,
    pub path: String,
    pub score: f32,
    pub size: Option<u64>,
    pub is_dir: bool,
    pub type_name: String,
    /// Unix seconds, last write time. `None` when the index never saw it.
    pub modified: Option<u64>,
}

/// Explorer-style type column.
pub fn type_name_of(name: &str, is_dir: bool) -> String {
    if is_dir {
        return "File folder".into();
    }
    let ext = std::path::Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "" => "File".into(),
        "txt" => "Text Document".into(),
        "md" => "Markdown File".into(),
        "pdf" => "PDF File".into(),
        "doc" | "docx" => "Microsoft Word Document".into(),
        "xls" | "xlsx" => "Microsoft Excel Worksheet".into(),
        "ppt" | "pptx" => "Microsoft PowerPoint Presentation".into(),
        "jpg" | "jpeg" => "JPEG Image".into(),
        "png" => "PNG Image".into(),
        "gif" => "GIF Image".into(),
        "webp" => "WEBP Image".into(),
        "svg" => "SVG File".into(),
        "mp3" | "wav" | "flac" => "Audio".into(),
        "mp4" | "mkv" | "webm" => "Video".into(),
        "zip" | "7z" | "rar" => "Compressed Folder".into(),
        "exe" => "Application".into(),
        "dll" => "Application extension".into(),
        "rs" => "Rust Source".into(),
        "py" => "Python File".into(),
        "js" | "ts" => "JavaScript File".into(),
        "json" => "JSON File".into(),
        "toml" => "TOML File".into(),
        "html" | "htm" => "HTML File".into(),
        "css" => "CSS File".into(),
        other => format!("{} File", other.to_ascii_uppercase()),
    }
}

/// Last-write time as unix seconds, if the clock is after the epoch.
pub fn mtime_unix(meta: &std::fs::Metadata) -> Option<u64> {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
}

/// Explorer-like Date modified (`2026-09-02 13:04`), UTC.
pub fn format_mtime(unix_secs: u64) -> String {
    let days = unix_secs / 86400;
    let rem = unix_secs % 86400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    // Civil from days since 1970-01-01 (Howard Hinnant).
    let z = days as i64 + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02} {hour:02}:{min:02}")
}

pub fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    if bytes < 1024 {
        format!("{bytes} bytes")
    } else if (bytes as f64) < MB {
        format!("{:.1} KB", bytes as f64 / KB)
    } else if (bytes as f64) < GB {
        format!("{:.1} MB", bytes as f64 / MB)
    } else {
        format!("{:.2} GB", bytes as f64 / GB)
    }
}

/// Sentinel indicating a root node with no parent.
const NO_PARENT: u32 = u32::MAX;

/// Hot 8-byte name span scanned during search (L2/L3 cache friendly).
#[derive(Debug, Clone, Copy)]
struct NameSpan {
    off: u32,
    len: u16,
    flags: u16,
}

/// Cold 12-byte metadata touched only on path reconstruction or hit materialization.
#[derive(Debug, Clone, Copy)]
struct EntryMeta {
    parent: u32,
    modified: u32,
    size: u32,
}

const F_DIR: u16 = 1 << 0;
const F_SIZE: u16 = 1 << 1;
const F_MTIME: u16 = 1 << 2;
const F_DELETED: u16 = 1 << 3;
const F_INTERNAL: u16 = 1 << 4;
const F_CUSTOM_PATH: u16 = 1 << 5;
const F_SLASH: u16 = 1 << 6;
const F_SKIP_MASK: u16 = F_DELETED | F_INTERNAL;

/// Cap incremental candidate cache so broad 1-char queries don't retain large Vecs.
const MAX_CACHED_CANDIDATES: usize = 32_768;

#[derive(Debug, Default)]
struct SearchCache {
    generation: u64,
    query: String,
    candidates: Vec<u32>,
    truncated: bool,
}

/// Compact SoA parent-tree index: names live in a single UTF-8 arena; full paths
/// are reconstructed lazily via `meta[i].parent` only when needed.
#[derive(Debug, Default)]
pub struct NameIndex {
    names: Vec<u8>,
    name_spans: Vec<NameSpan>,
    meta: Vec<EntryMeta>,
    big_sizes: HashMap<u32, u64>,
    big_modified: HashMap<u32, u64>,
    custom_paths: HashMap<u32, Box<str>>,
    /// Lightweight `(parent_idx, seg, is_slash)` hash -> dir node index, populated
    /// only by explicit `insert_meta` calls (empty after `walk_roots`/`try_mft_volume`).
    dir_intern: HashMap<u64, u32>,
    live_count: usize,
    generation: u64,
    stale: bool,
    search_cache: Mutex<SearchCache>,
}

impl NameIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.live_count
    }

    pub fn is_empty(&self) -> bool {
        self.live_count == 0
    }

    pub fn mark_rebuild(&mut self) {
        self.stale = true;
    }

    pub fn needs_rebuild(&self) -> bool {
        self.stale
    }

    pub fn clear_rebuild(&mut self) {
        self.stale = false;
    }

    /// Record a journal wrap / lost privilege. Search still works but
    /// [`needs_rebuild`] is true so callers rescan instead of serving stale as live.
    pub fn on_journal_wrap(&mut self) {
        self.mark_rebuild();
    }

    /// Remove all entries residing inside skipped directories (`target`, `node_modules`,
    /// `.git`, `.fingerprint`, `go\pkg`, `Windows`, `AppData`, etc.) in O(N) time and
    /// compact the arena + hot/cold arrays so pruned subtrees consume zero memory.
    pub fn prune_skipped_subtrees(&mut self) {
        let n = self.name_spans.len();
        if n == 0 {
            return;
        }
        // 0 = unvisited, 1 = keep, 2 = prune, 3 = visiting (cycle guard)
        let mut state = vec![0u8; n];
        let mut stack: Vec<usize> = Vec::with_capacity(32);

        for i in 0..n {
            if state[i] != 0 {
                continue;
            }
            stack.clear();
            let mut cur = i;
            let result = loop {
                match state[cur] {
                    1 => break 1u8,
                    2 => break 2u8,
                    3 => break 1u8, // cycle guard
                    _ => {}
                }
                state[cur] = 3;
                stack.push(cur);

                let span = self.name_spans[cur];
                let parent = self.meta[cur].parent;
                let has_valid_parent =
                    parent != NO_PARENT && (parent as usize) < n && (parent as usize) != cur;

                if span.flags & F_DIR != 0 && span.flags & F_INTERNAL == 0 {
                    let parent_name = if has_valid_parent {
                        self.name_str(self.name_spans[parent as usize])
                    } else {
                        ""
                    };
                    let cur_name = self.name_str(span);
                    if skip_child_dir(parent_name, cur_name) {
                        break 2u8;
                    }
                }

                if !has_valid_parent {
                    break 1u8;
                }
                cur = parent as usize;
            };
            for &node in &stack {
                state[node] = result;
            }
        }

        if !state.contains(&2) {
            return;
        }

        // Compact kept nodes (state == 1 is closed under parent pointers).
        let kept_count = state.iter().filter(|&&s| s == 1).count();
        let mut old_to_new = vec![NO_PARENT; n];
        let mut new_names = Vec::with_capacity(self.names.len() / 2);
        let mut new_spans = Vec::with_capacity(kept_count);
        let mut new_meta = Vec::with_capacity(kept_count);
        let mut new_big_sizes = HashMap::new();
        let mut new_big_modified = HashMap::new();
        let mut new_custom_paths = HashMap::new();
        let mut new_live = 0usize;

        for old_i in 0..n {
            if state[old_i] != 1 {
                continue;
            }
            let span = self.name_spans[old_i];
            let new_idx = new_spans.len() as u32;
            old_to_new[old_i] = new_idx;

            let name_bytes = self.raw_name_bytes(span);
            let new_off = new_names.len() as u32;
            new_names.extend_from_slice(name_bytes);

            new_spans.push(NameSpan {
                off: new_off,
                len: name_bytes.len() as u16,
                flags: span.flags,
            });
            new_meta.push(self.meta[old_i]);

            let old_u32 = old_i as u32;
            if let Some(&sz) = self.big_sizes.get(&old_u32) {
                new_big_sizes.insert(new_idx, sz);
            }
            if let Some(&mt) = self.big_modified.get(&old_u32) {
                new_big_modified.insert(new_idx, mt);
            }
            if let Some(cp) = self.custom_paths.remove(&old_u32) {
                new_custom_paths.insert(new_idx, cp);
            }
            if span.flags & F_SKIP_MASK == 0 {
                new_live += 1;
            }
        }

        for m in &mut new_meta {
            if m.parent != NO_PARENT {
                let p = m.parent as usize;
                m.parent = old_to_new.get(p).copied().unwrap_or(NO_PARENT);
            }
        }

        self.names = new_names;
        self.name_spans = new_spans;
        self.meta = new_meta;
        self.big_sizes = new_big_sizes;
        self.big_modified = new_big_modified;
        self.custom_paths = new_custom_paths;
        self.dir_intern.clear();
        self.live_count = new_live;
        self.generation = self.generation.wrapping_add(1);
        self.shrink_to_fit();
    }

    /// Reclaim excess Vec/HashMap capacity after bulk indexing.
    pub fn shrink_to_fit(&mut self) {
        self.names.shrink_to_fit();
        self.name_spans.shrink_to_fit();
        self.meta.shrink_to_fit();
        self.big_sizes.shrink_to_fit();
        self.big_modified.shrink_to_fit();
        self.custom_paths.shrink_to_fit();
        self.dir_intern.shrink_to_fit();
    }

    /// Drop cached incremental search candidates to minimize idle memory.
    pub fn clear_search_cache(&self) {
        let mut cache = self.search_cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.query.clear();
        cache.query.shrink_to_fit();
        cache.candidates.clear();
        cache.candidates.shrink_to_fit();
        cache.truncated = false;
    }

    /// Tombstone all live entries matching `path` without invalidating parent indices.
    pub fn remove_path(&mut self, path: &str) {
        if path.is_empty() || self.live_count == 0 {
            return;
        }
        let target = path.as_bytes();
        let leaf = path_leaf_bytes(target);
        let mut scratch = Vec::new();
        let mut removed_any = false;

        for idx in 0..self.name_spans.len() {
            let span = self.name_spans[idx];
            if span.flags & F_SKIP_MASK != 0 {
                continue;
            }
            if span.flags & F_CUSTOM_PATH == 0 {
                if span.len as usize != leaf.len() {
                    continue;
                }
                if self.raw_name_bytes(span) != leaf {
                    continue;
                }
            }
            self.reconstruct_path_into(idx as u32, &mut scratch);
            if scratch.as_slice() == target {
                self.name_spans[idx].flags |= F_DELETED;
                self.live_count = self.live_count.saturating_sub(1);
                if span.flags & F_CUSTOM_PATH != 0 {
                    self.custom_paths.remove(&(idx as u32));
                }
                removed_any = true;
            }
        }
        if removed_any {
            self.generation = self.generation.wrapping_add(1);
        }
    }

    pub fn insert(&mut self, name: &str, path: &str) {
        self.insert_full(name, path, None, false);
    }

    pub fn insert_full(&mut self, name: &str, path: &str, size: Option<u64>, is_dir: bool) {
        self.insert_meta(name, path, size, is_dir, None);
    }

    pub fn insert_meta(
        &mut self,
        name: &str,
        path: &str,
        size: Option<u64>,
        is_dir: bool,
        modified: Option<u64>,
    ) {
        if name.is_empty() || path.is_empty() {
            return;
        }
        if let Some((parent_opt, is_slash)) = split_path_for_name(path, name) {
            let parent_idx = match parent_opt {
                Some(parent_dir) => self.ensure_dir_chain(parent_dir, is_slash),
                None => NO_PARENT,
            };
            // If inserting a live directory that already exists as an F_INTERNAL ancestor,
            // promote it in-place rather than duplicating its arena bytes.
            if is_dir {
                let key = dir_intern_key(parent_idx, name.as_bytes(), is_slash);
                if let Some(&existing) = self.dir_intern.get(&key) {
                    if let Some(span) = self.name_spans.get(existing as usize).copied() {
                        if span.flags & F_INTERNAL != 0
                            && span.flags & F_DELETED == 0
                            && self.meta[existing as usize].parent == parent_idx
                            && self.raw_name_bytes(span) == name.as_bytes()
                        {
                            let mut flags = (span.flags & !F_INTERNAL) | F_DIR;
                            let size_u32 = self.encode_size(existing, size, &mut flags);
                            let mod_u32 = self.encode_modified(existing, modified, &mut flags);
                            self.name_spans[existing as usize].flags = flags;
                            self.meta[existing as usize].size = size_u32;
                            self.meta[existing as usize].modified = mod_u32;
                            self.live_count += 1;
                            self.generation = self.generation.wrapping_add(1);
                            return;
                        }
                    }
                }
            }
            if let Some(idx) = self.push_node(
                name,
                parent_idx,
                size,
                is_dir,
                modified,
                false,
                is_slash,
                None,
            ) {
                if is_dir {
                    let key = dir_intern_key(parent_idx, name.as_bytes(), is_slash);
                    self.dir_intern.insert(key, idx);
                }
            }
        } else {
            self.push_node(
                name,
                NO_PARENT,
                size,
                is_dir,
                modified,
                false,
                false,
                Some(path),
            );
        }
    }

    fn encode_size(&mut self, idx: u32, size: Option<u64>, flags: &mut u16) -> u32 {
        match size {
            Some(s) => {
                *flags |= F_SIZE;
                if s < u32::MAX as u64 {
                    s as u32
                } else {
                    self.big_sizes.insert(idx, s);
                    u32::MAX
                }
            }
            None => 0,
        }
    }

    fn encode_modified(&mut self, idx: u32, modified: Option<u64>, flags: &mut u16) -> u32 {
        match modified {
            Some(m) => {
                *flags |= F_MTIME;
                if m < u32::MAX as u64 {
                    m as u32
                } else {
                    self.big_modified.insert(idx, m);
                    u32::MAX
                }
            }
            None => 0,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_node(
        &mut self,
        name: &str,
        parent: u32,
        size: Option<u64>,
        is_dir: bool,
        modified: Option<u64>,
        internal: bool,
        is_slash: bool,
        custom_path: Option<&str>,
    ) -> Option<u32> {
        if self.name_spans.len() >= NO_PARENT as usize {
            return None;
        }
        let clamped = clamp_utf8(name, u16::MAX as usize);
        let name_b = clamped.as_bytes();
        let name_off = u32::try_from(self.names.len()).ok()?;
        self.names.extend_from_slice(name_b);

        let idx = self.name_spans.len() as u32;
        let mut flags = 0u16;
        if is_dir {
            flags |= F_DIR;
        }
        if internal {
            flags |= F_INTERNAL;
        }
        if is_slash {
            flags |= F_SLASH;
        }
        if let Some(cp) = custom_path {
            flags |= F_CUSTOM_PATH;
            self.custom_paths.insert(idx, cp.into());
        }
        let size_u32 = self.encode_size(idx, size, &mut flags);
        let mod_u32 = self.encode_modified(idx, modified, &mut flags);

        self.name_spans.push(NameSpan {
            off: name_off,
            len: name_b.len() as u16,
            flags,
        });
        self.meta.push(EntryMeta {
            parent,
            modified: mod_u32,
            size: size_u32,
        });
        if !internal {
            self.live_count += 1;
            self.generation = self.generation.wrapping_add(1);
        }
        Some(idx)
    }

    /// Ensure all directory ancestors in `dir_path` exist as parent nodes and return the leaf index.
    fn ensure_dir_chain(&mut self, dir_path: &str, is_slash: bool) -> u32 {
        let sep = if is_slash { '/' } else { '\\' };
        let (parent_idx, seg) = if is_root_segment(dir_path, is_slash) {
            (NO_PARENT, dir_path)
        } else if let Some(pos) = dir_path.rfind(sep) {
            let gp = self.ensure_dir_chain(&dir_path[..pos], is_slash);
            (gp, &dir_path[pos + 1..])
        } else {
            (NO_PARENT, dir_path)
        };

        let key = dir_intern_key(parent_idx, seg.as_bytes(), is_slash);
        if let Some(&existing) = self.dir_intern.get(&key) {
            if let Some(span) = self.name_spans.get(existing as usize).copied() {
                if self.meta[existing as usize].parent == parent_idx
                    && self.raw_name_bytes(span) == seg.as_bytes()
                    && (span.flags & F_SLASH != 0) == is_slash
                {
                    return existing;
                }
            }
        }
        let idx = self
            .push_node(seg, parent_idx, None, true, None, true, is_slash, None)
            .unwrap_or(NO_PARENT);
        if idx != NO_PARENT {
            self.dir_intern.insert(key, idx);
        }
        idx
    }

    #[inline]
    fn raw_name_bytes(&self, span: NameSpan) -> &[u8] {
        let s = span.off as usize;
        let e = s + span.len as usize;
        self.names.get(s..e).unwrap_or(&[])
    }

    #[inline]
    fn name_str(&self, span: NameSpan) -> &str {
        std::str::from_utf8(self.raw_name_bytes(span)).unwrap_or("")
    }

    fn reconstruct_path_into(&self, idx: u32, out: &mut Vec<u8>) {
        out.clear();
        let Some(&span) = self.name_spans.get(idx as usize) else {
            return;
        };
        if span.flags & F_CUSTOM_PATH != 0 {
            if let Some(p) = self.custom_paths.get(&idx) {
                out.extend_from_slice(p.as_bytes());
            }
            return;
        }
        let sep = if span.flags & F_SLASH != 0 { b'/' } else { b'\\' };
        let mut chain = [0u32; 128];
        let mut depth = 0usize;
        let mut cur = idx;
        while cur != NO_PARENT && depth < chain.len() {
            let Some(m) = self.meta.get(cur as usize) else {
                break;
            };
            chain[depth] = cur;
            depth += 1;
            let next = m.parent;
            if next == cur {
                break;
            }
            cur = next;
        }
        for k in (0..depth).rev() {
            let node_idx = chain[k] as usize;
            let s = self.name_spans[node_idx];
            if k + 1 < depth {
                out.push(sep);
            }
            out.extend_from_slice(self.raw_name_bytes(s));
        }
    }

    fn reconstruct_path_string(&self, idx: u32, scratch: &mut Vec<u8>) -> String {
        self.reconstruct_path_into(idx, scratch);
        String::from_utf8_lossy(scratch).into_owned()
    }

    fn size_at(&self, idx: u32, span: NameSpan) -> Option<u64> {
        if span.flags & F_SIZE == 0 {
            return None;
        }
        let s = self.meta[idx as usize].size;
        if s != u32::MAX {
            Some(s as u64)
        } else {
            self.big_sizes
                .get(&idx)
                .copied()
                .or(Some(u32::MAX as u64))
        }
    }

    fn modified_at(&self, idx: u32, span: NameSpan) -> Option<u64> {
        if span.flags & F_MTIME == 0 {
            return None;
        }
        let m = self.meta[idx as usize].modified;
        if m != u32::MAX {
            Some(m as u64)
        } else {
            self.big_modified
                .get(&idx)
                .copied()
                .or(Some(u32::MAX as u64))
        }
    }

    fn to_hit(&self, idx: u32, score: f32, scratch: &mut Vec<u8>) -> Option<FileHit> {
        let span = *self.name_spans.get(idx as usize)?;
        let name = self.name_str(span).to_string();
        let is_dir = span.flags & F_DIR != 0;
        let size = self.size_at(idx, span);
        let modified = self.modified_at(idx, span);
        let path = self.reconstruct_path_string(idx, scratch);
        Some(FileHit {
            type_name: type_name_of(&name, is_dir),
            name,
            path,
            score,
            size,
            is_dir,
            modified,
        })
    }

    /// Search names (and paths for glob/regex or path-separator queries). Never walks the tree.
    /// Only the top `limit` hits are materialized — 1-char queries must not allocate a hit per file.
    pub fn search(&self, query: &str, limit: usize) -> Vec<FileHit> {
        let q = query.trim();
        if q.is_empty() || limit == 0 || self.live_count == 0 {
            return Vec::new();
        }
        match parse_file_query(q) {
            FileQuery::Fuzzy(needle) => self.search_fuzzy(&needle, limit),
            FileQuery::Wildcard(pat) => self.search_wildcard(&pat, limit),
            FileQuery::Regex(pat) => self.search_regex(&pat, limit),
        }
    }

    fn search_fuzzy(&self, needle: &str, limit: usize) -> Vec<FileHit> {
        let nl = needle.to_ascii_lowercase();
        let nl_bytes = nl.as_bytes();
        if nl_bytes.is_empty() {
            return Vec::new();
        }
        let has_sep = nl_bytes.contains(&b'\\') || nl_bytes.contains(&b'/');
        if has_sep {
            return self.search_fuzzy_path(nl_bytes, limit);
        }

        let stem = launch_stem(&nl);
        let min_len = stem.map_or(nl_bytes.len(), |s| s.len().min(nl_bytes.len()));
        let mut heap: BinaryHeap<Reverse<(RankKey, u32)>> =
            BinaryHeap::with_capacity(limit.min(64));

        let mut cache = self.search_cache.lock().unwrap_or_else(|e| e.into_inner());
        let can_narrow = cache.generation == self.generation
            && !cache.truncated
            && !cache.query.is_empty()
            && contains_bytes(nl_bytes, cache.query.as_bytes())
            && match stem {
                None => true,
                Some(s) => contains_bytes(s, cache.query.as_bytes()),
            };

        let spans = self.name_spans.as_slice();
        let names = self.names.as_slice();

        if can_narrow {
            let same_query = cache.query.as_bytes() == nl_bytes;
            if same_query {
                for &idx in &cache.candidates {
                    let span = spans[idx as usize];
                    if span.flags & F_SKIP_MASK != 0 || (span.len as usize) < min_len {
                        continue;
                    }
                    let off = span.off as usize;
                    let name = &names[off..off + span.len as usize];
                    if let Some(score) = score_name_with_stem(name, nl_bytes, stem) {
                        push_heap(&mut heap, limit, RankKey::new(score, span), idx);
                    }
                }
            } else {
                let mut write = 0usize;
                for read in 0..cache.candidates.len() {
                    let idx = cache.candidates[read];
                    let span = spans[idx as usize];
                    if span.flags & F_SKIP_MASK != 0 || (span.len as usize) < min_len {
                        continue;
                    }
                    let off = span.off as usize;
                    let name = &names[off..off + span.len as usize];
                    if let Some(score) = score_name_with_stem(name, nl_bytes, stem) {
                        cache.candidates[write] = idx;
                        write += 1;
                        push_heap(&mut heap, limit, RankKey::new(score, span), idx);
                    }
                }
                cache.candidates.truncate(write);
                cache.query.clear();
                cache.query.push_str(&nl);
            }
        } else {
            cache.candidates.clear();
            cache.truncated = false;
            cache.generation = self.generation;
            cache.query.clear();
            cache.query.push_str(&nl);

            for (i, &span) in spans.iter().enumerate() {
                if span.flags & F_SKIP_MASK != 0 || (span.len as usize) < min_len {
                    continue;
                }
                let off = span.off as usize;
                let name = &names[off..off + span.len as usize];
                if let Some(score) = score_name_with_stem(name, nl_bytes, stem) {
                    let idx = i as u32;
                    push_heap(&mut heap, limit, RankKey::new(score, span), idx);
                    if !cache.truncated {
                        if cache.candidates.len() < MAX_CACHED_CANDIDATES {
                            cache.candidates.push(idx);
                        } else {
                            cache.truncated = true;
                            cache.candidates.clear();
                            cache.candidates.shrink_to_fit();
                        }
                    }
                }
            }
        }
        drop(cache);

        let mut ranked: Vec<(RankKey, u32)> = heap.into_iter().map(|Reverse(v)| v).collect();
        ranked.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| {
                    let na = self.raw_name_bytes(spans[a.1 as usize]);
                    let nb = self.raw_name_bytes(spans[b.1 as usize]);
                    cmp_ignore_ascii(na, nb)
                })
                .then_with(|| a.1.cmp(&b.1))
        });
        let mut seen = HashSet::with_capacity(ranked.len());
        let mut scratch = Vec::with_capacity(128);
        ranked
            .into_iter()
            .filter_map(|(rk, idx)| self.to_hit(idx, rk.score as f32 / 10_000.0, &mut scratch))
            .filter(|h| seen.insert(dedupe_path(&h.path)))
            .collect()
    }

    fn search_fuzzy_path(&self, needle_lower: &[u8], limit: usize) -> Vec<FileHit> {
        let mut scratch = Vec::with_capacity(128);
        let mut seen = HashSet::with_capacity(limit.min(64));
        let mut out = Vec::with_capacity(limit.min(64));
        for (i, &span) in self.name_spans.iter().enumerate() {
            if span.flags & F_SKIP_MASK != 0 {
                continue;
            }
            self.reconstruct_path_into(i as u32, &mut scratch);
            if contains_ignore_ascii_path(&scratch, needle_lower) {
                let path = String::from_utf8_lossy(&scratch).into_owned();
                if seen.insert(dedupe_path(&path)) {
                    let name = self.name_str(span).to_string();
                    let is_dir = span.flags & F_DIR != 0;
                    out.push(FileHit {
                        type_name: type_name_of(&name, is_dir),
                        name,
                        path,
                        score: 0.84,
                        size: self.size_at(i as u32, span),
                        is_dir,
                        modified: self.modified_at(i as u32, span),
                    });
                    if out.len() >= limit {
                        break;
                    }
                }
            }
        }
        out
    }

    fn search_wildcard(&self, pat: &str, limit: usize) -> Vec<FileHit> {
        let pat_lower = normalize_wildcard_pattern(pat);
        let plan = compile_wildcard(&pat_lower);
        let pat_has_sep = pat_lower.contains(&b'\\') || pat_lower.contains(&b'/');

        let spans = self.name_spans.as_slice();
        let names = self.names.as_slice();
        let mut scratch = Vec::with_capacity(128);
        let mut seen = HashSet::with_capacity(limit.min(64));
        let mut out = Vec::with_capacity(limit.min(64));
        let mut matched_in_pass1 = HashSet::new();

        // Pass 1: fast name-only scan over hot 8-byte NameSpan array (score 1.0).
        // Early-exit as soon as `limit` unique name hits are collected.
        if !pat_has_sep {
            let min_len = plan.min_len();
            for (i, &span) in spans.iter().enumerate() {
                if span.flags & F_SKIP_MASK != 0 || (span.len as usize) < min_len {
                    continue;
                }
                let off = span.off as usize;
                let name = &names[off..off + span.len as usize];
                if plan.matches(name) {
                    if let Some(hit) = self.to_hit(i as u32, 1.0, &mut scratch) {
                        if seen.insert(dedupe_path(&hit.path)) {
                            matched_in_pass1.insert(i as u32);
                            out.push(hit);
                            if out.len() >= limit {
                                return out;
                            }
                        }
                    }
                }
            }
        }

        // Pass 2: path-matching fallback only if Pass 1 didn't fill `limit` (score 0.9,
        // preserving name-over-path ranking priority).
        let skip_non_custom_suffix = !pat_has_sep && matches!(plan, WildcardPlan::Suffix(_));
        let suffix_len = match plan {
            WildcardPlan::Suffix(s) => s.len(),
            _ => 0,
        };
        let path_score = if pat_has_sep { 1.0 } else { 0.9 };

        for (i, &span) in spans.iter().enumerate() {
            if span.flags & F_SKIP_MASK != 0 {
                continue;
            }
            let idx = i as u32;
            if matched_in_pass1.contains(&idx) {
                continue;
            }
            // For `*.ext` without separators, a normal `<parent>\<name>` path cannot end
            // with `suffix` if `name` (with len >= suffix.len()) didn't already end with it.
            if skip_non_custom_suffix
                && span.flags & F_CUSTOM_PATH == 0
                && (span.len as usize) >= suffix_len
            {
                continue;
            }
            self.reconstruct_path_into(idx, &mut scratch);
            if plan.matches(&scratch) {
                let path = String::from_utf8_lossy(&scratch).into_owned();
                if seen.insert(dedupe_path(&path)) {
                    let name = self.name_str(span).to_string();
                    let is_dir = span.flags & F_DIR != 0;
                    out.push(FileHit {
                        type_name: type_name_of(&name, is_dir),
                        name,
                        path,
                        score: path_score,
                        size: self.size_at(idx, span),
                        is_dir,
                        modified: self.modified_at(idx, span),
                    });
                    if out.len() >= limit {
                        break;
                    }
                }
            }
        }
        out
    }

    fn search_regex(&self, pat: &str, limit: usize) -> Vec<FileHit> {
        let Ok(re) = regex::bytes::RegexBuilder::new(pat)
            .case_insensitive(true)
            .build()
        else {
            return Vec::new();
        };

        let spans = self.name_spans.as_slice();
        let names = self.names.as_slice();
        let mut scratch = Vec::with_capacity(128);
        let mut seen = HashSet::with_capacity(limit.min(64));
        let mut out = Vec::with_capacity(limit.min(64));
        let mut matched_in_pass1 = HashSet::new();

        // Pass 1: name-only regex scan (zero UTF-8 re-validation, early-exit at `limit`).
        for (i, &span) in spans.iter().enumerate() {
            if span.flags & F_SKIP_MASK != 0 {
                continue;
            }
            let off = span.off as usize;
            let name = &names[off..off + span.len as usize];
            if re.is_match(name) {
                if let Some(hit) = self.to_hit(i as u32, 1.0, &mut scratch) {
                    if seen.insert(dedupe_path(&hit.path)) {
                        matched_in_pass1.insert(i as u32);
                        out.push(hit);
                        if out.len() >= limit {
                            return out;
                        }
                    }
                }
            }
        }

        // Pass 2: full-path fallback if fewer than `limit` name hits were found.
        for (i, &span) in spans.iter().enumerate() {
            if span.flags & F_SKIP_MASK != 0 {
                continue;
            }
            let idx = i as u32;
            if matched_in_pass1.contains(&idx) {
                continue;
            }
            self.reconstruct_path_into(idx, &mut scratch);
            if re.is_match(&scratch) {
                let path = String::from_utf8_lossy(&scratch).into_owned();
                if seen.insert(dedupe_path(&path)) {
                    let name = self.name_str(span).to_string();
                    let is_dir = span.flags & F_DIR != 0;
                    out.push(FileHit {
                        type_name: type_name_of(&name, is_dir),
                        name,
                        path,
                        score: 0.9,
                        size: self.size_at(idx, span),
                        is_dir,
                        modified: self.modified_at(idx, span),
                    });
                    if out.len() >= limit {
                        break;
                    }
                }
            }
        }
        out
    }
}

/// Higher `RankKey` = better match (breaks equal-tier ties by shorter name, then dir).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct RankKey {
    score: u32,
    inv_len: u16,
    is_dir: u8,
}

impl RankKey {
    #[inline]
    fn new(score: u32, span: NameSpan) -> Self {
        Self {
            score,
            inv_len: u16::MAX - span.len,
            is_dir: u8::from(span.flags & F_DIR != 0),
        }
    }
}

#[inline]
fn cmp_ignore_ascii(a: &[u8], b: &[u8]) -> std::cmp::Ordering {
    for (&ab, &bb) in a.iter().zip(b.iter()) {
        let ord = ab.to_ascii_lowercase().cmp(&bb.to_ascii_lowercase());
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
    }
    a.len().cmp(&b.len())
}

#[inline]
fn push_heap(heap: &mut BinaryHeap<Reverse<(RankKey, u32)>>, limit: usize, key: RankKey, idx: u32) {
    if heap.len() < limit {
        heap.push(Reverse((key, idx)));
    } else if let Some(Reverse((worst, _))) = heap.peek() {
        if key > *worst {
            heap.pop();
            heap.push(Reverse((key, idx)));
        }
    }
}

fn clamp_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn path_leaf_bytes(path: &[u8]) -> &[u8] {
    let mut i = path.len();
    while i > 0 {
        i -= 1;
        if path[i] == b'\\' || path[i] == b'/' {
            return &path[i + 1..];
        }
    }
    path
}

fn is_root_segment(dir_path: &str, is_slash: bool) -> bool {
    if is_slash {
        return dir_path.is_empty() || !dir_path.contains('/');
    }
    if dir_path.starts_with(r"\\?\") {
        return !dir_path[4..].contains('\\');
    }
    if dir_path.starts_with(r"\\") {
        return !dir_path[2..].contains('\\');
    }
    !dir_path.contains('\\')
}

/// Decompose `path` into `(Option<parent_dir>, is_slash)` iff `path` ends cleanly with `<sep><name>`.
fn split_path_for_name<'a>(path: &'a str, name: &str) -> Option<(Option<&'a str>, bool)> {
    if path == name {
        if !path.contains('\\') && !path.contains('/') {
            return Some((None, false));
        }
        return None;
    }
    if !path.ends_with(name) {
        return None;
    }
    let prefix_len = path.len() - name.len();
    if prefix_len == 0 {
        return None;
    }
    let is_slash = match path.as_bytes()[prefix_len - 1] {
        b'\\' => false,
        b'/' => true,
        _ => return None,
    };
    let parent = &path[..prefix_len - 1];
    if is_slash {
        if parent.contains('\\') || parent.ends_with('/') || parent.contains("//") {
            return None;
        }
    } else {
        if parent.contains('/') || parent.is_empty() || parent.ends_with('\\') {
            return None;
        }
        let check_body = if parent.starts_with(r"\\") {
            &parent[2..]
        } else {
            parent
        };
        if check_body.contains(r"\\") {
            return None;
        }
    }
    Some((Some(parent), is_slash))
}

/// 64-bit FNV-1a hash of `(parent_idx, seg, is_slash)` for compact `dir_intern` keys.
#[inline]
fn dir_intern_key(parent_idx: u32, seg: &[u8], is_slash: bool) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in &parent_idx.to_le_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h ^= is_slash as u64;
    h = h.wrapping_mul(0x0000_0100_0000_01b3);
    for &b in seg {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// `terminal.exe` → `terminal`, so a typed exe name still matches `WindowsTerminal.exe`.
fn launch_stem(needle_lower: &str) -> Option<&[u8]> {
    let stem = needle_lower
        .strip_suffix(".exe")
        .or_else(|| needle_lower.strip_suffix(".lnk"))?;
    if stem.len() < 2 || stem.len() == needle_lower.len() {
        None
    } else {
        Some(stem.as_bytes())
    }
}

#[inline]
fn score_name_with_stem(name: &[u8], needle_lower: &[u8], stem: Option<&[u8]>) -> Option<u32> {
    score_name_bytes(name, needle_lower).or_else(|| {
        stem.and_then(|s| score_name_bytes(name, s).map(|sc| sc * 97 / 100))
    })
}

/// Single-pass zero-alloc ASCII case-insensitive match returning scaled score key:
/// exact = 10_000 (1.0), exact stem (`name.ext`) = 9_800 (0.98),
/// prefix = 9_600 (0.96), substring = 8_400 (0.84).
#[inline]
fn score_name_bytes(hay: &[u8], needle_lower: &[u8]) -> Option<u32> {
    let nlen = needle_lower.len();
    let hlen = hay.len();
    if nlen == 0 || nlen > hlen {
        return None;
    }
    let first = needle_lower[0];
    let first_upper = if first.is_ascii_lowercase() {
        first - 32
    } else {
        first
    };
    let last_start = hlen - nlen;
    let mut pos = 0usize;
    while pos <= last_start {
        let b = hay[pos];
        if b == first || b == first_upper {
            let mut k = 1usize;
            while k < nlen {
                if hay[pos + k].to_ascii_lowercase() != needle_lower[k] {
                    break;
                }
                k += 1;
            }
            if k == nlen {
                return Some(if pos == 0 {
                    if hlen == nlen {
                        10_000
                    } else if hay[nlen] == b'.' {
                        9_800
                    } else {
                        9_600
                    }
                } else {
                    8_400
                });
            }
        }
        pos += 1;
    }
    None
}

#[inline]
fn contains_bytes(hay: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > hay.len() {
        return false;
    }
    let first = needle[0];
    let last_start = hay.len() - needle.len();
    let mut pos = 0usize;
    while pos <= last_start {
        if hay[pos] == first && &hay[pos..pos + needle.len()] == needle {
            return true;
        }
        pos += 1;
    }
    false
}

/// ASCII case-insensitive substring check treating `/` and `\` equivalently for path queries.
fn contains_ignore_ascii_path(hay: &[u8], needle_lower: &[u8]) -> bool {
    let nlen = needle_lower.len();
    if nlen == 0 {
        return true;
    }
    if nlen > hay.len() {
        return false;
    }
    let norm = |b: u8| -> u8 {
        if b == b'/' {
            b'\\'
        } else {
            b.to_ascii_lowercase()
        }
    };
    let first = norm(needle_lower[0]);
    let last_start = hay.len() - nlen;
    let mut pos = 0usize;
    while pos <= last_start {
        if norm(hay[pos]) == first {
            let mut k = 1usize;
            while k < nlen && norm(hay[pos + k]) == norm(needle_lower[k]) {
                k += 1;
            }
            if k == nlen {
                return true;
            }
        }
        pos += 1;
    }
    false
}

#[inline]
fn eq_ignore_ascii_lower(hay: &[u8], lower: &[u8]) -> bool {
    if hay.len() != lower.len() {
        return false;
    }
    for i in 0..hay.len() {
        if hay[i].to_ascii_lowercase() != lower[i] {
            return false;
        }
    }
    true
}

fn normalize_wildcard_pattern(pat: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(pat.len());
    let mut prev_star = false;
    for &b in pat.as_bytes() {
        if b == b'*' {
            if !prev_star {
                out.push(b'*');
                prev_star = true;
            }
        } else {
            out.push(b.to_ascii_lowercase());
            prev_star = false;
        }
    }
    out
}

enum WildcardPlan<'a> {
    Any,
    Exact(&'a [u8]),
    Suffix(&'a [u8]),
    Prefix(&'a [u8]),
    Contains(&'a [u8]),
    PrefixSuffix(&'a [u8], &'a [u8]),
    General(&'a [u8]),
}

fn compile_wildcard(pat_lower: &[u8]) -> WildcardPlan<'_> {
    if pat_lower == b"*" {
        return WildcardPlan::Any;
    }
    let has_q = pat_lower.contains(&b'?');
    if !has_q {
        let mut star_count = 0usize;
        let mut first_star = 0usize;
        for (i, &b) in pat_lower.iter().enumerate() {
            if b == b'*' {
                if star_count == 0 {
                    first_star = i;
                }
                star_count += 1;
            }
        }
        if star_count == 0 {
            return WildcardPlan::Exact(pat_lower);
        }
        if star_count == 1 {
            let prefix = &pat_lower[..first_star];
            let suffix = &pat_lower[first_star + 1..];
            return match (prefix.is_empty(), suffix.is_empty()) {
                (true, true) => WildcardPlan::Any,
                (true, false) => WildcardPlan::Suffix(suffix),
                (false, true) => WildcardPlan::Prefix(prefix),
                (false, false) => WildcardPlan::PrefixSuffix(prefix, suffix),
            };
        }
        if star_count == 2 && pat_lower.first() == Some(&b'*') && pat_lower.last() == Some(&b'*') {
            return WildcardPlan::Contains(&pat_lower[1..pat_lower.len() - 1]);
        }
    }
    WildcardPlan::General(pat_lower)
}

impl WildcardPlan<'_> {
    #[inline]
    fn min_len(&self) -> usize {
        match self {
            WildcardPlan::Any => 0,
            WildcardPlan::Exact(s)
            | WildcardPlan::Suffix(s)
            | WildcardPlan::Prefix(s)
            | WildcardPlan::Contains(s) => s.len(),
            WildcardPlan::PrefixSuffix(p, s) => p.len() + s.len(),
            WildcardPlan::General(pat) => pat.iter().filter(|&&b| b != b'*').count(),
        }
    }

    #[inline]
    fn matches(&self, text: &[u8]) -> bool {
        match self {
            WildcardPlan::Any => true,
            WildcardPlan::Exact(s) => eq_ignore_ascii_lower(text, s),
            WildcardPlan::Suffix(s) => {
                text.len() >= s.len() && eq_ignore_ascii_lower(&text[text.len() - s.len()..], s)
            }
            WildcardPlan::Prefix(p) => {
                text.len() >= p.len() && eq_ignore_ascii_lower(&text[..p.len()], p)
            }
            WildcardPlan::Contains(sub) => score_name_bytes(text, sub).is_some(),
            WildcardPlan::PrefixSuffix(p, s) => {
                text.len() >= p.len() + s.len()
                    && eq_ignore_ascii_lower(&text[text.len() - s.len()..], s)
                    && eq_ignore_ascii_lower(&text[..p.len()], p)
            }
            WildcardPlan::General(pat) => wildcard_bytes_lower_pat(pat, text),
        }
    }
}

fn dedupe_path(path: &str) -> String {
    let p = path.trim();
    let p = p.strip_prefix(r"\\?\").unwrap_or(p);
    let p = p.strip_prefix(r"\??\").unwrap_or(p);
    let mut s = String::with_capacity(p.len());
    for c in p.chars() {
        if c == '/' {
            s.push('\\');
        } else {
            s.extend(c.to_lowercase());
        }
    }
    while s.ends_with('\\') {
        s.pop();
    }
    s
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileQuery {
    Fuzzy(String),
    Wildcard(String),
    Regex(String),
}

/// `re:foo.*` or `/foo.*/` → regex; `*.pdf` / `inv?ice.*` → wildcard; else fuzzy.
pub fn parse_file_query(q: &str) -> FileQuery {
    let q = q.trim();
    if let Some(rest) = q.strip_prefix("re:") {
        return FileQuery::Regex(rest.to_string());
    }
    if q.len() >= 3 && q.starts_with('/') && q.ends_with('/') {
        return FileQuery::Regex(q[1..q.len() - 1].to_string());
    }
    if q.contains('*') || q.contains('?') {
        return FileQuery::Wildcard(q.to_string());
    }
    FileQuery::Fuzzy(q.to_string())
}

/// Zero-allocation ASCII case-insensitive wildcard match (`*` and `?`).
pub fn wildcard_match(pat: &str, text: &str) -> bool {
    let p = pat.as_bytes();
    let n = text.as_bytes();
    let (mut i, mut j) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while j < n.len() {
        if i < p.len()
            && (p[i] == b'?' || p[i].to_ascii_lowercase() == n[j].to_ascii_lowercase())
        {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == b'*' {
            star = Some((i, j));
            i += 1;
        } else if let Some((si, sj)) = star {
            i = si + 1;
            j = sj + 1;
            star = Some((si, j));
        } else {
            return false;
        }
    }
    while i < p.len() && p[i] == b'*' {
        i += 1;
    }
    i == p.len()
}

#[inline]
fn wildcard_bytes_lower_pat(p: &[u8], n: &[u8]) -> bool {
    let (mut i, mut j) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while j < n.len() {
        if i < p.len() && (p[i] == b'?' || p[i] == n[j].to_ascii_lowercase()) {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == b'*' {
            star = Some((i, j));
            i += 1;
        } else if let Some((si, sj)) = star {
            i = si + 1;
            j = sj + 1;
            star = Some((si, j));
        } else {
            return false;
        }
    }
    while i < p.len() && p[i] == b'*' {
        i += 1;
    }
    i == p.len()
}

/// One MFT record used to reconstruct parent paths (testable without NTFS).
#[derive(Debug, Clone)]
pub struct MftRow {
    pub fid: u64,
    pub parent_fid: u64,
    pub name: String,
    pub is_dir: bool,
}

/// Rebuild `C:\dir\file` parent-tree from FRN + parent FRN without allocating full path strings.
pub fn rebuild_paths(letter: char, rows: &[MftRow]) -> NameIndex {
    let mut idx = NameIndex::new();
    let total_name_bytes: usize = rows.iter().map(|r| r.name.len()).sum();
    idx.names.reserve(total_name_bytes + 2);
    idx.name_spans.reserve(rows.len() + 1);
    idx.meta.reserve(rows.len() + 1);

    let drive = format!("{letter}:");
    let drive_idx = idx
        .push_node(&drive, NO_PARENT, None, true, None, true, false, None)
        .unwrap_or(0);

    let mut dir_by_fid: HashMap<u64, u32> = HashMap::new();
    let mut pending_parents: Vec<(u32, u64)> = Vec::with_capacity(rows.len());

    for r in rows {
        if r.name.is_empty() {
            continue;
        }
        if r.name == "." {
            dir_by_fid.insert(r.fid, drive_idx);
            continue;
        }
        let Some(node_idx) = idx.push_node(
            &r.name,
            drive_idx,
            None,
            r.is_dir,
            None,
            false,
            false,
            None,
        ) else {
            break;
        };
        if r.is_dir {
            dir_by_fid.insert(r.fid, node_idx);
        }
        if r.parent_fid != 0 && r.parent_fid != r.fid {
            pending_parents.push((node_idx, r.parent_fid));
        }
    }

    for (node_idx, parent_fid) in pending_parents {
        if let Some(&parent_idx) = dir_by_fid.get(&parent_fid) {
            if parent_idx != node_idx {
                idx.meta[node_idx as usize].parent = parent_idx;
            }
        }
    }

    idx.shrink_to_fit();
    idx
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsnCursor {
    pub journal_id: u64,
    pub next_usn: i64,
}

/// Journal wrap or new journal id → must rebuild; never treat as live.
pub fn journal_needs_rebuild(cursor: &UsnCursor, journal_id: u64, first_usn: i64) -> bool {
    cursor.journal_id != 0 && (journal_id != cursor.journal_id || cursor.next_usn < first_usn)
}

/// Point the cursor at the live journal without enumerating history.
#[cfg(windows)]
pub fn open_usn_cursor(letter: char) -> Result<UsnCursor, IndexError> {
    use usn_journal_rs::volume::Volume;
    let volume = Volume::from_drive_letter(letter)
        .map_err(|e| IndexError::Msg(format!("volume {letter}: {e}")))?;
    let data = volume
        .journal()
        .query(false)
        .map_err(|e| IndexError::Msg(e.to_string()))?;
    Ok(UsnCursor {
        journal_id: data.journal_id,
        next_usn: data.next_usn,
    })
}

#[cfg(not(windows))]
pub fn open_usn_cursor(_letter: char) -> Result<UsnCursor, IndexError> {
    Err(IndexError::NeedsRebuild)
}

#[derive(Debug, Clone)]
pub enum UsnChange {
    Create { name: String, path: String },
    Delete { path: String },
    Rename { old_path: String, new_name: String, new_path: String },
}

impl NameIndex {
    pub fn apply_usn(&mut self, change: UsnChange) {
        match change {
            UsnChange::Create { name, path } => self.insert(&name, &path),
            UsnChange::Delete { path } => self.remove_path(&path),
            UsnChange::Rename {
                old_path,
                new_name,
                new_path,
            } => {
                self.remove_path(&old_path);
                self.insert(&new_name, &new_path);
            }
        }
    }
}

/// Build the live index: MFT+path walk, else user-folder walk.
pub fn build_live_index(user_roots: &[PathBuf]) -> NameIndex {
    build_live_index_with(user_roots, &IndexOptions::default())
}

/// Same as [`build_live_index`], using `opts` for the folder walk.
///
/// A successful NTFS MFT read still returns the volume (capped at two million
/// records) and does not apply `opts`. Without that privilege the walk is the
/// index, and it follows `opts` exactly.
pub fn build_live_index_with(user_roots: &[PathBuf], opts: &IndexOptions) -> NameIndex {
    let mut idx = {
        #[cfg(windows)]
        {
            if let Some(letter) = boot_drive_letter() {
                if let Ok(idx) = try_mft_volume(letter) {
                    idx
                } else {
                    walk_roots_with(user_roots, opts)
                }
            } else {
                walk_roots_with(user_roots, opts)
            }
        }
        #[cfg(not(windows))]
        {
            walk_roots_with(user_roots, opts)
        }
    };
    inject_folder_roots(&mut idx, user_roots);
    idx.shrink_to_fit();
    idx
}

fn inject_folder_roots(idx: &mut NameIndex, roots: &[PathBuf]) {
    for root in roots {
        if !root.is_dir() {
            continue;
        }
        if let Some(name) = root.file_name().and_then(|n| n.to_str()) {
            let modified = std::fs::metadata(root).ok().as_ref().and_then(mtime_unix);
            idx.insert_meta(name, &root.to_string_lossy(), None, true, modified);
        }
    }
}

fn boot_drive_letter() -> Option<char> {
    std::env::var("SystemDrive")
        .ok()
        .and_then(|s| s.chars().next())
        .map(|c| c.to_ascii_uppercase())
}

/// How deep [`walk_roots`] goes under each root. Overridable via settings.
pub const DEFAULT_INDEX_MAX_DEPTH: u8 = 24;

/// What the folder walk indexes. File extensions are never a filter.
///
/// `skip_dirs` is matched case-insensitively against directory names. A name
/// on that list is recorded, but the walk does not enter it. `target` is not
/// a default, so `target/release/*.exe` under an indexed root is searchable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexOptions {
    pub skip_dirs: Vec<String>,
    pub index_dotfiles: bool,
    pub max_depth: u8,
}

impl Default for IndexOptions {
    fn default() -> Self {
        Self {
            skip_dirs: default_index_skip_dirs(),
            index_dotfiles: true,
            max_depth: DEFAULT_INDEX_MAX_DEPTH,
        }
    }
}

/// Documented default exclusions for `/f`. Not `target`, `dist`, or `*.exe`.
pub fn default_index_skip_dirs() -> Vec<String> {
    [
        "node_modules",
        ".git",
        "AppData",
        "Windows",
        "$Recycle.Bin",
        "System Volume Information",
        "anaconda3",
        ".cargo",
        ".rustup",
        "__pycache__",
        ".venv",
        "venv",
        ".mypy_cache",
        ".next",
        ".cache",
        "coverage",
        ".tox",
        "site-packages",
        ".fingerprint",
        "deps",
        "incremental",
        "obj",
        ".gradle",
        ".gemini",
        ".codex",
        ".vscode",
        ".antigravity",
        ".cursor",
        ".grok",
        ".android",
        "caches",
        "Code Cache",
        "GPUCache",
        "__MACOSX",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

/// True when `name` is a directory the file walk should not enter.
pub fn dir_excluded(name: &str, skip_dirs: &[String]) -> bool {
    let name = name.trim();
    if name.is_empty() || name == "." || name == ".." {
        return false;
    }
    skip_dirs.iter().any(|s| {
        let s = s.trim();
        !s.is_empty() && s.eq_ignore_ascii_case(name)
    })
}

/// Drop a root whose files are already reached by walking an ancestor.
/// Home + Documents would otherwise index every document twice.
pub fn prepare_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
    prepare_roots_with(roots, &IndexOptions::default())
}

pub fn prepare_roots_with(roots: &[PathBuf], opts: &IndexOptions) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = roots.iter().filter(|p| p.is_dir()).cloned().collect();
    v.sort_by_key(|p| p.components().count());
    let mut kept: Vec<PathBuf> = Vec::new();
    for r in v {
        if kept.iter().any(|k| root_covered(k.as_path(), &r, opts)) {
            continue;
        }
        kept.push(r);
    }
    kept
}

fn root_covered(ancestor: &Path, child: &Path, opts: &IndexOptions) -> bool {
    let Ok(rel) = child.strip_prefix(ancestor) else {
        return false;
    };
    if rel.as_os_str().is_empty() {
        return false;
    }
    let comps: Vec<_> = rel.components().collect();
    // The ancestor walk stops after `max_depth`. A deeper extra root is not covered.
    if comps.is_empty() || comps.len() >= opts.max_depth as usize {
        return false;
    }
    let mut parent_name = ancestor
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    for c in &comps {
        let Some(name) = c.as_os_str().to_str() else {
            return false;
        };
        if skip_child_dir_with(parent_name, name, opts)
            || (!opts.index_dotfiles && name.starts_with('.'))
        {
            return false;
        }
        parent_name = name;
    }
    true
}

/// Walk `roots` once and fill an index. Subsequent search does not walk.
pub fn walk_roots(roots: &[PathBuf]) -> NameIndex {
    walk_roots_with(roots, &IndexOptions::default())
}

/// Walk `roots` with explicit exclusions, dotfile policy, and depth.
pub fn walk_roots_with(roots: &[PathBuf], opts: &IndexOptions) -> NameIndex {
    let mut idx = NameIndex::new();
    for root in prepare_roots_with(roots, opts) {
        let root_str = root.to_string_lossy();
        let trimmed = root_str.trim_end_matches(['\\', '/']);
        let is_slash = trimmed.contains('/') && !trimmed.contains('\\');
        let (root_idx, root_name) = if let Some(name) = root.file_name().and_then(|n| n.to_str()) {
            let modified = std::fs::metadata(&root).ok().as_ref().and_then(mtime_unix);
            let parent_idx = match split_path_for_name(trimmed, name) {
                Some((Some(parent_dir), slash)) => idx.ensure_dir_chain(parent_dir, slash),
                Some((None, _)) => NO_PARENT,
                None => NO_PARENT,
            };
            let custom = if split_path_for_name(trimmed, name).is_none() {
                Some(trimmed)
            } else {
                None
            };
            let node = idx
                .push_node(name, parent_idx, None, true, modified, false, is_slash, custom)
                .unwrap_or(NO_PARENT);
            (node, name.to_string())
        } else {
            let node = idx.ensure_dir_chain(trimmed, is_slash);
            (node, String::new())
        };
        if root_idx != NO_PARENT {
            walk_into_depth(&mut idx, &root, root_idx, &root_name, is_slash, 0, opts);
        }
    }
    idx.dir_intern.clear();
    idx.shrink_to_fit();
    idx
}

fn walk_into_depth(
    idx: &mut NameIndex,
    dir: &Path,
    parent_idx: u32,
    parent_name: &str,
    is_slash: bool,
    depth: u8,
    opts: &IndexOptions,
) {
    if depth > opts.max_depth {
        return;
    }
    let walker = match std::fs::read_dir(dir) {
        Ok(w) => w,
        Err(_) => return,
    };
    for ent in walker.flatten() {
        let raw_name = ent.file_name();
        let name = raw_name.to_string_lossy();
        if name.is_empty() || name == "." || name == ".." {
            continue;
        }
        if !opts.index_dotfiles && name.starts_with('.') {
            continue;
        }
        let meta = ent.metadata().ok();
        let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        let modified = meta.as_ref().and_then(mtime_unix);
        let size = meta.and_then(|m| if is_dir { None } else { Some(m.len()) });
        let Some(node_idx) =
            idx.push_node(&name, parent_idx, size, is_dir, modified, false, is_slash, None)
        else {
            continue;
        };
        if is_dir && !skip_child_dir_with(parent_name, &name, opts) {
            let child_path = ent.path();
            walk_into_depth(idx, &child_path, node_idx, &name, is_slash, depth + 1, opts);
        }
    }
}

fn skip_child_default(parent_name: &str, child_name: &str) -> bool {
    (parent_name.eq_ignore_ascii_case("go") && child_name.eq_ignore_ascii_case("pkg"))
        || ((parent_name.eq_ignore_ascii_case("debug")
            || parent_name.eq_ignore_ascii_case("release"))
            && child_name.eq_ignore_ascii_case("build"))
}

fn skip_child_dir_with(parent_name: &str, child_name: &str, opts: &IndexOptions) -> bool {
    if opts.skip_dirs.is_empty() {
        return false;
    }
    dir_excluded(child_name, &opts.skip_dirs) || skip_child_default(parent_name, child_name)
}

fn skip_child_dir(parent_name: &str, child_name: &str) -> bool {
    let defaults = default_index_skip_dirs();
    dir_excluded(child_name, &defaults) || skip_child_default(parent_name, child_name)
}

/// Directory names the program scanner does not enter (vendor trees and build
/// output). File search does not use this list; it uses [`IndexOptions`].
pub fn skip_dir(name: &str) -> bool {
    if name.starts_with('.') {
        return true;
    }
    const SKIP: &[&str] = &[
        "node_modules",
        "target",
        "obj",
        "incremental",
        "AppData",
        "Windows",
        "$Recycle.Bin",
        "System Volume Information",
        "anaconda3",
        "__pycache__",
        "venv",
        "dist",
        "coverage",
        "site-packages",
        "hf_voxtral_tmp",
        "mistral_common_tmp",
        "mistral_inference_tmp",
        "voxmlx_tmp",
        "caches",
        "Code Cache",
        "GPUCache",
        "__MACOSX",
    ];
    SKIP.iter().any(|s| name.eq_ignore_ascii_case(s))
}

/// Try NTFS MFT enumeration. On privilege failure the caller walks user folders.
/// Streams records directly into the compact parent-tree without allocating intermediate `MftRow` Strings.
#[cfg(windows)]
pub fn try_mft_volume(letter: char) -> Result<NameIndex, IndexError> {
    use usn_journal_rs::volume::Volume;
    let volume = Volume::from_drive_letter(letter)
        .map_err(|e| IndexError::Msg(format!("volume {letter}: {e}")))?;
    let mft = volume.mft();

    let mut idx = NameIndex::new();
    let drive = format!("{letter}:");
    let drive_idx = idx
        .push_node(&drive, NO_PARENT, None, true, None, true, false, None)
        .unwrap_or(0);

    let mut dir_by_fid: HashMap<u64, u32> = HashMap::new();
    let mut unresolved: Vec<(u32, u64)> = Vec::new();
    let mut count = 0usize;

    for rec in mft.iter() {
        match rec {
            Ok(entry) => {
                let name = entry.file_name.to_string_lossy();
                if name.is_empty() {
                    continue;
                }
                if name == "." {
                    dir_by_fid.insert(entry.fid, drive_idx);
                    continue;
                }
                let is_dir = entry.is_dir();
                let (parent_idx, resolved) =
                    if entry.parent_fid == 0 || entry.parent_fid == entry.fid {
                        (drive_idx, true)
                    } else if let Some(&p) = dir_by_fid.get(&entry.parent_fid) {
                        (p, true)
                    } else {
                        (drive_idx, false)
                    };
                let Some(node_idx) = idx.push_node(
                    &name,
                    parent_idx,
                    None,
                    is_dir,
                    None,
                    false,
                    false,
                    None,
                ) else {
                    break;
                };
                if is_dir {
                    dir_by_fid.insert(entry.fid, node_idx);
                }
                if !resolved {
                    unresolved.push((node_idx, entry.parent_fid));
                }
                count += 1;
                if count >= 2_000_000 {
                    break;
                }
            }
            Err(_) => {
                return Err(IndexError::NeedsRebuild);
            }
        }
    }

    for (node_idx, parent_fid) in unresolved {
        if let Some(&p) = dir_by_fid.get(&parent_fid) {
            if p != node_idx {
                idx.meta[node_idx as usize].parent = p;
            }
        }
    }
    drop(dir_by_fid);
    idx.prune_skipped_subtrees();
    idx.shrink_to_fit();
    Ok(idx)
}

#[cfg(not(windows))]
pub fn try_mft_volume(_letter: char) -> Result<NameIndex, IndexError> {
    Err(IndexError::NeedsRebuild)
}

/// One USN poll. On wrap/lost privilege marks `idx` stale and returns `NeedsRebuild`.
#[cfg(windows)]
pub fn poll_usn(
    letter: char,
    cursor: &mut UsnCursor,
    idx: &mut NameIndex,
) -> Result<u32, IndexError> {
    use usn_journal_rs::journal::EnumOptions;
    use usn_journal_rs::volume::Volume;
    let volume = Volume::from_drive_letter(letter)
        .map_err(|e| IndexError::Msg(format!("volume {letter}: {e}")))?;
    let journal = volume.journal();
    let data = journal
        .query(false)
        .map_err(|e| IndexError::Msg(e.to_string()))?;
    if journal_needs_rebuild(cursor, data.journal_id, data.first_usn) {
        idx.on_journal_wrap();
        return Err(IndexError::NeedsRebuild);
    }
    let opts = EnumOptions {
        start_usn: cursor.next_usn,
        ..EnumOptions::default()
    };
    let iter = journal
        .iter_with_options(opts)
        .map_err(|e| IndexError::Msg(e.to_string()))?;
    let mut n = 0u32;
    const CREATE: u32 = 0x0000_0100;
    const DELETE: u32 = 0x0000_0200;
    const RENAME_NEW: u32 = 0x0000_2000;
    for rec in iter {
        let entry = match rec {
            Ok(e) => e,
            Err(_) => {
                idx.on_journal_wrap();
                return Err(IndexError::NeedsRebuild);
            }
        };
        cursor.next_usn = entry.usn.saturating_add(1);
        let name = entry.file_name.to_string_lossy().into_owned();
        if name.is_empty() {
            continue;
        }
        let path = format!("{letter}:\\{name}");
        if entry.reason & DELETE != 0 {
            idx.apply_usn(UsnChange::Delete { path });
        } else if entry.reason & (CREATE | RENAME_NEW) != 0 {
            idx.apply_usn(UsnChange::Create { name, path });
        }
        n += 1;
        if n > 50_000 {
            break;
        }
    }
    cursor.journal_id = data.journal_id;
    if n <= 50_000 {
        cursor.next_usn = cursor.next_usn.max(data.next_usn);
    }
    Ok(n)
}

#[cfg(not(windows))]
pub fn poll_usn(
    _letter: char,
    _cursor: &mut UsnCursor,
    idx: &mut NameIndex,
) -> Result<u32, IndexError> {
    idx.on_journal_wrap();
    Err(IndexError::NeedsRebuild)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "katana-idx-{tag}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn compact_struct_sizes_are_optimal() {
        assert_eq!(std::mem::size_of::<NameSpan>(), 8);
        assert_eq!(std::mem::size_of::<EntryMeta>(), 12);
    }

    #[test]
    fn search_does_not_walk_and_finds_inserted_name() {
        let mut idx = NameIndex::new();
        idx.insert("invoice.pdf", r"C:\docs\invoice.pdf");
        idx.insert("notes.txt", r"C:\docs\notes.txt");
        idx.insert("InvoiceOld.doc", r"C:\docs\InvoiceOld.doc");
        assert_eq!(idx.len(), 3);
        let hits = idx.search("invoice", 10);
        assert!(
            hits.iter().any(|h| h.name == "invoice.pdf"),
            "shipped search must return inserted filename, got {hits:?}"
        );
        assert!(hits.iter().all(|h| h.path.contains("docs")));
    }

    #[test]
    fn journal_wrap_sets_rebuild_flag() {
        let mut idx = NameIndex::new();
        idx.insert("a.txt", r"C:\a.txt");
        assert!(!idx.needs_rebuild());
        idx.on_journal_wrap();
        assert!(idx.needs_rebuild());
        // still searchable, but not silently "fresh"
        assert_eq!(idx.search("a", 1)[0].name, "a.txt");
    }

    #[test]
    fn mft_rows_rebuild_parent_paths_not_bare_name() {
        let rows = vec![
            MftRow {
                fid: 5,
                parent_fid: 5,
                name: ".".into(),
                is_dir: true,
            },
            MftRow {
                fid: 10,
                parent_fid: 5,
                name: "Users".into(),
                is_dir: true,
            },
            MftRow {
                fid: 20,
                parent_fid: 10,
                name: "rajiv".into(),
                is_dir: true,
            },
            MftRow {
                fid: 30,
                parent_fid: 20,
                name: "invoice.pdf".into(),
                is_dir: false,
            },
        ];
        let idx = rebuild_paths('C', &rows);
        assert_eq!(idx.len(), 3);
        let hits = idx.search("invoice", 4);
        assert_eq!(hits[0].name, "invoice.pdf");
        assert_eq!(
            hits[0].path, r"C:\Users\rajiv\invoice.pdf",
            "must reconstruct parents, not C:\\invoice.pdf"
        );
    }

    #[test]
    fn usn_wrap_and_apply_create_delete() {
        let mut idx = NameIndex::new();
        idx.insert("a.txt", r"C:\a.txt");
        let cur = UsnCursor {
            journal_id: 1,
            next_usn: 100,
        };
        assert!(journal_needs_rebuild(&cur, 2, 100));
        assert!(journal_needs_rebuild(&cur, 1, 200));
        assert!(!journal_needs_rebuild(&cur, 1, 50));
        idx.apply_usn(UsnChange::Create {
            name: "b.txt".into(),
            path: r"C:\b.txt".into(),
        });
        assert!(idx.search("b", 2).iter().any(|h| h.path == r"C:\b.txt"));
        idx.apply_usn(UsnChange::Delete {
            path: r"C:\a.txt".into(),
        });
        assert!(idx.search("a", 2).is_empty());
        assert_eq!(idx.len(), 1);
        assert!(!journal_needs_rebuild(
            &UsnCursor {
                journal_id: 0,
                next_usn: 0
            },
            9,
            1
        ));
    }

    #[test]
    fn search_keeps_only_top_limit_without_losing_best() {
        let mut idx = NameIndex::new();
        for i in 0..400 {
            idx.insert(&format!("file{i:03}.txt"), &format!(r"C:\t\file{i:03}.txt"));
        }
        idx.insert("invoice.pdf", r"C:\docs\invoice.pdf");
        let hits = idx.search("invoice", 3);
        assert!(hits.len() <= 3);
        assert_eq!(hits[0].name, "invoice.pdf");
        assert!(skip_dir("node_modules") && skip_dir("target") && !skip_dir("Documents"));
    }

    #[test]
    fn wildcard_and_regex_and_type_size() {
        let mut idx = NameIndex::new();
        idx.insert_full("invoice.pdf", r"C:\docs\invoice.pdf", Some(2400), false);
        idx.insert_full("notes.txt", r"C:\docs\notes.txt", Some(80), false);
        idx.insert_full("Invoices", r"C:\docs\Invoices", None, true);
        assert_eq!(parse_file_query("*.pdf"), FileQuery::Wildcard("*.pdf".into()));
        assert_eq!(parse_file_query("re:inv.*"), FileQuery::Regex("inv.*".into()));
        assert_eq!(parse_file_query("/inv.*pdf/"), FileQuery::Regex("inv.*pdf".into()));
        let w = idx.search("*.pdf", 10);
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].name, "invoice.pdf");
        assert_eq!(w[0].type_name, "PDF File");
        assert_eq!(w[0].size, Some(2400));
        assert_eq!(format_size(2400), "2.3 KB");
        assert_eq!(format_mtime(0), "1970-01-01 00:00");
        assert_eq!(format_mtime(1_704_067_200), "2024-01-01 00:00");
        let r = idx.search("re:note.*", 10);
        assert_eq!(r[0].name, "notes.txt");
        assert!(wildcard_match("inv?ice.*", "invoice.pdf"));
        assert!(!wildcard_match("*.txt", "invoice.pdf"));
        let folder = idx.search("Invoices", 4);
        assert!(folder[0].is_dir);
        assert_eq!(folder[0].type_name, "File folder");
    }

    #[test]
    fn walk_roots_indexes_then_search_is_memory_only() {
        let dir = unique_temp_dir("memonly");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("alpha-widget.txt"), b"x").unwrap();
        let idx = walk_roots(&[dir.clone()]);
        // delete file so a walk would miss it — search must still hit the snapshot
        fs::remove_file(dir.join("alpha-widget.txt")).unwrap();
        let hits = idx.search("widget", 8);
        assert!(
            hits.iter().any(|h| h.name == "alpha-widget.txt"),
            "index must answer from memory, not re-walk; {hits:?}"
        );
        let dated = hits.iter().find(|h| h.name == "alpha-widget.txt").unwrap();
        assert!(dated.modified.is_some(), "walk must store last-write time");
        assert_eq!(
            dated.path,
            dir.join("alpha-widget.txt").to_string_lossy().as_ref()
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn duplicate_paths_collapse_and_nested_roots_walk_once() {
        let mut idx = NameIndex::new();
        idx.insert_meta("a.txt", r"C:\docs\a.txt", Some(3), false, Some(50));
        idx.insert_meta("a.txt", r"C:\docs\a.txt", Some(3), false, Some(50));
        let hits = idx.search("a.txt", 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].modified, Some(50));

        let parent = unique_temp_dir("roots");
        let child = parent.join("docs");
        fs::create_dir_all(&child).unwrap();
        fs::write(child.join("only-once.txt"), b"z").unwrap();
        let once = walk_roots(&[parent.clone()]);
        let both = walk_roots(&[parent.clone(), child.clone()]);
        assert_eq!(
            once.len(),
            both.len(),
            "Documents under Home must not be indexed twice"
        );
        let _ = fs::remove_dir_all(parent);
    }

    #[test]
    fn terminal_exe_matches_terminal_not_a_fuzzy_component() {
        let mut idx = NameIndex::new();
        idx.insert_meta(
            "JetBrains.ReSharper.Features.WinForms.Designer.External.Core.exe",
            r"C:\Program Files\JetBrains\resharper.exe",
            Some(215_000),
            false,
            Some(1_700_000_000),
        );
        idx.insert_meta(
            "WindowsTerminal.exe",
            r"C:\Program Files\Windows Terminal\WindowsTerminal.exe",
            Some(900_000),
            false,
            Some(1_700_000_100),
        );
        let hits = idx.search("terminal.exe", 8);
        assert!(
            hits.iter().any(|h| h.name == "WindowsTerminal.exe"),
            "{hits:?}"
        );
        assert!(
            hits.iter().all(|h| !h.name.contains("ReSharper")),
            "component exes must not match terminal.exe: {hits:?}"
        );
        assert_eq!(
            hits.iter()
                .find(|h| h.name == "WindowsTerminal.exe")
                .unwrap()
                .modified,
            Some(1_700_000_100)
        );
    }

    #[test]
    fn parent_tree_reconstructs_nested_deep_drive_unc_and_posix_paths() {
        let mut idx = NameIndex::new();
        idx.insert("rootfile.txt", r"C:\rootfile.txt");
        idx.insert("deep.rs", r"D:\a\b\c\d\e\f\g\h\deep.rs");
        idx.insert("share.doc", r"\\fileserver\team\reports\share.doc");
        idx.insert("unix.log", "/var/log/katana/unix.log");

        assert_eq!(idx.len(), 4);
        assert_eq!(idx.search("rootfile.txt", 4)[0].path, r"C:\rootfile.txt");
        assert_eq!(
            idx.search("deep.rs", 4)[0].path,
            r"D:\a\b\c\d\e\f\g\h\deep.rs"
        );
        assert_eq!(
            idx.search("share.doc", 4)[0].path,
            r"\\fileserver\team\reports\share.doc"
        );
        assert_eq!(idx.search("unix.log", 4)[0].path, "/var/log/katana/unix.log");
    }

    #[test]
    fn remove_path_tombstones_without_corrupting_children_or_siblings() {
        let mut idx = NameIndex::new();
        idx.insert_full("docs", r"C:\Users\rajiv\docs", None, true);
        idx.insert("child.pdf", r"C:\Users\rajiv\docs\child.pdf");
        idx.insert("sibling.txt", r"C:\Users\rajiv\docs\sibling.txt");
        assert_eq!(idx.len(), 3);

        // Delete parent dir: children must still reconstruct full path intact.
        idx.remove_path(r"C:\Users\rajiv\docs");
        assert_eq!(idx.len(), 2);
        assert!(idx.search("docs", 4).is_empty());
        let child = idx.search("child.pdf", 4);
        assert_eq!(child.len(), 1);
        assert_eq!(child[0].path, r"C:\Users\rajiv\docs\child.pdf");
        let sib = idx.search("sibling.txt", 4);
        assert_eq!(sib.len(), 1);
        assert_eq!(sib[0].path, r"C:\Users\rajiv\docs\sibling.txt");

        // Delete one child: sibling remains unaffected.
        idx.remove_path(r"C:\Users\rajiv\docs\child.pdf");
        assert_eq!(idx.len(), 1);
        assert!(idx.search("child.pdf", 4).is_empty());
        assert_eq!(
            idx.search("sibling.txt", 4)[0].path,
            r"C:\Users\rajiv\docs\sibling.txt"
        );
    }

    #[test]
    fn big_sizes_and_big_modified_overflow_maps_roundtrip() {
        let mut idx = NameIndex::new();
        let exact_u32_max = u32::MAX as u64;
        let five_gib: u64 = 5 * 1024 * 1024 * 1024;
        let far_future: u64 = (u32::MAX as u64) + 123_456;

        idx.insert_meta(
            "edge.bin",
            r"C:\big\edge.bin",
            Some(exact_u32_max),
            false,
            Some(1_700_000_000),
        );
        idx.insert_meta(
            "huge.iso",
            r"C:\big\huge.iso",
            Some(five_gib),
            false,
            Some(far_future),
        );

        let edge = idx.search("edge.bin", 2);
        assert_eq!(edge[0].size, Some(exact_u32_max));
        assert_eq!(edge[0].modified, Some(1_700_000_000));

        let huge = idx.search("huge.iso", 2);
        assert_eq!(huge[0].size, Some(five_gib));
        assert_eq!(huge[0].modified, Some(far_future));
    }

    #[test]
    fn skip_dir_skips_caches_and_go_pkg_children_but_preserves_explicit_root() {
        assert!(skip_dir(".git"));
        assert!(skip_dir(".gradle"));
        assert!(skip_dir(".vscode"));
        assert!(skip_dir("caches"));
        assert!(skip_dir("Code Cache"));
        assert!(skip_dir("GPUCache"));
        assert!(skip_dir("__MACOSX"));
        assert!(!skip_dir("pkg"));
        assert!(!skip_dir("Documents"));

        let root = unique_temp_dir("skip");
        let cache_dir = root.join(".gradle");
        let go_pkg = root.join("go").join("pkg");
        let normal = root.join("src");
        fs::create_dir_all(&cache_dir).unwrap();
        fs::create_dir_all(&go_pkg).unwrap();
        fs::create_dir_all(&normal).unwrap();
        fs::write(cache_dir.join("gradle_secret.txt"), b"1").unwrap();
        fs::write(go_pkg.join("go_mod_cache.go"), b"2").unwrap();
        fs::write(normal.join("visible.rs"), b"3").unwrap();

        // Walking `root` alone skips `.gradle` and `go\pkg`, keeps `src\visible.rs`.
        let idx = walk_roots(&[root.clone()]);
        assert!(idx.search("gradle_secret.txt", 4).is_empty());
        assert!(idx.search("go_mod_cache.go", 4).is_empty());
        assert_eq!(idx.search("visible.rs", 4).len(), 1);

        // Explicitly listing `.gradle` alongside `root` preserves it as a root!
        let with_explicit = walk_roots(&[root.clone(), cache_dir.clone()]);
        assert_eq!(with_explicit.search("gradle_secret.txt", 4).len(), 1);
        assert_eq!(with_explicit.search("visible.rs", 4).len(), 1);
        let _ = fs::remove_dir_all(root);
    }

    fn norm_path(p: &str) -> String {
        p.replace('\\', "/").to_ascii_lowercase()
    }

    fn scratch_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "katana-idx-{name}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Project tree the owner searches: css beside the crate, the binary under
    /// `target/release`, a dotfile, a dependency dir, and a file deeper than the
    /// old hard-coded walk cap.
    fn kestrel_tree() -> std::path::PathBuf {
        let root = scratch_dir("kestrel");
        let proj = root.join("kestrel");
        fs::create_dir_all(proj.join("target").join("release")).unwrap();
        fs::create_dir_all(proj.join("node_modules")).unwrap();
        fs::write(root.join("kestrel.css"), b"body{}").unwrap();
        fs::write(root.join("tool.exe"), b"MZ").unwrap();
        fs::write(proj.join("kestrel.css"), b"body{}").unwrap();
        fs::write(proj.join(".envrc"), b"export X=1").unwrap();
        fs::write(proj.join("node_modules").join("left.js"), b"module").unwrap();
        fs::create_dir_all(proj.join("keep-out")).unwrap();
        fs::write(proj.join("keep-out").join("secret.txt"), b"no").unwrap();
        fs::write(
            proj.join("target").join("release").join("kestrel.exe"),
            b"MZ",
        )
        .unwrap();
        let mut deep = root.join("deep");
        for i in 0..16 {
            deep.push(format!("d{i}"));
        }
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("deep.txt"), b"deep").unwrap();
        root
    }

    #[test]
    fn extension_query_ranks_exact_filename_when_present() {
        let mut idx = NameIndex::new();
        idx.insert("kestrel", r"C:\Users\rajiv\dev\kestrel");
        idx.insert("kestrel.css", r"C:\Users\rajiv\dev\kestrel\kestrel.css");
        idx.insert(
            "kestrel.exe",
            r"C:\Users\rajiv\dev\kestrel\target\release\kestrel.exe",
        );
        let hits = idx.search("kestrel.exe", 8);
        assert!(
            hits.iter().any(|h| h.name == "kestrel.exe"),
            "a dot in the query must not drop an exact filename: {hits:?}"
        );
        assert_eq!(hits[0].name, "kestrel.exe");
        assert_eq!(hits[0].score, 1.0);
    }

    #[test]
    fn indexed_root_search_finds_every_file_including_exe() {
        let root = kestrel_tree();
        let idx = walk_roots(std::slice::from_ref(&root));
        let exe = idx.search("kestrel.exe", 16);
        assert!(
            exe.iter().any(|h| {
                h.name == "kestrel.exe" && norm_path(&h.path).contains("target/release/kestrel.exe")
            }),
            "target/release/kestrel.exe must be findable under an indexed root: {exe:?}"
        );
        assert!(
            idx.search("tool.exe", 8).iter().any(|h| h.name == "tool.exe"),
            "an .exe next to other files must be indexed"
        );
        assert!(
            idx.search("kestrel.css", 8)
                .iter()
                .any(|h| h.name == "kestrel.css")
        );
        assert!(
            idx.search(".envrc", 8).iter().any(|h| h.name == ".envrc"),
            "dotfiles are indexed unless settings turn them off"
        );
        assert!(
            idx.search("deep.txt", 8).iter().any(|h| h.name == "deep.txt"),
            "a file nested past the old depth cap must still be indexed"
        );
        assert!(
            idx.search("left.js", 8)
                .iter()
                .all(|h| !h.path.contains("node_modules")),
            "node_modules stays out only as a documented default exclusion"
        );
        assert!(
            idx.search("secret.txt", 8).iter().any(|h| h.name == "secret.txt"),
            "a directory absent from the skip list must be indexed"
        );
        assert_eq!(exe[0].name, "kestrel.exe");
        assert_eq!(exe[0].score, 1.0);
        let defaults = default_index_skip_dirs();
        assert!(defaults.iter().any(|s| s == "node_modules"));
        assert!(
            !defaults.iter().any(|s| s.eq_ignore_ascii_case("target")),
            "build output is not a default exclusion"
        );
        assert!(!defaults.iter().any(|s| s.eq_ignore_ascii_case("dist")));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn wildcard_fast_paths_and_name_over_path_priority() {
        let mut idx = NameIndex::new();
        idx.insert("alpha.txt", r"C:\pdf_folder\alpha.txt");
        idx.insert("invoice.pdf", r"C:\docs\invoice.pdf");
        idx.insert("report.PDF", r"C:\docs\report.PDF");
        idx.insert("invXice.doc", r"C:\docs\invXice.doc");

        // Suffix fast path `*.pdf`
        let pdfs = idx.search("*.pdf", 10);
        assert_eq!(pdfs.len(), 2);
        assert!(pdfs.iter().any(|h| h.name == "invoice.pdf"));
        assert!(pdfs.iter().any(|h| h.name == "report.PDF"));

        // Prefix fast path `inv*`
        let invs = idx.search("inv*", 10);
        assert_eq!(invs.len(), 2);

        // Contains fast path `*pdf*`: name matches must rank ahead of path-only matches!
        let contains = idx.search("*pdf*", 10);
        assert_eq!(contains.len(), 3);
        assert!(contains[0].score > contains[2].score);
        assert_eq!(contains[2].name, "alpha.txt");

        // Prefix+Suffix fast path `inv*.pdf`
        let ps = idx.search("inv*.pdf", 10);
        assert_eq!(ps.len(), 1);
        assert_eq!(ps[0].name, "invoice.pdf");

        // General `?` wildcard `inv?ice.*`
        let gen = idx.search("inv?ice.*", 10);
        assert_eq!(gen.len(), 2);

        // Path-containing wildcard `*docs\*.pdf`
        let by_path = idx.search(r"*docs\*.pdf", 10);
        assert_eq!(by_path.len(), 2);
    }

    #[test]
    fn regex_search_prioritizes_name_over_path_and_respects_limit() {
        let mut idx = NameIndex::new();
        idx.insert("readme.md", r"C:\invoices\readme.md");
        idx.insert("invoice_2026.pdf", r"C:\docs\invoice_2026.pdf");
        idx.insert("invoice_2025.pdf", r"C:\docs\invoice_2025.pdf");

        let all = idx.search("re:invoice", 10);
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].score, 1.0);
        assert_eq!(all[1].score, 1.0);
        assert_eq!(all[2].name, "readme.md");
        assert_eq!(all[2].score, 0.9);

        // Limit = 2 early-exits with the 2 name hits only.
        let top2 = idx.search("re:invoice", 2);
        assert_eq!(top2.len(), 2);
        assert!(top2.iter().all(|h| h.name.starts_with("invoice_")));
    }

    #[test]
    fn incremental_search_cache_narrows_and_invalidates_on_mutations() {
        let mut idx = NameIndex::new();
        idx.insert("invoice.pdf", r"C:\docs\invoice.pdf");
        idx.insert("inventory.xlsx", r"C:\docs\inventory.xlsx");
        idx.insert("notes.txt", r"C:\docs\notes.txt");

        // Type `inv` -> `invo` -> `invoi`
        assert_eq!(idx.search("inv", 10).len(), 2);
        assert_eq!(idx.search("invo", 10).len(), 1);
        assert_eq!(idx.search("invoi", 10)[0].name, "invoice.pdf");

        // Insert a new matching entry -> cache MUST invalidate
        idx.insert("invoicing.csv", r"C:\docs\invoicing.csv");
        let after_insert = idx.search("invoi", 10);
        assert_eq!(after_insert.len(), 2);

        // Remove an entry -> cache MUST invalidate
        idx.remove_path(r"C:\docs\invoice.pdf");
        let after_remove = idx.search("invoi", 10);
        assert_eq!(after_remove.len(), 1);
        assert_eq!(after_remove[0].name, "invoicing.csv");

        // Backspace to `inv` still works cleanly
        let back = idx.search("inv", 10);
        assert_eq!(back.len(), 2);
    }

    #[test]
    fn prune_skipped_subtrees_removes_build_artifacts_and_preserves_target_release_exes() {
        assert!(skip_dir("TARGET"));
        assert!(skip_dir("Obj"));
        assert!(skip_dir("Incremental"));
        assert!(skip_dir("appdata"));
        assert!(skip_dir(".fingerprint"));

        let rows = vec![
            MftRow { fid: 5, parent_fid: 5, name: ".".into(), is_dir: true },
            MftRow { fid: 10, parent_fid: 5, name: "Users".into(), is_dir: true },
            MftRow { fid: 20, parent_fid: 10, name: "rajiv".into(), is_dir: true },
            MftRow { fid: 30, parent_fid: 20, name: "kestrel".into(), is_dir: true },
            MftRow { fid: 31, parent_fid: 30, name: "kestrel.css".into(), is_dir: false },
            MftRow { fid: 32, parent_fid: 30, name: "src-tauri".into(), is_dir: true },
            MftRow { fid: 33, parent_fid: 32, name: "target".into(), is_dir: true },
            MftRow { fid: 34, parent_fid: 33, name: "release".into(), is_dir: true },
            MftRow { fid: 39, parent_fid: 34, name: "kestrel.exe".into(), is_dir: false },
            MftRow { fid: 35, parent_fid: 34, name: ".fingerprint".into(), is_dir: true },
            MftRow { fid: 36, parent_fid: 35, name: "kestrel-2d688a5586186466".into(), is_dir: false },
            MftRow { fid: 37, parent_fid: 34, name: "deps".into(), is_dir: true },
            MftRow { fid: 38, parent_fid: 37, name: "kestrel-50e0cf66cad81e8a.exe".into(), is_dir: false },
            MftRow { fid: 45, parent_fid: 34, name: "build".into(), is_dir: true },
            MftRow { fid: 46, parent_fid: 45, name: "kestrel-abc123def4567890".into(), is_dir: false },
            MftRow { fid: 40, parent_fid: 20, name: "go".into(), is_dir: true },
            MftRow { fid: 41, parent_fid: 40, name: "pkg".into(), is_dir: true },
            MftRow { fid: 42, parent_fid: 41, name: "kestrel_mod.go".into(), is_dir: false },
            MftRow { fid: 50, parent_fid: 5, name: "Windows".into(), is_dir: true },
            MftRow { fid: 51, parent_fid: 50, name: "kestrel_win.dll".into(), is_dir: false },
        ];
        let mut idx = rebuild_paths('C', &rows);
        assert_eq!(idx.len(), 19);

        idx.prune_skipped_subtrees();
        // Kept: Users, rajiv, kestrel, kestrel.css, src-tauri, target, release, kestrel.exe, go (9 live entries)
        assert_eq!(idx.len(), 9);
        let hits = idx.search("kestrel", 10);
        let names: Vec<&str> = hits.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(names, vec!["kestrel", "kestrel.css", "kestrel.exe"]);
        assert_eq!(hits[0].path, r"C:\Users\rajiv\kestrel");
        assert_eq!(hits[1].path, r"C:\Users\rajiv\kestrel\kestrel.css");
        assert_eq!(hits[2].path, r"C:\Users\rajiv\kestrel\src-tauri\target\release\kestrel.exe");
    }

    #[test]
    fn exact_stem_and_shorter_names_outrank_long_hash_artifacts() {
        let mut idx = NameIndex::new();
        // Flood with 100 hash-suffixed artifacts BEFORE inserting real files so heap eviction is tested.
        for i in 0..100 {
            let hash_name = format!("kestrel-{i:016x}");
            idx.insert(&hash_name, &format!(r"C:\out\{hash_name}"));
            let hash_d = format!("kestrel-{i:016x}.d");
            idx.insert(&hash_d, &format!(r"C:\out\{hash_d}"));
        }
        idx.insert("kestrel_app.rs", r"C:\dev\kestrel\kestrel_app.rs");
        idx.insert("kestrel.exe", r"C:\dev\kestrel\kestrel.exe");
        idx.insert("kestrel.css", r"C:\dev\kestrel\kestrel.css");
        idx.insert_full("kestrel", r"C:\dev\kestrel", None, true);

        let hits = idx.search("kestrel", 4);
        let names: Vec<&str> = hits.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["kestrel", "kestrel.css", "kestrel.exe", "kestrel_app.rs"]
        );
        assert_eq!(hits[0].score, 1.0);
        assert_eq!(hits[1].score, 0.98);
        assert_eq!(hits[2].score, 0.98);
        assert_eq!(hits[3].score, 0.96);
    }

    #[test]
    fn exclusions_happen_only_when_options_say_so() {
        let root = kestrel_tree();
        let open = IndexOptions {
            skip_dirs: Vec::new(),
            index_dotfiles: true,
            max_depth: DEFAULT_INDEX_MAX_DEPTH,
        };
        let all = walk_roots_with(std::slice::from_ref(&root), &open);
        assert!(
            all.search("left.js", 8).iter().any(|h| h.name == "left.js"),
            "empty skip list indexes node_modules: {:?}",
            all.search("left.js", 4)
        );
        assert!(all.search("kestrel.exe", 8).iter().any(|h| h.name == "kestrel.exe"));
        assert!(all.search(".envrc", 8).iter().any(|h| h.name == ".envrc"));
        assert!(all.search("secret.txt", 8).iter().any(|h| h.name == "secret.txt"));

        let closed = IndexOptions {
            skip_dirs: vec!["keep-out".into(), "Node_Modules".into()],
            index_dotfiles: false,
            max_depth: DEFAULT_INDEX_MAX_DEPTH,
        };
        let idx = walk_roots_with(std::slice::from_ref(&root), &closed);
        assert!(
            idx.search("secret.txt", 8).is_empty(),
            "keep-out is excluded only because options list it"
        );
        assert!(
            idx.search("left.js", 8)
                .iter()
                .all(|h| !norm_path(&h.path).contains("node_modules")),
            "skip names are case-insensitive"
        );
        assert!(
            idx.search(".envrc", 8).is_empty(),
            "dotfiles stay out when index_dotfiles is false"
        );
        let exe = idx.search("kestrel.exe", 8);
        assert!(
            exe.iter().any(|h| {
                h.name == "kestrel.exe" && norm_path(&h.path).contains("target/release/kestrel.exe")
            }),
            "target is not skipped unless the list says so: {exe:?}"
        );
        assert!(idx.search("tool.exe", 4).iter().any(|h| h.name == "tool.exe"));
        let _ = fs::remove_dir_all(root);
    }
}
