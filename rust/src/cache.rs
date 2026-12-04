//! Chunk and final-render cache.

use crate::json::{self, Value};
use crate::util::{atomic_write, bytes, ensure_dir, file_size, random_hex, safe_rm, Result};
use std::fs;
use std::path::{Path, PathBuf};

pub struct Cache {
    pub root: PathBuf,
    pub enabled: bool,
    pub chunk_dir: PathBuf,
    pub final_dir: PathBuf,
    pub meta_dir: PathBuf,
    pub tmp_dir: PathBuf,
}

pub struct CacheHit {
    pub file: PathBuf,
    pub meta: Option<Value>,
}

impl Cache {
    pub fn new(dir: Option<&str>, enabled: bool) -> Result<Self> {
        let root = dir
            .map(|d| PathBuf::from(crate::util::expand_home(d)))
            .unwrap_or_else(crate::util::cache_dir);
        let c = Cache {
            chunk_dir: root.join("chunks"),
            final_dir: root.join("finals"),
            meta_dir: root.join("meta"),
            tmp_dir: root.join("tmp"),
            root,
            enabled,
        };
        if enabled {
            for d in [&c.chunk_dir, &c.final_dir, &c.meta_dir, &c.tmp_dir] {
                ensure_dir(d)?;
            }
        }
        Ok(c)
    }

    fn shard(key: &str) -> (String, String) {
        let head: String = key.chars().take(2).collect();
        (head, key.to_string())
    }

    pub fn chunk_path(&self, key: &str) -> PathBuf {
        let (a, b) = Self::shard(key);
        self.chunk_dir.join(a).join(format!("{b}.wav"))
    }

    pub fn get_chunk(&self, key: &str) -> Option<PathBuf> {
        if !self.enabled {
            return None;
        }
        let p = self.chunk_path(key);
        if p.is_file() && file_size(&p) > 44 {
            Some(p)
        } else {
            None
        }
    }

    pub fn put_chunk(&self, key: &str, file: &Path) -> Result<()> {
        if !self.enabled || !file.is_file() {
            return Ok(());
        }
        let dest = self.chunk_path(key);
        if let Some(parent) = dest.parent() {
            ensure_dir(parent)?;
        }
        if dest != file {
            fs::copy(file, &dest).map_err(|e| crate::util::io_err("cache copy failed", e))?;
        }
        Ok(())
    }

    pub fn final_path(&self, key: &str, ext: &str) -> PathBuf {
        let (a, b) = Self::shard(key);
        self.final_dir.join(a).join(format!("{b}.{ext}"))
    }

    pub fn final_meta_path(&self, key: &str) -> PathBuf {
        let (a, b) = Self::shard(key);
        self.meta_dir.join(a).join(format!("{b}.json"))
    }

    pub fn get_final(&self, key: &str, ext: &str) -> Option<CacheHit> {
        if !self.enabled {
            return None;
        }
        let file = self.final_path(key, ext);
        if !file.is_file() || file_size(&file) <= 44 {
            return None;
        }
        let meta = fs::read_to_string(self.final_meta_path(key))
            .ok()
            .and_then(|t| json::parse(&t).ok());
        Some(CacheHit { file, meta })
    }

    pub fn put_final(&self, key: &str, file: &Path, meta: &Value, ext: &str) -> Result<()> {
        if !self.enabled || !file.is_file() {
            return Ok(());
        }
        let dest = self.final_path(key, ext);
        if let Some(parent) = dest.parent() {
            ensure_dir(parent)?;
        }
        let meta_path = self.final_meta_path(key);
        if let Some(parent) = meta_path.parent() {
            ensure_dir(parent)?;
        }
        fs::copy(file, &dest).map_err(|e| crate::util::io_err("cache copy failed", e))?;
        atomic_write(&meta_path, meta.compact().as_bytes())?;
        Ok(())
    }

