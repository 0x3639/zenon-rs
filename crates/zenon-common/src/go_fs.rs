//! The file functions of Go whose results or error texts go-zenon-v1 shows to an operator.

use std::fs::{self, DirBuilder, File};
use std::io::{self, Read};
use std::path::Path;

use crate::go_fmt::{go_error_reason, go_path_error};

/// Go `filepath.Clean`: purely lexical, a symlink before `..` is not looked at.
#[must_use]
pub fn go_filepath_clean(path: &str) -> String {
    if cfg!(windows) {
        clean_windows(path)
    } else {
        clean_slashed(path)
    }
}

/// `filepath.Clean` where `/` is the only separator.
fn clean_slashed(path: &str) -> String {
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

/// `filepath.Clean` of Windows: the volume stays as it is, `/` becomes `\`.
fn clean_windows(path: &str) -> String {
    let slashed = path.replace('/', r"\");
    let (volume, rest) = slashed.split_at(windows_volume_len(&slashed));
    if rest.is_empty() {
        return if volume.starts_with(r"\\") {
            slashed
        } else {
            format!("{path}.")
        };
    }
    let clean = clean_slashed(&rest.replace('\\', "/")).replace('/', r"\");
    // Cleaning must not turn a relative path into one with a volume.
    let first = clean.split('\\').next().unwrap_or_default();
    if volume.is_empty() && !path.starts_with(&clean) {
        if first.contains(':') {
            return format!(r".\{clean}");
        }
        if clean.starts_with(r"\??") {
            return format!(r"\.{clean}");
        }
    }
    format!("{volume}{clean}")
}

/// Length of the volume (`C:`, `\\host\share`, `\\?\C:`) at the start of a path without `/`.
fn windows_volume_len(path: &str) -> usize {
    let bytes = path.as_bytes();
    let has_prefix = |prefix: &str| {
        let (head, tail) = bytes.split_at(prefix.len().min(bytes.len()));
        head.eq_ignore_ascii_case(prefix.as_bytes()) && matches!(tail.first(), None | Some(b'\\'))
    };
    // End of the `count`-th component after `start`.
    let end_of = |start: usize, count: usize| {
        let mut separators = (start..bytes.len()).filter(|i| bytes[*i] == b'\\');
        separators.nth(count - 1).unwrap_or(bytes.len())
    };
    if bytes.get(1) == Some(&b':') {
        2
    } else if has_prefix(r"\\.\UNC") {
        end_of(r"\\.\UNC\".len(), 2)
    } else if [r"\\.", r"\\?", r"\??"].into_iter().any(has_prefix) {
        end_of(4, 1)
    } else if path.starts_with(r"\\") {
        end_of(2, 2)
    } else {
        0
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
    #[cfg(unix)]
    let builder = {
        let mut builder = DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder
    };
    #[cfg(not(unix))]
    let builder = DirBuilder::new();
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
            assert_eq!(clean_slashed(path), clean, "{path:?}");
        }
    }

    /// `cleantests` and `wincleantests` of Go 1.26 `path/filepath`.
    #[test]
    fn clean_windows_matches_the_tests_of_go() {
        for (path, clean) in [
            ("", "."),
            ("abc/def", r"abc\def"),
            ("abc/./def", r"abc\def"),
            ("abc/def/ghi/../jkl", r"abc\def\jkl"),
            ("abc/../../ghi", r"..\ghi"),
            ("/../abc", r"\abc"),
            (r"c:", r"c:."),
            (r"c:\", r"c:\"),
            (r"c:\abc", r"c:\abc"),
            (r"c:abc\..\..\.\.\..\def", r"c:..\..\def"),
            (r"c:\abc\def\..\..", r"c:\"),
            (r"c:\..\abc", r"c:\abc"),
            (r"c:..\abc", r"c:..\abc"),
            (r"c:\b:\..\..\..\d", r"c:\d"),
            (r"\", r"\"),
            (r"/", r"\"),
            (r"\\i\..\c$", r"\\i\..\c$"),
            (r"\\i\..\i\c$", r"\\i\..\i\c$"),
            (r"\\i\..\I\c$", r"\\i\..\I\c$"),
            (r"\\host\share\foo\..\bar", r"\\host\share\bar"),
            (r"//host/share/foo/../baz", r"\\host\share\baz"),
            (r"\\host\share\foo\..\..\..\..\bar", r"\\host\share\bar"),
            (r"\\.\C:\a\..\..\..\..\bar", r"\\.\C:\bar"),
            (r"\\.\C:\\\\a", r"\\.\C:\a"),
            (r"\\a\b\..\c", r"\\a\b\c"),
            (r"\\a\b", r"\\a\b"),
            (r".\c:", r".\c:"),
            (r".\c:\foo", r".\c:\foo"),
            (r".\c:foo", r".\c:foo"),
            (r"//abc", r"\\abc"),
            (r"///abc", r"\\\abc"),
            (r"//abc//", r"\\abc\\"),
            (r"\\?\C:\", r"\\?\C:\"),
            (r"\\?\C:\a", r"\\?\C:\a"),
            (r"a/../c:", r".\c:"),
            (r"a\..\c:", r".\c:"),
            (r"a/../c:/a", r".\c:\a"),
            (r"a/../../c:", r"..\c:"),
            (r"foo:bar", r"foo:bar"),
            (r"/a/../??/a", r"\.\??\a"),
            // Not in there: nothing but a volume stays as it is.
            (r"/??", r"/??."),
            (r"/??/", r"/??/."),
        ] {
            assert_eq!(clean_windows(path), clean, "{path:?}");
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
