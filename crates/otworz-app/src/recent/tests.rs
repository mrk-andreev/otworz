use super::*;

fn paths(names: &[&str]) -> Vec<PathBuf> {
    names.iter().map(PathBuf::from).collect()
}

/// Where absolute paths start: `/a` has no drive on Windows, so it is not absolute.
const ROOT: &str = if cfg!(windows) { r"C:\" } else { "/" };

fn absolute(names: &[&str]) -> Vec<PathBuf> {
    names
        .iter()
        .map(|name| Path::new(ROOT).join(name))
        .collect()
}

// covers: FR-UI-12
#[test]
fn the_list_is_read_back_as_written() {
    let list = absolute(&["home/me/notes.md", "var/log/a b.log", "tmp/#hash"]);
    let bytes = format(&list);
    assert!(bytes.starts_with(b"# The files Otworz opened last"));
    assert_eq!(parse(&bytes), list);
    // Comments, empty lines, relative paths and doubles are left out; CR LF is fine.
    let text = format!("# mine\r\n\r\n{ROOT}a\r\nrelative/b\n{ROOT}a\n{ROOT}c");
    assert_eq!(parse(text.as_bytes()), absolute(&["a", "c"]));
}

// covers: FR-UI-12, FR-OPEN-1
#[cfg(unix)]
#[test]
fn paths_need_not_be_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let latin1 = PathBuf::from(std::ffi::OsStr::from_bytes(b"/tmp/caf\xe9.txt"));
    let list = vec![latin1.clone()];
    assert_eq!(parse(&format(&list)), list);
    // A newline in a name would make two lines, so such a path is not kept.
    let odd = PathBuf::from("/tmp/two\nlines");
    assert_eq!(parse(&format(&[odd, latin1.clone()])), vec![latin1]);
}

// covers: FR-UI-12
#[test]
fn newer_files_come_first_and_the_list_is_bounded() {
    let older: Vec<_> = (0..20).map(|n| PathBuf::from(format!("/f{n}"))).collect();
    let merged = merge(&paths(&["/new", "/f3"]), older);
    assert_eq!(merged.len(), MAX_RECENT);
    assert_eq!(merged[..4], paths(&["/new", "/f3", "/f0", "/f1"]));
    assert_eq!(merged.iter().filter(|p| **p == Path::new("/f3")).count(), 1);
}
