//! Acceptance tests for the whole-tree walk: the command (mirroring
//! `electron/remote-tree-cmd.test.js` and the tree case of
//! `electron/trash-listings.test.js`), the output parser and the `remote:tree`
//! handler's outcome.

mod remote_common;

use remote_common::*;
use serde_json::json;
use winraid_lib::remote::listing::{EntryType, RemoteEntry};
use winraid_lib::remote::tree::{parse_tree_output, remote_tree, tree_command};

fn plain(name: &str, entry_type: EntryType, size: u64, modified: i64) -> RemoteEntry {
    RemoteEntry { name: name.into(), entry_type, size, modified, attrs: None }
}

fn command(root: &str) -> String {
    tree_command(root).unwrap_or_else(|error| panic!("{root:?} should build: {error}"))
}

// ---------------------------------------------------------------------------
// remote-tree-cmd.test.js
// ---------------------------------------------------------------------------

// 'walks the tree and prints type, size, mtime and the root-relative path'
#[test]
fn walks_the_tree_and_prints_type_size_mtime_and_the_relative_path() {
    let cmd = command("/share/media");
    assert!(cmd.contains("find '/share/media' -mindepth 1"), "{cmd}");
    assert!(cmd.contains("-not -name"));
    assert!(cmd.contains("while IFS= read -r p"));
    assert!(cmd.contains("stat -c"));
    assert!(cmd.contains("printf"));
}

// 'skips the NAS noise directories'
#[test]
fn skips_the_nas_noise_directories() {
    let cmd = command("/share/media");
    assert!(cmd.contains("@eaDir"));
    assert!(cmd.contains("#recycle"));
    assert!(cmd.contains(".@__thumb"));
}

// 'never lets a command substitution in the path reach an expandable position'
#[test]
fn never_lets_a_command_substitution_in_the_path_reach_an_expandable_position() {
    assert!(!outside_quotes(&command("/share/x$(reboot)")).contains("reboot"));
}

// 'neutralises backticks and shell metacharacters in the path'
#[test]
fn neutralises_backticks_and_shell_metacharacters_in_the_path() {
    for evil in ["/share/`reboot`", "/share/a;reboot", "/share/a|reboot", "/share/$IFS/reboot", "/share/a&reboot"] {
        assert!(!outside_quotes(&command(evil)).contains("reboot"), "{evil}");
    }
}

// 'escapes a single quote in the path so it cannot close the literal'
#[test]
fn escapes_a_single_quote_in_the_path() {
    let cmd = command("/share/a'b");
    assert!(cmd.contains("'/share/a'\\''b'"), "{cmd}");
    assert!(!outside_quotes(&cmd).contains('b'));
}

// 'strips the root as a literal prefix, not as a glob pattern'
#[test]
fn strips_the_root_as_a_literal_prefix_not_as_a_glob_pattern() {
    let cmd = command("/share/a*b");
    assert!(cmd.contains("${p#\"$root\"/}"), "{cmd}");
    assert!(!cmd.contains("${p#/share/a*b/}"));
}

// 'assigns the root from a quoted literal and normalises trailing slashes'
#[test]
fn assigns_the_root_from_a_quoted_literal_and_normalises_trailing_slashes() {
    assert!(command("/share/media/").contains("root='/share/media'"));
    assert!(command("/").contains("root='/'"));
}

// 'rejects a path with control characters rather than emitting a command'
#[test]
fn rejects_a_path_with_control_characters() {
    assert!(tree_command("/share/a\nreboot").is_err());
}

#[test]
fn prunes_the_trash_instead_of_filtering_it() {
    let cmd = command("/share/media");
    assert!(cmd.contains("-name '.winraid-trash' -prune -o"), "{cmd}");
}

#[test]
fn rejects_every_control_character_and_more_injection_shapes() {
    for bad in ["/share/a\rb", "/share/a\tb", "/share/a\u{0}b", "/share/a\u{1b}[2J", "/share/a\u{7f}"] {
        assert!(tree_command(bad).is_err(), "{bad:?}");
    }
    for evil in ["/share/\"$(reboot)\"", "/share/x' ; reboot ; echo '", "/share/${reboot}", "/share/日本語 $(reboot)"] {
        assert!(!outside_quotes(&command(evil)).contains("reboot"), "{evil}");
    }
}

// 'the tree command' > 'walks the connection folder without descending into the trash'
// Runs the real command, so it needs a POSIX shell with GNU find (skipped on
// Windows, where these commands never run: they run on the NAS).
#[cfg(unix)]
#[test]
fn the_tree_command_walks_the_connection_folder_without_descending_into_the_trash() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("photos")).unwrap();
    std::fs::write(root.join("photos").join("kept.jpg"), "kept").unwrap();
    std::fs::create_dir_all(root.join(".winraid-trash").join("entry1").join("album")).unwrap();
    std::fs::write(root.join(".winraid-trash").join("entry1").join("album").join("deleted.jpg"), "deleted").unwrap();
    std::fs::write(root.join(".winraid-trash").join("entry1").join("meta.json"), "{}").unwrap();

    let output = std::process::Command::new("sh").arg("-c").arg(command(root.to_str().unwrap())).output().unwrap();
    let mut rel_paths: Vec<String> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| line.split('\t').nth(3).unwrap_or("").to_string())
        .collect();
    rel_paths.sort();
    assert_eq!(rel_paths, ["photos", "photos/kept.jpg"]);
}

