//! Live key ranges for enumeration. The caller consumes at most PAGE_KEYS keys.
//! The extra key is evidence of remaining work, even if it won't match the query.
use std::{collections::BTreeSet, io::Read, path::Path, time::Instant};

use deep_obsidian_core::vault;
use ignore::{overrides::OverrideBuilder, WalkBuilder};

use crate::BackendError;

pub const PAGE_KEYS: usize = 256;
pub const MAX_TEXT: usize = 4 * 1024 * 1024;
pub const MAX_PATH: usize = 4096;

#[derive(Clone, Copy)]
pub struct Grep<'a> {
    pub query: &'a str,
    pub regex: bool,
    pub glob: Option<&'a str>,
}

#[derive(Clone, Copy)]
pub struct Range<'a> {
    pub key: &'a str,
    /// Only true to revalidate a partially consumed note.
    pub inclusive: bool,
    pub grep: Option<Grep<'a>>,
    pub deadline: Instant,
}

#[derive(Default)]
pub struct Keys {
    /// Mount-relative paths in byte order. A trailing '/' is a traversal step.
    pub paths: Vec<String>,
    pub candidates: Option<usize>,
}

impl Range<'_> {
    /// Both remote manifests are indexed by *path*, independently of the
    /// provider's document IDs. Never apply the glob before seeking.
    pub(crate) fn sorted<T>(
        self,
        catalog: &[T],
        path: impl Fn(&T) -> &str,
        visible: impl Fn(&T) -> bool,
    ) -> Result<Keys, BackendError> {
        let start = catalog.partition_point(|entry| {
            let p = path(entry);
            p < self.key || (!self.inclusive && p == self.key)
        });
        let mut paths = Vec::new();
        for entry in &catalog[start..] {
            if Instant::now() >= self.deadline {
                return Err(capacity());
            }
            if !visible(entry) {
                continue;
            }
            let p = path(entry);
            check_path(p)?;
            if paths.last().is_some_and(|prev| prev == p) {
                continue;
            }
            paths.push(p.to_string());
            if paths.len() > PAGE_KEYS {
                break;
            }
        }
        Ok(Keys {
            paths,
            candidates: None,
        })
    }
}

pub fn capacity() -> BackendError {
    BackendError::ScanCapacity
}

fn check_path(path: &str) -> Result<(), BackendError> {
    if path.len() > MAX_PATH
        || path.contains('\\')
        || path.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(BackendError::Message(
            "invalid live enumeration path".into(),
        ));
    }
    Ok(())
}

/// readdir has no lexical seek. Retain only the smallest unconsumed siblings
/// across the frontier, opening a directory only when its "name/" sorts first.
/// The ancestors of the resume key are the only earlier directories entered.
/// Even in a flat vault the buffer is bounded independently of vault size.
pub(crate) fn directory_keys(
    root: &Path,
    index: Option<&Path>,
    key: &str,
    inclusive: bool,
    glob: Option<&str>,
    deadline: Instant,
    cancelled: impl Fn() -> bool,
) -> Result<Keys, BackendError> {
    let index = index.filter(|dir| *dir != root);
    let mut pending = BTreeSet::from([String::new()]);
    let mut paths = Vec::new();
    let mut inspected = 0usize;
    let mut overrides = OverrideBuilder::new(root);
    let invalid = |e: ignore::Error| BackendError::Message(e.to_string());
    if let Some(glob) = glob {
        overrides.add(glob).map_err(invalid)?;
        for pattern in ["!.obsidian/**", "!.git/**", "!.deep-obsidian-mcp/**"] {
            overrides.add(pattern).map_err(invalid)?;
        }
    }
    let overrides = overrides.build().map_err(invalid)?;
    while let Some(current) = pending.pop_first() {
        if current.as_str() > key || (inclusive && current == key && !current.is_empty()) {
            paths.push(current.clone());
            if paths.len() > PAGE_KEYS {
                break;
            }
        }
        if !current.is_empty() && !current.ends_with('/') {
            continue;
        }
        let folder = root.join(&current);
        if cancelled() || Instant::now() >= deadline {
            return Err(capacity());
        }
        if !current.is_empty() {
            vault::ensure_inside_vault(root, current.trim_end_matches('/'))?;
            if !folder
                .symlink_metadata()
                .map_err(BackendError::io)?
                .is_dir()
            {
                continue;
            }
        }
        let mut walk = WalkBuilder::new(&folder);
        walk.max_depth(Some(1))
            .standard_filters(glob.is_some())
            .hidden(false);
        if glob.is_some() {
            walk.add_custom_ignore_filename(".rgignore")
                .overrides(overrides.clone());
        }
        for item in walk.build() {
            let entry = item.map_err(invalid)?;
            if entry.depth() == 0 {
                continue;
            }
            inspected += 1;
            if inspected > 250_000
                || (inspected.is_multiple_of(256) && (cancelled() || Instant::now() >= deadline))
            {
                return Err(capacity());
            }
            let Some(kind) = entry.file_type() else {
                continue;
            };
            if !kind.is_dir() && !kind.is_file() {
                continue;
            }
            let name = entry.file_name().to_str().ok_or_else(|| {
                BackendError::Message("live enumeration requires UTF-8 paths".into())
            })?;
            if glob.is_none() {
                if name.starts_with('.')
                    || vault::DEFAULT_IGNORED_DIRS.contains(&name)
                    || (kind.is_file() && !name.to_ascii_lowercase().ends_with(".md"))
                {
                    continue;
                }
            } else if index.is_some_and(|dir| entry.path().starts_with(dir)) {
                continue;
            }
            let mut path = format!("{current}{name}");
            check_path(&path)?;
            if kind.is_dir() {
                path.push('/');
            }
            if path.as_str() > key
                || (inclusive && path == key)
                || (kind.is_dir() && key.starts_with(&path))
            {
                pending.insert(path);
                // One extra slot for the (unique) ancestor of key.
                // Re-entering it will not consume an output key.
                if pending.len() > PAGE_KEYS + 2 {
                    pending.pop_last();
                }
            }
        }
    }
    Ok(Keys {
        paths,
        candidates: None,
    })
}

