//! Every command the renderer can invoke is ported, except the two updater
//! commands. The list of channels is `src/platform/preloadManifest.json`,
//! generated from `electron/preload.js`; `commands::PORTED` is what the
//! Tauri build answers instead of `NOT_PORTED`, and the handler list in
//! `src/lib.rs` is what actually answers.

use std::collections::BTreeSet;

use serde_json::Value;
use winraid_lib::commands::PORTED;

const MANIFEST: &str = include_str!("../../src/platform/preloadManifest.json");
const LIB_SOURCE: &str = include_str!("../src/lib.rs");

/// Commands that stay unported on purpose: the updater is replaced by the
/// Tauri updater and is a separate piece of work.
const LEFT_OUT: [&str; 2] = ["update_check", "update_install"];

fn invoke_commands() -> BTreeSet<String> {
    let entries: Vec<Value> = serde_json::from_str(MANIFEST).expect("the manifest is JSON");
    entries
        .iter()
        .filter(|entry| entry["kind"] == "invoke")
        .map(|entry| entry["command"].as_str().expect("every invoke has a command").to_string())
        .collect()
}

/// The function names listed in `tauri::generate_handler![...]` of `lib.rs`.
fn registered_handlers() -> BTreeSet<String> {
    let start = LIB_SOURCE.find("generate_handler![").expect("lib.rs registers handlers") + "generate_handler![".len();
    let end = start + LIB_SOURCE[start..].find("];").expect("the handler list ends");
    LIB_SOURCE[start..end]
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(|item| item.rsplit("::").next().unwrap().to_string())
        .collect()
}

#[test]
fn every_invoke_channel_except_the_updater_is_ported() {
    let missing: Vec<String> = invoke_commands()
        .into_iter()
        .filter(|command| !LEFT_OUT.contains(&command.as_str()))
        .filter(|command| !PORTED.contains(&command.as_str()))
        .collect();
    assert!(missing.is_empty(), "still NOT_PORTED: {missing:?}");
}

#[test]
fn ported_names_are_real_invoke_commands_listed_once() {
    let known = invoke_commands();
    let unknown: Vec<&&str> = PORTED.iter().filter(|command| !known.contains(**command)).collect();
    assert!(unknown.is_empty(), "PORTED names no renderer command: {unknown:?}");
    let distinct: BTreeSet<&&str> = PORTED.iter().collect();
    assert_eq!(distinct.len(), PORTED.len(), "a command is listed twice in PORTED");
}

#[test]
fn every_ported_command_has_a_registered_handler() {
    let handlers = registered_handlers();
    let unregistered: Vec<&&str> = PORTED.iter().filter(|command| !handlers.contains(**command)).collect();
    assert!(unregistered.is_empty(), "in PORTED but not in generate_handler!: {unregistered:?}");
}

#[test]
fn every_registered_handler_is_listed_as_ported() {
    let ported: BTreeSet<&str> = PORTED.iter().copied().collect();
    let unlisted: Vec<String> = registered_handlers().into_iter().filter(|name| !ported.contains(name.as_str())).collect();
    assert!(unlisted.is_empty(), "registered but missing from PORTED (it would answer NOT_PORTED): {unlisted:?}");
}
