//! Acceptance tests for the OpenSSH config scan (`ssh:scan-configs`). The
//! JavaScript parser has no test of its own, so each case here is written
//! from `parseSshConfig` and the scan loop in `electron/main.js`, including
//! what it deliberately does not do (`Include`, `Match`, `Host *`, `=`
//! syntax).

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;
use winraid_lib::setup::ssh_config::{parse_ssh_config, scan_config_files, ssh_config_candidates, SshConfigEntry};

fn home() -> PathBuf {
    PathBuf::from("/home/alice")
}

fn parse(content: &str) -> Vec<SshConfigEntry> {
    parse_ssh_config(content, &home())
}

fn entry(host: &str, port: u16, username: &str, key_path: &str, label: &str) -> SshConfigEntry {
    SshConfigEntry {
        host: host.into(),
        port,
        username: username.into(),
        key_path: key_path.into(),
        label: label.into(),
    }
}

/// Same path whatever separators the text was written with.
fn is_same_path(actual: &str, expected: &Path) -> bool {
    Path::new(actual).components().eq(expected.components())
}

fn hosts(entries: &[SshConfigEntry]) -> Vec<&str> {
    entries.iter().map(|found| found.host.as_str()).collect()
}

// ---------------------------------------------------------------------------
// parse_ssh_config
// ---------------------------------------------------------------------------

#[test]
fn a_fully_described_host_becomes_one_entry_with_an_alias_label() {
    let found = parse(
        "Host nas\n  HostName 10.0.0.1\n  Port 2222\n  User admin\n  IdentityFile ~/.ssh/id_ed25519\n",
    );

    assert_eq!(found.len(), 1);
    let only = &found[0];
    assert_eq!((only.host.as_str(), only.port, only.username.as_str()), ("10.0.0.1", 2222, "admin"));
    assert!(is_same_path(&only.key_path, &home().join(".ssh").join("id_ed25519")), "{}", only.key_path);
    assert_eq!(only.label, "nas \u{2192} 10.0.0.1:2222  (admin)");
}

#[test]
fn a_host_with_no_options_is_its_own_host_on_port_22() {
    assert_eq!(parse("Host nas.local\n"), [entry("nas.local", 22, "", "", "nas.local")]);
}

#[test]
fn the_label_leaves_out_what_is_default_or_missing() {
    // alias equal to the host: no arrow; port 22: no port; no user: no parentheses.
    assert_eq!(parse("Host 10.0.0.1\n User root\n")[0].label, "10.0.0.1  (root)");
    assert_eq!(parse("Host nas\n HostName 10.0.0.1\n")[0].label, "nas \u{2192} 10.0.0.1");
    assert_eq!(parse("Host nas\n Port 2200\n")[0].label, "nas:2200");
    assert_eq!(parse("Host nas\n Port 22\n")[0].label, "nas");
}

#[test]
fn several_names_on_one_host_line_become_one_entry_each_sharing_the_options() {
    let found = parse("Host alpha beta   gamma\n  User u\n  Port 2200\n");

    assert_eq!(
        found,
        [
            entry("alpha", 2200, "u", "", "alpha:2200  (u)"),
            entry("beta", 2200, "u", "", "beta:2200  (u)"),
            entry("gamma", 2200, "u", "", "gamma:2200  (u)"),
        ]
    );
}

#[test]
fn entries_come_out_in_file_order_across_host_blocks() {
    let found = parse("Host one\n User a\nHost two\n User b\nHost three\n");
    assert_eq!(hosts(&found), ["one", "two", "three"]);
    assert_eq!(found[0].username, "a");
    assert_eq!(found[1].username, "b");
    assert_eq!(found[2].username, "");
}

#[test]
fn wildcard_patterns_are_dropped_and_their_options_apply_to_nothing() {
    let found = parse("Host nas\n User bob\nHost *\n User eve\n Port 9999\nHost other\n HostName 10.0.0.2\n");

    assert_eq!(hosts(&found), ["nas", "10.0.0.2"]);
    assert_eq!(found[0].username, "bob", "the options of `Host *` must not reach an earlier host");
    assert_eq!(found[0].port, 22);
    assert_eq!(found[1].username, "", "nor a later one");
    assert_eq!(found[1].port, 22);
}

#[test]
fn a_wildcard_next_to_real_names_drops_only_the_wildcard() {
    assert_eq!(hosts(&parse("Host a *.lan b? c\n")), ["a", "c"]);
    assert!(parse("Host *\nHost ?\nHost web-*\n").is_empty());
}

