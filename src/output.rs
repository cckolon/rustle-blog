//! Writes the output directory incrementally and removes files that a
//! previous build produced but the current one did not.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, bail};

const MANIFEST: &str = "output-manifest.txt";

pub struct Output {
    root: PathBuf,
    cache: PathBuf,
    written: Mutex<BTreeSet<String>>,
}

impl Output {
    pub fn new(root: &Path, cache: &Path) -> Result<Output> {
        fs::create_dir_all(root).with_context(|| format!("creating {}", root.display()))?;
        fs::create_dir_all(cache).with_context(|| format!("creating {}", cache.display()))?;
        Ok(Output {
            root: root.to_path_buf(),
            cache: cache.to_path_buf(),
            written: Mutex::new(BTreeSet::new()),
        })
    }

    fn claim(&self, rel: &str) -> Result<PathBuf> {
        let rel = rel.trim_start_matches('/');
        if rel.split('/').any(|part| part == "..") {
            bail!("refusing to write outside the output directory: {rel}");
        }
        if !self.written.lock().unwrap().insert(rel.to_string()) {
            bail!("two sources produce the same output file: {rel}");
        }
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        Ok(path)
    }

    pub fn contains(&self, rel: &str) -> bool {
        self.written
            .lock()
            .unwrap()
            .contains(rel.trim_start_matches('/'))
    }

    /// Writes `bytes` to `rel`, leaving the file untouched if it is identical.
    pub fn write(&self, rel: &str, bytes: &[u8]) -> Result<()> {
        let path = self.claim(rel)?;
        if fs::read(&path).is_ok_and(|existing| existing == bytes) {
            return Ok(());
        }
        fs::write(&path, bytes).with_context(|| format!("writing {}", path.display()))
    }

    /// Copies `src` to `rel` unless the destination is already up to date.
    pub fn copy(&self, src: &Path, rel: &str) -> Result<()> {
        let path = self.claim(rel)?;
        if let (Ok(s), Ok(d)) = (fs::metadata(src), fs::metadata(&path))
            && s.len() == d.len()
            && matches!((s.modified(), d.modified()), (Ok(sm), Ok(dm)) if dm >= sm)
        {
            return Ok(());
        }
        fs::copy(src, &path)
            .with_context(|| format!("copying {} to {}", src.display(), path.display()))?;
        Ok(())
    }

    /// Deletes files listed in the previous build's manifest that were not
    /// written this time, then saves the new manifest. Files rustle did not
    /// create are never deleted.
    pub fn finish(&self) -> Result<usize> {
        let manifest = self.cache.join(MANIFEST);
        let written = self.written.lock().unwrap();
        let mut removed = 0;
        if let Ok(previous) = fs::read_to_string(&manifest) {
            for rel in previous.lines().filter(|l| !l.is_empty()) {
                if written.contains(rel) || rel.split('/').any(|p| p == "..") {
                    continue;
                }
                let path = self.root.join(rel);
                if fs::remove_file(&path).is_ok() {
                    removed += 1;
                    // Remove directories left empty.
                    let mut dir = path.parent();
                    while let Some(d) = dir {
                        if d == self.root || fs::remove_dir(d).is_err() {
                            break;
                        }
                        dir = d.parent();
                    }
                }
            }
        }
        let list: Vec<&str> = written.iter().map(String::as_str).collect();
        fs::write(&manifest, list.join("\n"))?;
        Ok(removed)
    }

    pub fn file_count(&self) -> usize {
        self.written.lock().unwrap().len()
    }
}
