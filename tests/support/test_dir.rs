use std::ffi::OsStr;
use std::ops::Deref;
use std::path::{Path, PathBuf};

/// A temporary test folder removed automatically when dropped.
pub(crate) struct TestDir(PathBuf);

impl TestDir {
    pub(crate) fn new(path: PathBuf) -> Self {
        // A previous process may have left a folder with the same name.
        // Only remove a directory this test actually created.
        let mut candidate = path.clone();
        let mut suffix = 0;
        loop {
            match std::fs::create_dir(&candidate) {
                Ok(()) => return Self(candidate),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    suffix += 1;
                    candidate = path.with_extension(suffix.to_string());
                }
                Err(err) => panic!("failed to create {}: {err}", candidate.display()),
            }
        }
    }

    pub(crate) fn as_path(&self) -> &Path {
        &self.0
    }
}

impl Deref for TestDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TestDir {
    fn as_ref(&self) -> &Path {
        self.as_path()
    }
}

impl AsRef<OsStr> for TestDir {
    fn as_ref(&self) -> &OsStr {
        self.0.as_os_str()
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        if let Err(err) = std::fs::remove_dir_all(&self.0)
            && err.kind() != std::io::ErrorKind::NotFound
            && !std::thread::panicking()
        {
            panic!("failed to remove test temp dir {}: {err}", self.0.display());
        }
    }
}

#[test]
fn dropping_a_fixture_removes_only_its_own_directory() {
    let name = format!("bigsister-fixture-{}", std::process::id());
    let first = TestDir::new(std::env::temp_dir().join(name));
    let sentinel = first.join("keep");
    std::fs::write(&sentinel, "untouched").unwrap();
    let other = TestDir::new(first.as_path().to_owned());
    let path = other.as_path().to_owned();
    assert_ne!(first.as_path(), path);
    std::fs::write(path.join("nested"), "fixture").unwrap();
    drop(other);
    assert!(!path.exists());
    assert_eq!(std::fs::read_to_string(sentinel).unwrap(), "untouched");
}
