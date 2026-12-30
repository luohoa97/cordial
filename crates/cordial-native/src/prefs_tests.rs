use std::ffi::{c_char, c_int, CString};

unsafe extern "C" {
    fn cordial_prefs_test_commit(name: *const c_char, key: *const c_char, value: *const c_char) -> c_int;
    fn cordial_prefs_test_length_on_disk(name: *const c_char, key: *const c_char) -> usize;
}

/// A save that cannot be written must not replace the good file, and a line
/// longer than any fixed buffer must load whole. `/dev/full` behind the
/// temporary file's name is a full disk for this one file and no other.
#[test]
fn a_failed_save_keeps_the_old_file_and_a_long_value_reads_back() {
    let name = format!("cordial-prefs-test-{}", std::process::id());
    let c = |s: &str| CString::new(s).unwrap();
    let commit = |key: &str, value: &str| {
        // SAFETY: every `CString` outlives the call.
        unsafe { cordial_prefs_test_commit(c(&name).as_ptr(), c(key).as_ptr(), c(value).as_ptr()) != 0 }
    };
    // SAFETY: as above.
    let length = |key: &str| unsafe { cordial_prefs_test_length_on_disk(c(&name).as_ptr(), c(key).as_ptr()) };

    assert!(commit("long", &"a".repeat(10_000)));
    assert_eq!(length("long"), 10_000, "a long line was split or cut");

    let file = std::fs::read_dir("shared_prefs")
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.to_string_lossy().contains(&name))
        .unwrap();
    let good = std::fs::read(&file).unwrap();
    let tmp = format!("{}.tmp", file.display());
    std::os::unix::fs::symlink("/dev/full", &tmp).unwrap();

    let written = commit("new", "x");
    let meta = std::fs::symlink_metadata(&file).unwrap();
    assert!(!written, "commit() said a full disk had taken the write");
    assert!(meta.is_file() && std::fs::read(&file).unwrap() == good, "the good file was replaced");
    assert!(std::fs::symlink_metadata(&tmp).is_err(), "the temporary file was left behind");

    // The change stayed in the store, so the next save that works carries it.
    assert!(commit("later", "y"));
    assert_eq!((length("new"), length("later")), (1, 1));

    std::fs::remove_file(&file).unwrap();
    let _ = std::fs::remove_dir("shared_prefs");
}
