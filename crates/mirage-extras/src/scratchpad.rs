//! Per-workspace Markdown scratchpads persisted as plain files.
//!
//! Each workspace owns one `ws-<id>.md` file under the store root. Writes are
//! atomic (temp file + rename) so a crash cannot truncate an existing pad.

use crate::error::{ExtrasError, ExtrasResult};
use mirage_core::WorkspaceId;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScratchpadDoc {
    pub workspace: WorkspaceId,
    pub markdown: String,
    pub updated_at_unix: u64,
}

#[derive(Debug, Clone)]
pub struct ScratchpadStore {
    root: PathBuf,
}

impl ScratchpadStore {
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    #[must_use]
    pub fn path_for(&self, workspace: WorkspaceId) -> PathBuf {
        self.root.join(format!("ws-{}.md", workspace.raw()))
    }

    /// Replace the workspace's scratchpad contents.
    pub fn save(&self, workspace: WorkspaceId, markdown: &str) -> ExtrasResult<()> {
        fs::create_dir_all(&self.root)?;
        let path = self.path_for(workspace);
        let tmp = path.with_extension("md.tmp");
        fs::write(&tmp, markdown)?;
        fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// Append one line (adding a newline if absent) to the scratchpad.
    pub fn append(&self, workspace: WorkspaceId, line: &str) -> ExtrasResult<()> {
        let mut markdown = self
            .load(workspace)?
            .map_or_else(String::new, |doc| doc.markdown);
        if !markdown.is_empty() && !markdown.ends_with('\n') {
            markdown.push('\n');
        }
        markdown.push_str(line);
        if !markdown.ends_with('\n') {
            markdown.push('\n');
        }
        self.save(workspace, &markdown)
    }

    /// Load the scratchpad, or `None` when the workspace has none yet.
    pub fn load(&self, workspace: WorkspaceId) -> ExtrasResult<Option<ScratchpadDoc>> {
        let path = self.path_for(workspace);
        match fs::read_to_string(&path) {
            Ok(markdown) => {
                let updated_at_unix = fs::metadata(&path)
                    .and_then(|meta| meta.modified())
                    .ok()
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map_or_else(now_unix, |d| d.as_secs());
                Ok(Some(ScratchpadDoc {
                    workspace,
                    markdown,
                    updated_at_unix,
                }))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(ExtrasError::Io(e)),
        }
    }

    /// All workspaces that have a scratchpad, sorted by id.
    pub fn list(&self) -> ExtrasResult<Vec<WorkspaceId>> {
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(ExtrasError::Io(e)),
        };
        let mut ids = Vec::new();
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let Some(raw) = name.strip_prefix("ws-").and_then(|n| n.strip_suffix(".md")) else {
                continue;
            };
            if let Ok(raw) = raw.parse::<u64>() {
                ids.push(WorkspaceId::new(raw));
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }

    /// Delete a scratchpad. Returns whether a file existed.
    pub fn delete(&self, workspace: WorkspaceId) -> ExtrasResult<bool> {
        match fs::remove_file(self.path_for(workspace)) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(ExtrasError::Io(e)),
        }
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let unique = format!(
                "mirage-scratch-{}-{}-{}",
                std::process::id(),
                now_unix(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            );
            let path = std::env::temp_dir().join(unique);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn save_load_round_trip() {
        let dir = TempDir::new();
        let store = ScratchpadStore::new(&dir.0);
        let ws = WorkspaceId::new(7);
        assert_eq!(store.load(ws).unwrap(), None);
        store.save(ws, "# Notes\n\n- item\n").unwrap();
        let doc = store.load(ws).unwrap().unwrap();
        assert_eq!(doc.workspace, ws);
        assert_eq!(doc.markdown, "# Notes\n\n- item\n");
        assert!(doc.updated_at_unix > 0);
    }

    #[test]
    fn append_preserves_existing_content() {
        let dir = TempDir::new();
        let store = ScratchpadStore::new(&dir.0);
        let ws = WorkspaceId::new(1);
        store.save(ws, "first").unwrap();
        store.append(ws, "second").unwrap();
        assert_eq!(store.load(ws).unwrap().unwrap().markdown, "first\nsecond\n");
    }

    #[test]
    fn list_is_sorted_and_ignores_foreign_files() {
        let dir = TempDir::new();
        let store = ScratchpadStore::new(&dir.0);
        store.save(WorkspaceId::new(9), "nine").unwrap();
        store.save(WorkspaceId::new(2), "two").unwrap();
        fs::write(dir.0.join("notes.txt"), "ignore me").unwrap();
        fs::write(dir.0.join("ws-bad.md"), "ignore me").unwrap();
        assert_eq!(
            store.list().unwrap(),
            vec![WorkspaceId::new(2), WorkspaceId::new(9)]
        );
    }

    #[test]
    fn delete_reports_existence() {
        let dir = TempDir::new();
        let store = ScratchpadStore::new(&dir.0);
        let ws = WorkspaceId::new(3);
        assert!(!store.delete(ws).unwrap());
        store.save(ws, "x").unwrap();
        assert!(store.delete(ws).unwrap());
        assert_eq!(store.load(ws).unwrap(), None);
    }

    #[test]
    fn workspaces_are_isolated_and_persist_across_instances() {
        let dir = TempDir::new();
        let ws_a = WorkspaceId::new(10);
        let ws_b = WorkspaceId::new(11);
        {
            let store = ScratchpadStore::new(&dir.0);
            store.save(ws_a, "alpha").unwrap();
            store.save(ws_b, "beta").unwrap();
        }
        let reopened = ScratchpadStore::new(&dir.0);
        assert_eq!(reopened.load(ws_a).unwrap().unwrap().markdown, "alpha");
        assert_eq!(reopened.load(ws_b).unwrap().unwrap().markdown, "beta");
        assert_eq!(reopened.path_for(ws_a).file_name().unwrap(), "ws-10.md");
    }

    #[test]
    fn list_on_missing_root_is_empty() {
        let dir = TempDir::new();
        let store = ScratchpadStore::new(dir.0.join("does-not-exist"));
        assert_eq!(store.list().unwrap(), Vec::new());
    }
}