#[test]
fn a_hostname_with_a_wildcard_drops_the_entry() {
    assert!(parse("Host weird\n HostName *.lan\n").is_empty());
    assert_eq!(hosts(&parse("Host ok\n HostName 10.0.0.3\n")), ["10.0.0.3"]);
}

#[test]
fn comments_blank_lines_tabs_windows_line_ends_and_keyword_case_are_tolerated() {
    let found = parse("# my servers\r\n\r\nhost\tnas\r\n\tHOSTNAME\t10.0.0.1\r\n  # port 1\r\n  user   admin  \r\n  PORT 2222\r\n");

    assert_eq!(found, [entry("10.0.0.1", 2222, "admin", "", "nas \u{2192} 10.0.0.1:2222  (admin)")]);
}

#[test]
fn options_before_the_first_host_line_apply_to_nothing() {
    let found = parse("User early\nPort 1234\nHost nas\n");
    assert_eq!(found, [entry("nas", 22, "", "", "nas")]);
}

#[test]
fn a_repeated_option_keeps_the_last_value() {
    let found = parse("Host nas\n HostName 10.0.0.1\n HostName 10.0.0.9\n User a\n User b\n");
    assert_eq!((found[0].host.as_str(), found[0].username.as_str()), ("10.0.0.9", "b"));
}

#[test]
fn the_last_block_is_kept_without_a_trailing_newline() {
    assert_eq!(hosts(&parse("Host a\nHost b\n User x")), ["a", "b"]);
    assert_eq!(parse("Host a\nHost b\n User x")[1].username, "x");
}

#[test]
fn the_port_is_read_like_parse_int_and_falls_back_to_22() {
    let port_of = |text: &str| parse(&format!("Host nas\n Port {text}\n"))[0].port;

    assert_eq!(port_of("2222"), 2222);
    assert_eq!(port_of("2222abc"), 2222);
    assert_eq!(port_of("abc"), 22);
    assert_eq!(port_of("0"), 22);
    assert_eq!(port_of("22"), 22);
}

#[test]
fn include_and_match_lines_are_ignored_and_no_other_file_is_read() {
    let found = parse(
        "Include ~/.ssh/other_config\nHost nas\n HostName 10.0.0.1\nInclude conf.d/*\nMatch host nas\n User ignored_keyword_only\n",
    );

    assert_eq!(hosts(&found), ["10.0.0.1"]);
}

#[test]
fn equals_sign_lines_are_not_options() {
    let found = parse("Host nas\n HostName=10.0.0.9\n User=bob\nHost=hidden\n");
    assert_eq!(found, [entry("nas", 22, "", "", "nas")]);
}

#[test]
fn a_key_path_starting_with_a_tilde_goes_under_the_home_folder() {
    let key_of = |value: &str| parse(&format!("Host nas\n IdentityFile {value}\n"))[0].key_path.clone();

    assert!(is_same_path(&key_of("~/.ssh/id_rsa"), &home().join(".ssh").join("id_rsa")));
    assert!(is_same_path(&key_of("~\\keys\\id"), &home().join("keys\\id")));
    assert!(is_same_path(&key_of("~"), &home()));
    assert!(is_same_path(&key_of("~/my keys/id"), &home().join("my keys").join("id")), "spaces in the value are kept");
}

#[test]
fn any_other_key_path_is_kept_as_written() {
    let key_of = |value: &str| parse(&format!("Host nas\n IdentityFile {value}\n"))[0].key_path.clone();

    assert_eq!(key_of("/etc/ssh/nas_key"), "/etc/ssh/nas_key");
    assert_eq!(key_of("C:\\keys\\nas"), "C:\\keys\\nas");
    assert_eq!(key_of("keys/relative"), "keys/relative");
}

#[test]
fn an_empty_or_comment_only_config_has_no_entries() {
    assert!(parse("").is_empty());
    assert!(parse("\n\n# nothing here\n   \n").is_empty());
}

#[test]
fn an_entry_serialises_to_the_object_the_renderer_reads() {
    let value = serde_json::to_value(&parse("Host nas\n HostName 10.0.0.1\n Port 2222\n User admin\n IdentityFile /k\n")[0])
        .unwrap();

    assert_eq!(
        value,
        json!({
            "host": "10.0.0.1", "port": 2222, "username": "admin", "keyPath": "/k",
            "label": "nas \u{2192} 10.0.0.1:2222  (admin)"
        })
    );
}

// ---------------------------------------------------------------------------
// ssh_config_candidates
// ---------------------------------------------------------------------------

