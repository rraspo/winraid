//! HTTP Range for the protocol (RFC 9110 section 14).

/// The most bytes one protocol reply carries. Tauri hands the webview a
/// complete body, so a ranged request for more is answered with a shorter 206
/// (legal: the client asks for the rest next). Measured on a real NAS: 4 MiB
/// keeps seeks at 160 to 230 ms.
pub const MAX_WINDOW_BYTES: u64 = 4 * 1024 * 1024;

/// The largest file answered whole with a 200 when the request has no Range
/// (an `<img>`, a PDF fetch). A bigger file is answered as if the request had
/// said `bytes=0-`, which is what a media element asks for next anyway.
pub const MAX_FULL_BODY_BYTES: u64 = 64 * 1024 * 1024;

/// What a `Range` header means for a file of known size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeDecision {
    /// No usable range: serve the whole file.
    Whole,
    /// Serve `start..=end` (inclusive, already clamped to the file).
    Partial { start: u64, end: u64 },
    /// Nothing of the file is in range: answer 416.
    Unsatisfiable,
}

/// Decides a `Range` header against a file of `size` bytes.
///
/// - Absent, empty, a unit other than `bytes` (case-insensitive), a syntax
///   error (`bytes=abc`, `bytes=5-2`, `bytes=-`, `bytes=`) or several ranges
///   (`bytes=0-1,5-6`): [`RangeDecision::Whole`]. A server may ignore a Range
///   it cannot serve (RFC 9110 14.2); only a well-formed single range that
///   misses the file is a 416.
/// - `bytes=a-b`: from `a` to `b`, `b` clamped to the last byte (a range that
///   runs past the end is shortened, not refused). `a >= size` is
///   unsatisfiable.
/// - `bytes=a-`: from `a` to the last byte; `a >= size` is unsatisfiable.
/// - `bytes=-n` (suffix): the last `n` bytes, the whole file when `n >= size`;
///   `n == 0` is unsatisfiable.
/// - A file of size 0 has no satisfiable range at all.
/// - A number too large for `u64`: as a start it is unsatisfiable, as an end
///   it clamps to the last byte.
pub fn parse_range(_header: Option<&str>, _size: u64) -> RangeDecision {
    todo!("decide the range")
}

/// How a reply is shaped once the range and the reply cap are applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyPlan {
    /// 200 with the whole file (`size` bytes, possibly 0).
    Full { size: u64 },
    /// 206 with `start..=end` of a file of `size` bytes.
    Partial { start: u64, end: u64, size: u64 },
    /// 416 for a file of `size` bytes.
    Unsatisfiable { size: u64 },
}

/// [`parse_range`] with the reply cap applied:
///
/// - `Partial` whose length exceeds [`MAX_WINDOW_BYTES`] is shortened to
///   exactly that many bytes from `start`.
/// - `Whole` of a file up to [`MAX_FULL_BODY_BYTES`] (an empty file included)
///   is `Full`; a bigger one is `Partial { start: 0, end: MAX_WINDOW_BYTES - 1 }`.
pub fn plan_body(_header: Option<&str>, _size: u64) -> BodyPlan {
    todo!("plan the reply body")
}

/// The `Content-Range` value: `bytes start-end/size` for a partial reply,
/// `bytes */size` for a 416, `None` for a whole-file reply.
pub fn content_range(_plan: &BodyPlan) -> Option<String> {
    todo!("format Content-Range")
}
