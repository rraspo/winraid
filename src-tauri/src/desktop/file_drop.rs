//! Resolving dropped files to local paths. The webview's drag-drop handler is
//! off (it breaks in-page drag and drop), so a dropped DOM `File` carries no
//! path. WebView2 can hand the host the real file objects when the page posts
//! them with `postMessageWithAdditionalObjects`; the shell reads their paths
//! and answers with a `file-paths` event. This module is the pure part: which
//! web messages are requests, and what the answer looks like.

use serde::{Deserialize, Serialize};

/// The event the renderer listens on for the answer.
pub const FILE_PATHS_EVENT: &str = "file-paths";

/// The `kind` of the web message the renderer posts.
const REQUEST_KIND: &str = "winraid-file-paths";

/// Longest request id accepted; the renderer sends a UUID.
const MAX_ID_LEN: usize = 64;

#[derive(Deserialize)]
struct Request {
    kind: String,
    id: String,
}

/// The id of a file-path request, or `None` for any other web message
/// (Tauri's own IPC travels the same channel and must be left alone).
pub fn parse_request(message: &str) -> Option<String> {
    let request: Request = serde_json::from_str(message).ok()?;
    (request.kind == REQUEST_KIND && !request.id.is_empty() && request.id.len() <= MAX_ID_LEN).then_some(request.id)
}

/// The `file-paths` event payload: the request id and the dropped paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FilePathsReply {
    pub id: String,
    pub paths: Vec<String>,
}

/// Builds the reply, dropping entries without a path.
pub fn reply(id: String, paths: Vec<String>) -> FilePathsReply {
    FilePathsReply { id, paths: paths.into_iter().filter(|path| !path.is_empty()).collect() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_path_request_yields_its_id() {
        assert_eq!(parse_request(r#"{"kind":"winraid-file-paths","id":"abc-123"}"#), Some("abc-123".to_string()));
    }

    #[test]
    fn other_messages_are_ignored() {
        assert_eq!(parse_request(r#"{"kind":"something-else","id":"abc"}"#), None);
        assert_eq!(parse_request(r#"{"cmd":"plugin:event|listen","id":5}"#), None);
        assert_eq!(parse_request("not json"), None);
        assert_eq!(parse_request(""), None);
    }

    #[test]
    fn a_missing_or_non_string_id_is_ignored() {
        assert_eq!(parse_request(r#"{"kind":"winraid-file-paths"}"#), None);
        assert_eq!(parse_request(r#"{"kind":"winraid-file-paths","id":7}"#), None);
        assert_eq!(parse_request(r#"{"kind":"winraid-file-paths","id":""}"#), None);
    }

    #[test]
    fn an_oversized_id_is_ignored() {
        let message = format!(r#"{{"kind":"winraid-file-paths","id":"{}"}}"#, "x".repeat(65));
        assert_eq!(parse_request(&message), None);
    }

    #[test]
    fn the_reply_drops_empty_paths_and_serializes_for_the_renderer() {
        let answer = reply("abc".into(), vec!["C:\\drop\\a.txt".into(), String::new()]);
        assert_eq!(answer.paths, vec!["C:\\drop\\a.txt".to_string()]);
        assert_eq!(serde_json::to_value(&answer).unwrap(), serde_json::json!({ "id": "abc", "paths": ["C:\\drop\\a.txt"] }));
    }
}