pub(crate) fn read_file(root: &Path, path: &str) -> Result<Option<String>, BackendError> {
    check_path(path)?;
    let absolute = vault::ensure_inside_vault(root, path)?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(absolute).map_err(BackendError::io)?;
    let before = file.metadata().map_err(BackendError::io)?;
    if !before.is_file() {
        return Err(BackendError::io(std::io::ErrorKind::NotFound.into()));
    }
    if before.len() > MAX_TEXT as u64 {
        return Err(BackendError::ScanTextTooLarge);
    }
    let mut bytes = Vec::with_capacity(before.len() as usize);
    (&file)
        .take(MAX_TEXT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(BackendError::io)?;
    if bytes.len() > MAX_TEXT {
        return Err(BackendError::ScanTextTooLarge);
    }
    let after = file.metadata().map_err(BackendError::io)?;
    if bytes.len() as u64 != after.len() || before.modified().ok() != after.modified().ok() {
        return Err(BackendError::Message(
            "note_changed: concurrent file modification".into(),
        ));
    }
    if bytes.contains(&0) {
        return Ok(None);
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| BackendError::Message("line search requires UTF-8 text".into()))
}

/// A provider without a currently verifiable directory index cannot assume
/// that document-ID order is path order. Stream metadata through this bounded
/// selection, dropping records and previously consumed paths immediately.
#[derive(Default)]
pub(crate) struct Window {
    paths: BTreeSet<String>,
    bytes: usize,
}

impl Window {
    pub fn offer(
        &mut self,
        range: Range<'_>,
        path: &str,
        visible: bool,
    ) -> Result<(), BackendError> {
        self.bytes += path.len() + std::mem::size_of::<String>();
        if self.bytes > 16 * 1024 * 1024 || Instant::now() >= range.deadline {
            return Err(capacity());
        }
        if visible && (path > range.key || (range.inclusive && path == range.key)) {
            check_path(path)?;
            self.paths.insert(path.to_owned());
            if self.paths.len() > PAGE_KEYS + 1 {
                self.paths.pop_last();
            }
        }
        Ok(())
    }

    pub fn finish(self) -> Keys {
        Keys {
            paths: self.paths.into_iter().collect(),
            candidates: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, time::Duration};

    #[test]
    fn sorted_catalog_seeks_and_unordered_window_stays_bounded() {
        let catalog: Vec<_> = (0..100_000).map(|i| format!("{i:06}.md")).collect();
        let range = Range {
            key: "090000.md",
            inclusive: false,
            grep: None,
            deadline: Instant::now() + Duration::from_secs(30),
        };
        let probes = Cell::new(0);
        let keys = range
            .sorted(
                &catalog,
                |p| {
                    probes.set(probes.get() + 1);
                    p.as_str()
                },
                |_| true,
            )
            .unwrap();
        assert!(probes.get() <= 20 + PAGE_KEYS + 1);
        assert_eq!(keys.paths[0], "090001.md");
        let mut window = Window::default();
        for p in catalog.iter().rev() {
            window.offer(range, p, true).unwrap();
            assert!(window.paths.len() <= PAGE_KEYS + 1);
        }
        assert_eq!(window.finish().paths, keys.paths);
        let resume = Range {
            inclusive: true,
            ..range
        };
        assert_eq!(
            resume
                .sorted(&catalog, String::as_str, |_| true)
                .unwrap()
                .paths[0],
            range.key
        );
    }
}