    pub fn copy_atomic(&self, from: &Path, to: &Path) -> Result<()> {
        if let Some(parent) = to.parent() {
            ensure_dir(parent)?;
        }
        let tmp = to.with_file_name(format!(".tmp-{}-{}", std::process::id(), random_hex(4)));
        fs::copy(from, &tmp).map_err(|e| crate::util::io_err("copy failed", e))?;
        fs::rename(&tmp, to).map_err(|e| crate::util::io_err("rename failed", e))?;
        Ok(())
    }

    pub fn stats(&self) -> Value {
        let mut files = 0usize;
        let mut total = 0u64;
        let mut chunks = 0usize;
        let mut finals = 0usize;
        walk(&self.chunk_dir, &mut |p| {
            files += 1;
            chunks += 1;
            total += file_size(p);
        });
        walk(&self.final_dir, &mut |p| {
            files += 1;
            finals += 1;
            total += file_size(p);
        });
        walk(&self.meta_dir, &mut |p| {
            files += 1;
            total += file_size(p);
        });
        walk(&self.tmp_dir, &mut |p| {
            files += 1;
            total += file_size(p);
        });
        json::o(vec![
            ("dir", json::s(self.root.to_string_lossy().to_string())),
            ("files", json::n(files as f64)),
            ("bytes", json::n(total as f64)),
            ("human", json::s(bytes(total as f64))),
            ("chunks", json::n(chunks as f64)),
            ("finals", json::n(finals as f64)),
        ])
    }

    pub fn clear(&self) -> (usize, u64) {
        let mut files = 0usize;
        let mut total = 0u64;
        for d in [&self.chunk_dir, &self.final_dir, &self.meta_dir, &self.tmp_dir] {
            walk(d, &mut |p| {
                files += 1;
                total += file_size(p);
            });
            safe_rm(d);
            let _ = ensure_dir(d);
        }
        (files, total)
    }

    /// Prune oldest cache files until total bytes <= max.
    pub fn prune(&self, max_bytes: u64) -> (u64, u64, usize) {
        let mut entries: Vec<(std::time::SystemTime, PathBuf, u64)> = Vec::new();
        for d in [&self.chunk_dir, &self.final_dir, &self.meta_dir, &self.tmp_dir] {
            walk_entries(d, &mut |p| {
                if let Ok(meta) = fs::metadata(p) {
                    entries.push((meta.modified().unwrap_or(std::time::UNIX_EPOCH), p.to_path_buf(), meta.len()));
                }
            });
        }
        let total: u64 = entries.iter().map(|(_, _, s)| *s).sum();
        let mut remaining = total;
        let mut removed = 0usize;
        entries.sort_by_key(|(t, _, _)| *t);
        for (_, p, size) in entries {
            if remaining <= max_bytes {
                break;
            }
            if fs::remove_file(&p).is_ok() {
                removed += 1;
                remaining = remaining.saturating_sub(size);
            }
        }
        (total, remaining, removed)
    }

    pub fn owns(&self, file: &Path) -> bool {
        let rel = file.strip_prefix(&self.root).ok();
        match rel {
            Some(r) => {
                let first = r.components().next().map(|c| c.as_os_str().to_string_lossy().to_string());
                first.as_deref() != Some("runs") && first.as_deref() != Some("bin")
            }
            None => false,
        }
    }

    pub fn work_dir(&self, prefix: &str) -> PathBuf {
        let d = self.tmp_dir.join(format!("run-{}-{}", std::process::id(), random_hex(4)));
        let _ = fs::create_dir_all(&d);
        if prefix.is_empty() {
            d
        } else {
            d
        }
    }
}

fn walk(dir: &Path, cb: &mut dyn FnMut(&Path)) {
    if let Ok(rd) = fs::read_dir(dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                walk(&p, cb);
            } else {
                cb(&p);
            }
        }
    }
}

fn walk_entries(dir: &Path, cb: &mut dyn FnMut(&Path)) {
    walk(dir, cb);
}
