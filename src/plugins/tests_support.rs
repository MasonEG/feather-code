//! Test helpers shared by the plugin tests: temporary folders and files.
use super::*;

pub(super) use crate::util::temp_dir;

pub(super) fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, content).unwrap();
}
