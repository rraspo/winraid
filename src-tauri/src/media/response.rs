//! The protocol's reply, independent of Tauri's http types so every rule is
//! testable as plain data.

/// One reply to a `nas-stream` request. Header names keep the case they are
/// written with; lookups ignore case.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl MediaResponse {
    pub fn new(status: u16) -> MediaResponse {
        MediaResponse { status, headers: Vec::new(), body: Vec::new() }
    }

    /// Adds a header, replacing any existing one of the same name.
    pub fn with_header(mut self, name: &str, value: impl Into<String>) -> MediaResponse {
        self.headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
        self.headers.push((name.to_string(), value.into()));
        self
    }

    pub fn with_body(mut self, body: Vec<u8>) -> MediaResponse {
        self.body = body;
        self
    }

    /// The value of the first header called `name`, ignoring case.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(existing, _)| existing.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }
}
