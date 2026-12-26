//! The file functions of Go whose results or error texts go-zenon-v1 shows to an operator.

use std::fs::{self, DirBuilder, File};
use std::io::{self, Read};
use std::path::Path;

use crate::go_fmt::{go_error_reason, go_path_error};

/// Go `filepath.Clean` for paths separated by `/`: purely lexical, a symlink before `..` is not
/// looked at.
#[must_use]
pub fn go_filepath_clean(path: &str) -> String {
    let rooted = path.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|last| *last != "..") => {
                parts.pop();
            }
            ".." if rooted => {}
            part => parts.push(part),
        }
    }
    match (rooted, parts.is_empty()) {
        (true, _) => format!("/{}", parts.join("/")),
        (false, true) => ".".into(),
        (false, false) => parts.join("/"),
    }
}

/// Go `os.ReadFile`. The error names the step that failed: a directory opens but does not read.
pub fn go_read_file(path: &Path) -> io::Result<Vec<u8>> {
    let mut file = File::open(path).map_err(|err| path_error("open", path, &err))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|err| path_error("read", path, &err))?;
    Ok(bytes)
}

/// Go `os.MkdirAll(path, 0700)`.
pub fn go_mkdir_all_0700(path: &Path) -> io::Result<()> {
    match fs::metadata(path) {
        Ok(meta) if meta.is_dir() => return Ok(()),
        Ok(_) => {
            let err = io::ErrorKind::NotADirectory.into();
            return Err(path_error("mkdir", path, &err));
        }
        Err(_) => {}
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        go_mkdir_all_0700(parent)?;
    }
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    match builder.create(path) {
        // Another process may have made it in the meantime.
        Err(_) if fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir()) => Ok(()),
        Err(err) => Err(path_error("mkdir", path, &err)),
        Ok(()) => Ok(()),
    }
}

/// Go `os.Rename`, for files: a directory is never replaced.
pub fn go_rename(from: &Path, to: &Path) -> io::Result<()> {
    let result = match fs::symlink_metadata(to) {
        Ok(meta) if meta.is_dir() => {
            Err(io::Error::new(io::ErrorKind::AlreadyExists, "file exists"))
        }
        _ => fs::rename(from, to),
    };
    result.map_err(|err| {
        let (from, to) = (from.display(), to.display());
        let reason = go_error_reason(&err);
        io::Error::new(err.kind(), format!("rename {from} {to}: {reason}"))
    })
}

/// `err` with the text of Go's `*fs.PathError`.
pub fn path_error(op: &str, path: &Path, err: &io::Error) -> io::Error {
    io::Error::new(err.kind(), go_path_error(op, path, err))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_lock::ScratchDir;

    /// Results of `filepath.Clean` (`tools/go-v1-wallet`).
    #[test]
    fn go_filepath_clean_matches_go() {
        for (path, clean) in [
            ("", "."),
            (".", "."),
            ("./", "."),
            ("..", ".."),
            ("../..", "../.."),
            ("/", "/"),
            ("//", "/"),
            ("/..", "/"),
            ("/../a", "/a"),
            ("a", "a"),
            ("a/", "a"),
            ("a//b", "a/b"),
            ("./a", "a"),
            ("a/.", "a"),
            ("a/..", "."),
            ("a/../..", ".."),
            ("a/../../b", "../b"),
            ("../a/../b", "../b"),
            ("/a/b/../../..", "/"),
            ("/a/./b//c/", "/a/b/c"),
            ("a/b/../c", "a/c"),
            ("~/a", "~/a"),
            ("a/...", "a/..."),
            ("/.a/..b", "/.a/..b"),
            ("é/../b", "b"),
        ] {
            assert_eq!(go_filepath_clean(path), clean, "{path:?}");
        }
    }

    #[test]
    fn go_read_file_names_the_failing_step() {
        let dir = ScratchDir::new("zenon-common-go-fs").expect("tempdir");
        let file = dir.path().join("file");
        fs::write(&file, b"abc").expect("write");
        assert_eq!(go_read_file(&file).expect("read"), b"abc");
        let missing = dir.path().join("missing");
        assert_eq!(
            go_read_file(&missing).unwrap_err().to_string(),
            format!("open {}: no such file or directory", missing.display())
        );
        assert_eq!(
            go_read_file(dir.path()).unwrap_err().to_string(),
            format!("read {}: is a directory", dir.path().display())
        );
    }

    #[test]
    fn go_mkdir_all_creates_private_directories() {
        let dir = ScratchDir::new("zenon-common-go-fs").expect("tempdir");
        let deep = dir.path().join("a/b/c");
        go_mkdir_all_0700(&deep).expect("create");
        go_mkdir_all_0700(&deep).expect("exists");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&deep).expect("stat").permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        let file = dir.path().join("file");
        fs::write(&file, b"").expect("write");
        for path in [file.clone(), file.join("x")] {
            assert_eq!(
                go_mkdir_all_0700(&path).unwrap_err().to_string(),
                format!("mkdir {}: not a directory", file.display())
            );
        }
    }
}
