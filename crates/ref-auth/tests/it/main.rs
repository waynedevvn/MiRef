//! The debug-build account key file (`MIREF_ACCOUNT_KEY_FILE`) stands in for the keyring entry.

#[cfg(debug_assertions)]
#[test]
fn the_override_file_stands_in_for_the_keyring_entry() {
    let dir = tempfile::tempdir().unwrap();
    let keys = dir.path().join("override-keys.json");
    // SAFETY: one process for this test binary and no other test reads the variable.
    unsafe { std::env::set_var("MIREF_ACCOUNT_KEY_FILE", &keys) };
    let created = ref_auth::account_key_create(dir.path(), "sub-1").unwrap();
    assert!(keys.is_file(), "the override file holds the entry");
    assert!(!dir.path().join("account-key.json").exists(), "the fallback file is not used");
    assert_eq!(ref_auth::account_key_load(dir.path(), "sub-1").unwrap(), Some(created));
    unsafe { std::env::remove_var("MIREF_ACCOUNT_KEY_FILE") };
}
