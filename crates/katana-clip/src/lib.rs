//! Persistent clipboard history with consecutive-copy dedup.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ClipError {
    #[error("sqlite: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipItem {
    pub id: i64,
    pub kind: String,
    pub hash: String,
    pub text: Option<String>,
    pub pinned: bool,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// Read width/height from a PNG IHDR without decoding pixels.
pub fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    if png.len() < 24 || !png.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    if &png[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(png[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(png[20..24].try_into().ok()?);
    if w == 0 || h == 0 {
        return None;
    }
    Some((w, h))
}

const CLIP_SELECT: &str = "SELECT id, kind, hash, text, pinned, width, height FROM clips";

fn clip_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ClipItem> {
    Ok(ClipItem {
        id: r.get(0)?,
        kind: r.get(1)?,
        hash: r.get(2)?,
        text: r.get(3)?,
        pinned: r.get::<_, i64>(4)? != 0,
        width: r.get::<_, Option<i64>>(5)?.and_then(|n| u32::try_from(n).ok()),
        height: r.get::<_, Option<i64>>(6)?.and_then(|n| u32::try_from(n).ok()),
    })
}

pub fn content_hash(bytes: &[u8]) -> String {
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    format!("{:016x}", h.finish())
}

/// Consecutive identical copies are skipped.
pub fn should_record(prev_hash: Option<&str>, new_hash: &str) -> bool {
    prev_hash != Some(new_hash)
}

fn contains_ignore_case(hay: &str, needle: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if needle.is_ascii() && hay.is_ascii() {
        let nb = needle_lower.as_bytes();
        let hb = hay.as_bytes();
        if nb.len() > hb.len() {
            return false;
        }
        return hb
            .windows(nb.len())
            .any(|w| w.iter().zip(nb).all(|(a, b)| a.to_ascii_lowercase() == *b));
    }
    hay.to_lowercase().contains(needle_lower)
}

#[derive(Default)]
struct ClipCache {
    data_version: i64,
    items: Option<Vec<ClipItem>>,
}

pub struct ClipStore {
    conn: Connection,
    cache: Mutex<ClipCache>,
}

impl ClipStore {
    pub fn open(path: &Path) -> Result<Self, ClipError> {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p)?;
        }
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA cache_size = -256;
            PRAGMA mmap_size = 0;
            PRAGMA wal_autocheckpoint = 100;
            PRAGMA journal_size_limit = 1048576;
            CREATE TABLE IF NOT EXISTS clips (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                kind TEXT NOT NULL,
                hash TEXT NOT NULL,
                text TEXT,
                image BLOB,
                pinned INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL DEFAULT (datetime('now')),
                width INTEGER,
                height INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_clips_hash ON clips(hash);
            ",
        )?;
        let _ = conn.execute("ALTER TABLE clips ADD COLUMN width INTEGER", []);
        let _ = conn.execute("ALTER TABLE clips ADD COLUMN height INTEGER", []);

        let auto_vacuum: i64 = conn
            .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
            .unwrap_or(0);
        let freelist: i64 = conn
            .query_row("PRAGMA freelist_count", [], |r| r.get(0))
            .unwrap_or(0);
        if auto_vacuum != 2 || freelist > 512 {
            let _ = conn.execute_batch(
                "
                PRAGMA auto_vacuum = INCREMENTAL;
                VACUUM;
                PRAGMA wal_checkpoint(TRUNCATE);
                PRAGMA shrink_memory;
                ",
            );
        }

        Ok(Self {
            conn,
            cache: Mutex::new(ClipCache::default()),
        })
    }

    fn data_version(&self) -> i64 {
        self.conn
            .query_row("PRAGMA data_version", [], |r| r.get(0))
            .unwrap_or(0)
    }

    fn invalidate_cache(&self) {
        let mut g = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        g.items = None;
    }

    fn with_cached<R>(&self, f: impl FnOnce(&[ClipItem]) -> R) -> Result<R, ClipError> {
        let ver = self.data_version();
        let mut g = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if g.items.is_none() || g.data_version != ver {
            let mut stmt = self
                .conn
                .prepare(&format!("{CLIP_SELECT} ORDER BY pinned DESC, id DESC"))?;
            let rows = stmt.query_map([], clip_from_row)?;
            let mut items: Vec<ClipItem> = rows.collect::<Result<Vec<_>, _>>()?;
            items.shrink_to_fit();
            g.items = Some(items);
            g.data_version = ver;
        }
        Ok(f(g.items.as_deref().unwrap_or(&[])))
    }

    /// Release unused SQLite pages and shrink large cached text payloads when idle.
    pub fn release_memory(&self) {
        let _ = self
            .conn
            .execute_batch("PRAGMA incremental_vacuum(64); PRAGMA shrink_memory;");
        let mut g = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(items) = g.items.as_ref() {
            let text_bytes: usize = items
                .iter()
                .filter_map(|c| c.text.as_ref())
                .map(|s| s.len())
                .sum();
            if text_bytes > 256 * 1024 {
                g.items = None;
            }
        }
    }

    pub fn last_hash(&self) -> Result<Option<String>, ClipError> {
        let h = self
            .conn
            .query_row(
                "SELECT hash FROM clips ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(h)
    }

    pub fn record_text(&self, text: &str) -> Result<Option<i64>, ClipError> {
        let hash = content_hash(text.as_bytes());
        let prev = self.last_hash()?;
        if !should_record(prev.as_deref(), &hash) {
            return Ok(None);
        }
        self.conn.execute(
            "INSERT INTO clips (kind, hash, text) VALUES ('text', ?1, ?2)",
            params![hash, text],
        )?;
        self.invalidate_cache();
        Ok(Some(self.conn.last_insert_rowid()))
    }

    pub fn record_image(&self, bytes: &[u8]) -> Result<Option<i64>, ClipError> {
        let hash = content_hash(bytes);
        let prev = self.last_hash()?;
        if !should_record(prev.as_deref(), &hash) {
            return Ok(None);
        }
        let (width, height) = match png_size(bytes) {
            Some((w, h)) => (Some(w as i64), Some(h as i64)),
            None => (None, None),
        };
        self.conn.execute(
            "INSERT INTO clips (kind, hash, image, width, height) VALUES ('image', ?1, ?2, ?3, ?4)",
            params![hash, bytes, width, height],
        )?;
        self.invalidate_cache();
        Ok(Some(self.conn.last_insert_rowid()))
    }

    pub fn count(&self) -> Result<usize, ClipError> {
        let n: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM clips", [], |r| r.get(0))?;
        Ok(n as usize)
    }

    /// Drop oldest unpinned clips until `max` remain. Pinned clips are kept
    /// even if that means the store is briefly over the cap.
    pub fn trim_to(&self, max: usize) -> Result<usize, ClipError> {
        let max = max.max(1) as i64;
        let total = self.count()? as i64;
        if total <= max {
            return Ok(0);
        }
        let excess = total - max;
        let n = self.conn.execute(
            "DELETE FROM clips WHERE id IN (
                SELECT id FROM clips WHERE pinned = 0 ORDER BY id ASC LIMIT ?1
             )",
            params![excess],
        )?;
        if n > 0 {
            self.invalidate_cache();
            let _ = self.conn.execute_batch("PRAGMA incremental_vacuum(64);");
        }
        Ok(n)
    }

    pub fn list(&self, limit: usize) -> Result<Vec<ClipItem>, ClipError> {
        self.with_cached(|items| items.iter().take(limit).cloned().collect())
    }

    pub fn search(&self, q: &str, limit: usize) -> Result<Vec<ClipItem>, ClipError> {
        let ql = q.trim().to_ascii_lowercase();
        if matches!(ql.as_str(), "image" | "img" | "png" | "picture") {
            return self.list_kind("image", limit);
        }
        let needle_lower = if q.is_ascii() {
            q.to_ascii_lowercase()
        } else {
            q.to_lowercase()
        };
        self.with_cached(|items| {
            items
                .iter()
                .filter(|c| {
                    c.text
                        .as_deref()
                        .is_some_and(|t| contains_ignore_case(t, q, &needle_lower))
                })
                .take(limit)
                .cloned()
                .collect()
        })
    }

    fn list_kind(&self, kind: &str, limit: usize) -> Result<Vec<ClipItem>, ClipError> {
        self.with_cached(|items| {
            items
                .iter()
                .filter(|c| c.kind == kind)
                .take(limit)
                .cloned()
                .collect()
        })
    }

    pub fn pin(&self, id: i64, pinned: bool) -> Result<(), ClipError> {
        self.conn.execute(
            "UPDATE clips SET pinned = ?1 WHERE id = ?2",
            params![pinned as i64, id],
        )?;
        self.invalidate_cache();
        Ok(())
    }

    /// One clip by id (text or image metadata), `None` once it is deleted or trimmed.
    pub fn get(&self, id: i64) -> Result<Option<ClipItem>, ClipError> {
        let item = self
            .conn
            .query_row(&format!("{CLIP_SELECT} WHERE id = ?1"), [id], clip_from_row)
            .optional()?;
        Ok(item)
    }

    pub fn get_image(&self, id: i64) -> Result<Option<Vec<u8>>, ClipError> {
        let b = self
            .conn
            .query_row("SELECT image FROM clips WHERE id = ?1", [id], |r| r.get(0))
            .optional()?;
        Ok(b)
    }

    pub fn delete(&self, id: i64) -> Result<bool, ClipError> {
        let n = self
            .conn
            .execute("DELETE FROM clips WHERE id = ?1", [id])?;
        if n > 0 {
            self.invalidate_cache();
        }
        Ok(n > 0)
    }

    pub fn clear_all(&self) -> Result<usize, ClipError> {
        let n = self.conn.execute("DELETE FROM clips", [])?;
        if n > 0 {
            self.invalidate_cache();
            let _ = self
                .conn
                .execute_batch("PRAGMA incremental_vacuum(64); PRAGMA shrink_memory;");
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp() -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "katana-clip-{}.db",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn consecutive_dedup_and_persist_across_reopen() {
        let path = tmp();
        let id1;
        let img_id;
        {
            let s = ClipStore::open(&path).unwrap();
            id1 = s.record_text("hello").unwrap().expect("first insert");
            assert!(s.record_text("hello").unwrap().is_none(), "consecutive dup");
            assert!(s.record_text("world").unwrap().is_some());
            img_id = s
                .record_image(&[0x89, b'P', b'N', b'G'])
                .unwrap()
                .expect("image");
            s.pin(id1, true).unwrap();
        }
        let s = ClipStore::open(&path).unwrap();
        let all = s.list(20).unwrap();
        assert!(
            all.iter().any(|c| c.text.as_deref() == Some("hello") && c.pinned),
            "text+pin must survive restart: {all:?}"
        );
        assert!(all.iter().any(|c| c.text.as_deref() == Some("world")));
        assert_eq!(s.get_image(img_id).unwrap().unwrap(), [0x89, b'P', b'N', b'G']);
        let found = s.search("wor", 10).unwrap();
        assert_eq!(found[0].text.as_deref(), Some("world"));
        let img = all.iter().find(|c| c.id == img_id).unwrap();
        assert!(img.width.is_none() && img.height.is_none(), "truncated PNG has no IHDR");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn should_record_compares_hashes() {
        let h = content_hash(b"abc");
        assert!(!should_record(Some(&h), &h));
        assert!(should_record(Some(&h), &content_hash(b"xyz")));
        assert!(should_record(None, &h));
    }

    #[test]
    fn delete_one_and_clear_all() {
        let path = tmp();
        let s = ClipStore::open(&path).unwrap();
        let a = s.record_text("keep").unwrap().unwrap();
        let b = s.record_text("gone").unwrap().unwrap();
        assert_eq!(s.get(b).unwrap().unwrap().text.as_deref(), Some("gone"));
        assert!(s.delete(b).unwrap());
        assert!(s.get(b).unwrap().is_none(), "deleted clip is gone by id");
        let left = s.list(10).unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].id, a);
        assert_eq!(s.clear_all().unwrap(), 1);
        assert!(s.list(10).unwrap().is_empty());
        let _ = std::fs::remove_file(path);
    }

    fn tiny_png(w: u32, h: u32) -> Vec<u8> {
        let mut p = Vec::from(*b"\x89PNG\r\n\x1a\n");
        p.extend_from_slice(&13u32.to_be_bytes());
        p.extend_from_slice(b"IHDR");
        p.extend_from_slice(&w.to_be_bytes());
        p.extend_from_slice(&h.to_be_bytes());
        p.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);
        p
    }

    #[test]
    fn png_size_reads_ihdr() {
        assert_eq!(png_size(&tiny_png(1920, 1080)), Some((1920, 1080)));
        assert!(png_size(&[0x89, b'P', b'N', b'G']).is_none());
    }

    #[test]
    fn trim_drops_oldest_unpinned_keeps_pinned() {
        let path = tmp();
        let s = ClipStore::open(&path).unwrap();
        let a = s.record_text("a").unwrap().unwrap();
        let b = s.record_text("b").unwrap().unwrap();
        let c = s.record_text("c").unwrap().unwrap();
        let d = s.record_text("d").unwrap().unwrap();
        s.pin(a, true).unwrap();
        s.pin(c, true).unwrap();
        assert_eq!(s.trim_to(3).unwrap(), 1);
        let left: Vec<i64> = s.list(10).unwrap().into_iter().map(|x| x.id).collect();
        assert!(left.contains(&a) && left.contains(&c), "pinned must remain: {left:?}");
        assert!(left.contains(&d), "newest unpinned kept: {left:?}");
        assert!(!left.contains(&b), "oldest unpinned dropped: {left:?}");
        assert_eq!(s.count().unwrap(), 3);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn trim_never_deletes_pinned_even_over_cap() {
        let path = tmp();
        let s = ClipStore::open(&path).unwrap();
        let a = s.record_text("pin-a").unwrap().unwrap();
        let b = s.record_text("pin-b").unwrap().unwrap();
        s.pin(a, true).unwrap();
        s.pin(b, true).unwrap();
        assert_eq!(s.trim_to(1).unwrap(), 0);
        assert_eq!(s.count().unwrap(), 2);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn record_image_stores_png_dimensions() {
        let path = tmp();
        let s = ClipStore::open(&path).unwrap();
        let png = tiny_png(64, 32);
        s.record_image(&png).unwrap();
        let img = s.list(1).unwrap().into_iter().next().unwrap();
        assert_eq!((img.width, img.height), (Some(64), Some(32)));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn cache_invalidates_and_release_memory_is_safe() {
        let path = tmp();
        let s = ClipStore::open(&path).unwrap();
        let a = s.record_text("Alpha Beta").unwrap().unwrap();
        assert_eq!(s.list(10).unwrap().len(), 1);
        let b = s.record_text("Gamma Delta").unwrap().unwrap();
        assert_eq!(s.list(10).unwrap().len(), 2);
        // Case-insensitive search served from cache
        assert_eq!(s.search("beta", 10).unwrap()[0].id, a);
        // Pinning reorders cached list
        s.pin(a, true).unwrap();
        assert_eq!(s.list(10).unwrap()[0].id, a);
        // Image keyword search works from cache without caching BLOBs
        let img_id = s.record_image(&tiny_png(16, 16)).unwrap().unwrap();
        assert_eq!(s.search("img", 10).unwrap()[0].id, img_id);
        // Delete invalidates cache
        assert!(s.delete(b).unwrap());
        assert!(s.search("gamma", 10).unwrap().is_empty());
        // release_memory runs cleanly and preserves queries
        s.release_memory();
        assert_eq!(s.list(10).unwrap().len(), 2);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn open_vacuums_bloated_freelist_and_enables_incremental_vacuum() {
        let path = tmp();
        {
            // Simulate legacy DB with auto_vacuum=0 and >512 freelist pages (~2.5 MiB)
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "
                PRAGMA auto_vacuum = NONE;
                PRAGMA journal_mode = WAL;
                CREATE TABLE clips (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    kind TEXT NOT NULL,
                    hash TEXT NOT NULL,
                    text TEXT,
                    image BLOB,
                    pinned INTEGER NOT NULL DEFAULT 0,
                    created_at TEXT NOT NULL DEFAULT (datetime('now')),
                    width INTEGER,
                    height INTEGER
                );
                ",
            )
            .unwrap();
            let blob = vec![0xABu8; 3 * 1024 * 1024];
            conn.execute(
                "INSERT INTO clips (kind, hash, image) VALUES ('image', 'h1', ?1)",
                params![blob],
            )
            .unwrap();
            conn.execute("DELETE FROM clips", []).unwrap();
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
            let freelist: i64 = conn
                .query_row("PRAGMA freelist_count", [], |r| r.get(0))
                .unwrap();
            assert!(freelist > 512, "expected bloated freelist, got {freelist}");
        }
        let before_len = std::fs::metadata(&path).unwrap().len();
        let store = ClipStore::open(&path).unwrap();
        let auto_vac: i64 = store
            .conn
            .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
            .unwrap();
        let freelist: i64 = store
            .conn
            .query_row("PRAGMA freelist_count", [], |r| r.get(0))
            .unwrap();
        assert_eq!(auto_vac, 2, "must switch to auto_vacuum=INCREMENTAL");
        assert!(freelist < 16, "freelist should be reclaimed, got {freelist}");
        let after_len = std::fs::metadata(&path).unwrap().len();
        assert!(
            after_len < before_len / 4,
            "file should shrink dramatically: before={before_len}, after={after_len}"
        );
        drop(store);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }
}
