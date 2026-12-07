//! D2: the resources a relation of the task structure holds on, observed as
//! content (execution plan §29, §31). A relation's dependency edge records
//! what the resource looked like when the relation was registered or last
//! reviewed; the current view compares that with the resource now and says
//! which relation needs recheck because of which resource. The agent declares
//! the dependency; the environment fills and compares the content. Digests stay
//! here: the model sees the resource name, that it changed, and a short token
//! it cites when it reviews.
//!
//! Resources: a file by relative path (git or dataset workspace; a dataset
//! file must be listed in its manifest); `dataset` (the dataset version) and
//! `schema` (the schema version) in a dataset workspace. Directories, APIs and
//! external services are not resources here; a relation without declared
//! dependencies is unknown, never "unaffected".

use crate::task_structure::Resources;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

/// Files larger than this are not observed (refused, not hashed partially).
const RESOURCE_LIMIT: u64 = 16 * 1024 * 1024;

/// One query's observer: every resource is read once however many edges
/// name it (§31 (4)).
pub struct Observer<'a> {
    workspace: &'a Path,
    cache: RefCell<BTreeMap<String, Result<Value, String>>>,
    identity: std::cell::OnceCell<Option<Value>>,
}

impl<'a> Observer<'a> {
    pub fn new(workspace: &'a Path) -> Self {
        Observer {
            workspace,
            cache: RefCell::new(BTreeMap::new()),
            identity: std::cell::OnceCell::new(),
        }
    }
}

impl Resources for Observer<'_> {
    fn identity(&self) -> Option<Value> {
        // Read once per query however many relations are registered.
        self.identity
            .get_or_init(|| {
                crate::git_basis::identity(self.workspace).ok().map(
                    |i| json!({"head": i["head"], "dirty_fingerprint": i["dirty_fingerprint"]}),
                )
            })
            .clone()
    }

    fn observe(&self, resource: &str) -> Result<Value, String> {
        if let Some(seen) = self.cache.borrow().get(resource) {
            return seen.clone();
        }
        let observed = observe(self.workspace, resource);
        self.cache
            .borrow_mut()
            .insert(resource.to_owned(), observed.clone());
        observed
    }
}

/// `{kind: path|dataset|schema, content: <digest or version string, null when
/// the file is absent>}` for one resource, read now.
pub fn observe(workspace: &Path, resource: &str) -> Result<Value, String> {
    if crate::dataset_basis::detect(workspace) {
        return crate::dataset_basis::resource(workspace, resource);
    }
    if matches!(resource, "dataset" | "schema") {
        return Err("resource_unsupported:not_a_dataset".into());
    }
    if !crate::task_structure::relative_path(resource) || resource.ends_with('/') {
        return Err("resource_unsupported:path".into());
    }
    let path = workspace.join(resource);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok(json!({"kind":"path","content":Value::Null}))
        }
        Err(_) => Err("resource_unavailable".into()),
        Ok(meta) if meta.file_type().is_symlink() || meta.is_dir() => {
            Err("resource_unsupported:not_a_file".into())
        }
        Ok(meta) if meta.len() > RESOURCE_LIMIT => Err("resource_too_large".into()),
        Ok(_) => {
            let raw = fs::read(&path).map_err(|_| "resource_unavailable".to_string())?;
            Ok(json!({"kind":"path","content":crate::checkpoint_format::digest(&raw)}))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(std::path::PathBuf);
    impl Dir {
        fn new(name: &str) -> Dir {
            let path =
                std::env::temp_dir().join(format!("cord-resource-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Dir(path)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_file_is_its_digest_and_an_absent_file_is_null() {
        let dir = Dir::new("digest");
        fs::write(dir.path().join("a.txt"), b"one").unwrap();
        let a = observe(dir.path(), "a.txt").unwrap();
        assert_eq!(a["kind"], "path");
        assert_eq!(a["content"], crate::checkpoint_format::digest(b"one"));
        assert_eq!(
            observe(dir.path(), "gone.txt").unwrap()["content"],
            Value::Null
        );
        fs::create_dir(dir.path().join("d")).unwrap();
        assert_eq!(
            observe(dir.path(), "d").unwrap_err(),
            "resource_unsupported:not_a_file"
        );
        assert_eq!(
            observe(dir.path(), "../x").unwrap_err(),
            "resource_unsupported:path"
        );
        assert_eq!(
            observe(dir.path(), "dataset").unwrap_err(),
            "resource_unsupported:not_a_dataset"
        );
    }

    #[test]
    fn the_observer_reads_each_resource_once() {
        let dir = Dir::new("once");
        fs::write(dir.path().join("a.txt"), b"one").unwrap();
        let observer = Observer::new(dir.path());
        let first = observer.observe("a.txt").unwrap();
        fs::write(dir.path().join("a.txt"), b"two").unwrap();
        assert_eq!(observer.observe("a.txt").unwrap(), first);
    }
}
