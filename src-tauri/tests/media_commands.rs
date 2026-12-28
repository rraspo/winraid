//! The renderer reaches the media features through `window.winraid`, which
//! the Tauri shell builds from the generated manifest of `preload.js`. Every
//! command the media port declares must be one the invoke handler answers
//! (`commands::PORTED`) and one the renderer can call (the manifest), and
//! every event it emits must be one the renderer subscribes to.

use serde_json::Value;
use winraid_lib::commands::PORTED;
use winraid_lib::media::{COMMANDS, EVENTS, PROTOCOL_ORIGIN, PROTOCOL_SCHEME};

const MANIFEST: &str = include_str!("../../src/platform/preloadManifest.json");

fn manifest() -> Vec<Value> {
    serde_json::from_str(MANIFEST).expect("the manifest is JSON")
}

#[test]
fn every_media_command_is_answered_by_the_invoke_handler() {
    let missing: Vec<&&str> = COMMANDS.iter().filter(|command| !PORTED.contains(command)).collect();
    assert!(missing.is_empty(), "declared but not in PORTED: {missing:?}");
}

#[test]
fn every_media_command_is_reachable_from_the_renderer() {
    let known: Vec<String> = manifest().iter().filter_map(|entry| entry["command"].as_str().map(str::to_string)).collect();
    let missing: Vec<&&str> = COMMANDS.iter().filter(|command| !known.iter().any(|name| name == *command)).collect();
    assert!(missing.is_empty(), "declared but absent from preloadManifest.json: {missing:?}");
}

#[test]
fn every_media_event_has_a_renderer_subscription() {
    let channels: Vec<String> = manifest()
        .iter()
        .filter(|entry| entry["kind"] == "on")
        .filter_map(|entry| entry["channel"].as_str().map(str::to_string))
        .collect();
    let missing: Vec<&&str> = EVENTS.iter().filter(|event| !channels.iter().any(|channel| channel == *event)).collect();
    assert!(missing.is_empty(), "emitted but never subscribed to: {missing:?}");
}

#[test]
fn the_commands_are_the_snake_case_of_their_channels() {
    for entry in manifest() {
        let (Some(channel), Some(command)) = (entry["channel"].as_str(), entry["command"].as_str()) else { continue };
        if !COMMANDS.contains(&command) {
            continue;
        }
        let expected: String = channel.replace(['-', ':'], "_");
        assert_eq!(command, expected, "{channel}");
    }
}

#[test]
fn the_protocol_origin_is_the_webview2_form_of_the_scheme() {
    assert_eq!(PROTOCOL_SCHEME, "nas-stream");
    assert_eq!(PROTOCOL_ORIGIN, "http://nas-stream.localhost");
}

#[test]
fn no_command_is_declared_twice() {
    let mut seen = std::collections::HashSet::new();
    for command in COMMANDS {
        assert!(seen.insert(*command), "{command} is listed twice");
    }
}