#[test]
fn the_scan_looks_at_the_home_config_then_each_wsl_distribution() {
    let candidates = ssh_config_candidates(&home(), Some("alice"));

    assert_eq!(candidates.len(), 5);
    assert!(is_same_path(&candidates[0].to_string_lossy(), &home().join(".ssh").join("config")));
    let wsl: Vec<String> = candidates[1..].iter().map(|path| path.to_string_lossy().into_owned()).collect();
    assert_eq!(
        wsl,
        [
            r"\\wsl.localhost\Ubuntu\home\alice\.ssh\config",
            r"\\wsl.localhost\Ubuntu-22.04\home\alice\.ssh\config",
            r"\\wsl.localhost\Ubuntu-24.04\home\alice\.ssh\config",
            r"\\wsl.localhost\Debian\home\alice\.ssh\config",
        ]
    );
}

#[test]
fn without_a_known_user_only_the_home_config_is_looked_at() {
    let candidates = ssh_config_candidates(&home(), None);

    assert_eq!(candidates.len(), 1);
    assert!(is_same_path(&candidates[0].to_string_lossy(), &home().join(".ssh").join("config")));
}

// ---------------------------------------------------------------------------
// scan_config_files
// ---------------------------------------------------------------------------

fn config_file(folder: &Path, name: &str, content: impl AsRef<[u8]>) -> PathBuf {
    let path = folder.join(name);
    fs::write(&path, content).unwrap();
    path
}

#[test]
fn files_are_read_in_order_and_their_entries_joined() {
    let temp = tempfile::tempdir().unwrap();
    let first = config_file(temp.path(), "first", "Host a\n User one\n");
    let second = config_file(temp.path(), "second", "Host b\n User two\n");

    let found = scan_config_files(&[first, second], &home());

    assert_eq!(hosts(&found), ["a", "b"]);
}

#[test]
fn the_same_host_port_and_user_is_listed_once_and_the_first_one_wins() {
    let temp = tempfile::tempdir().unwrap();
    let first = config_file(temp.path(), "first", "Host nas\n HostName 10.0.0.1\n User admin\n IdentityFile /first\n");
    let second = config_file(
        temp.path(),
        "second",
        "Host alias\n HostName 10.0.0.1\n User admin\n IdentityFile /second\nHost nas2\n HostName 10.0.0.1\n User other\n",
    );

    let found = scan_config_files(&[first, second], &home());

    assert_eq!(found.len(), 2, "{found:?}");
    assert_eq!(found[0].key_path, "/first");
    assert_eq!(found[1].username, "other");
}

#[test]
fn duplicates_within_one_file_are_dropped_too() {
    let temp = tempfile::tempdir().unwrap();
    let only = config_file(temp.path(), "config", "Host a b\n HostName 10.0.0.1\n User u\n");

    let found = scan_config_files(&[only], &home());

    assert_eq!(found.len(), 1);
    assert_eq!(found[0].label, "a \u{2192} 10.0.0.1  (u)");
}

#[test]
fn a_different_port_makes_a_different_entry() {
    let temp = tempfile::tempdir().unwrap();
    let only = config_file(temp.path(), "config", "Host a\n HostName 10.0.0.1\nHost b\n HostName 10.0.0.1\n Port 2200\n");

    assert_eq!(scan_config_files(&[only], &home()).len(), 2);
}

#[test]
fn candidates_that_are_missing_or_folders_are_skipped_without_stopping_the_scan() {
    let temp = tempfile::tempdir().unwrap();
    let missing = temp.path().join("no-such-config");
    let folder = temp.path().join("config-dir");
    fs::create_dir(&folder).unwrap();
    let good = config_file(temp.path(), "good", "Host nas\n");

    let found = scan_config_files(&[missing, folder, good], &home());

    assert_eq!(hosts(&found), ["nas"]);
}

#[test]
fn a_stray_invalid_byte_does_not_cost_the_file() {
    let temp = tempfile::tempdir().unwrap();
    let mut content = b"# caf\xE9 notes\nHost nas\n User admin\n".to_vec();
    content.extend_from_slice(b"Host other\n");
    let only = config_file(temp.path(), "config", content);

    let found = scan_config_files(&[only], &home());

    assert_eq!(hosts(&found), ["nas", "other"]);
}

#[test]
fn nothing_to_scan_finds_nothing() {
    assert!(scan_config_files(&[], &home()).is_empty());
}

#[test]
fn the_home_folder_given_to_the_scan_is_where_a_tilde_key_points() {
    let temp = tempfile::tempdir().unwrap();
    let only = config_file(temp.path(), "config", "Host nas\n IdentityFile ~/.ssh/nas\n");
    let user_home = temp.path().join("user-home");

    let found = scan_config_files(&[only], &user_home);

    assert!(is_same_path(&found[0].key_path, &user_home.join(".ssh").join("nas")), "{}", found[0].key_path);
}