// ---------------------------------------------------------------------------
// parse_tree_output (the remote:tree handler's dirMap)
// ---------------------------------------------------------------------------

#[test]
fn groups_entries_under_their_parent_folders() {
    let stdout = "d\t4096\t1700000000\tphotos\nf\t10\t1700000001\tphotos/a.jpg\nf\t5\t1700000002\tnotes.txt\n";
    let map = parse_tree_output("/share/media", stdout);
    assert_eq!(map.len(), 2);
    assert_eq!(
        map["/share/media"],
        vec![plain("photos", EntryType::Dir, 4096, 1_700_000_000_000), plain("notes.txt", EntryType::File, 5, 1_700_000_002_000)]
    );
    assert_eq!(map["/share/media/photos"], vec![plain("a.jpg", EntryType::File, 10, 1_700_000_001_000)]);
}

#[test]
fn a_root_of_slash_roots_every_parent_at_slash() {
    let map = parse_tree_output("/", "d\t1\t1\tphotos\nf\t2\t2\tphotos/a.jpg\n");
    assert!(map.contains_key("/"));
    assert!(map.contains_key("/photos"), "{:?}", map.keys().collect::<Vec<_>>());
}

#[test]
fn a_trailing_slash_on_the_root_is_ignored() {
    let map = parse_tree_output("/share/media/", "f\t1\t1\ta.txt\n");
    assert!(map.contains_key("/share/media"), "{:?}", map.keys().collect::<Vec<_>>());
}

#[test]
fn skips_lines_without_three_tabs_or_without_a_path() {
    let map = parse_tree_output("/share", "garbage\nf\t1\t1\nf\t1\t1\t\nf\t1\t1\tok.txt\n\n");
    assert_eq!(map.len(), 1);
    assert_eq!(map["/share"], vec![plain("ok.txt", EntryType::File, 1, 1000)]);
}

#[test]
fn each_folder_lists_folders_first_then_by_name() {
    let stdout = "f\t1\t1\tzeta.txt\nd\t1\t1\tBeta\nf\t1\t1\talpha.txt\nd\t1\t1\talpha\n";
    let map = parse_tree_output("/share", stdout);
    let names: Vec<&str> = map["/share"].iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(names, ["alpha", "Beta", "alpha.txt", "zeta.txt"]);
}

#[test]
fn unparseable_numbers_read_as_zero() {
    let map = parse_tree_output("/share", "f\tbig\tlate\tx.bin\n");
    assert_eq!(map["/share"], vec![plain("x.bin", EntryType::File, 0, 0)]);
}

// ---------------------------------------------------------------------------
// remote_tree (the remote:tree handler)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_tree_refuses_a_bad_path_without_running_anything() {
    let nas = FakeNas::new();
    nas.on_exec(|_| ran(""));
    for path in ["relative", "/share/../etc", "/share/a\nreboot", ""] {
        let error = remote_tree(&*nas, path).await.unwrap_err();
        assert_eq!(error.to_string(), "Invalid remote path", "{path:?}");
    }
    assert!(nas.calls().is_empty());
}

#[tokio::test]
async fn the_tree_runs_the_command_and_returns_the_map() {
    let nas = FakeNas::new();
    nas.on_exec(|_| ran("d\t4096\t1700000000\tphotos\nf\t10\t1700000001\tphotos/a.jpg\n"));

    let outcome = remote_tree(&*nas, "/share/media").await.unwrap();

    assert_eq!(nas.commands(), [command("/share/media")]);
    assert!(!outcome.partial);
    assert_eq!(outcome.exec_capable, Some(true));
    assert_eq!(outcome.dir_map["/share/media/photos"][0].name, "a.jpg");
    assert_eq!(
        serde_json::to_value(&outcome).unwrap(),
        json!({
            "partial": false,
            "dirMap": {
                "/share/media": [{ "name": "photos", "type": "dir", "size": 4096, "modified": 1_700_000_000_000i64 }],
                "/share/media/photos": [{ "name": "a.jpg", "type": "file", "size": 10, "modified": 1_700_000_001_000i64 }]
            }
        })
    );
}

#[tokio::test]
async fn a_non_zero_exit_is_a_partial_result() {
    let nas = FakeNas::new();
    nas.on_exec(|_| {
        let mut output = exited(1, "find: '/share/media/private': Permission denied").unwrap();
        output.stdout = "f\t1\t1\tpublic.txt\n".into();
        Ok(output)
    });
    let outcome = remote_tree(&*nas, "/share/media").await.unwrap();
    assert!(outcome.partial);
    assert_eq!(outcome.dir_map["/share/media"][0].name, "public.txt");
}

#[tokio::test]
async fn an_exec_failure_fails_the_tree_with_its_message() {
    let refused = FakeNas::new();
    refused.on_exec(|_| Err(exec_refused()));
    assert_eq!(remote_tree(&*refused, "/share/media").await.unwrap_err().to_string(), "exec denied");

    let no_exec = FakeNas::new();
    assert_eq!(remote_tree(&*no_exec, "/share/media").await.unwrap_err().to_string(), "no SSH client");
}
