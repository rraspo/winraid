//! Listing one remote folder: the one-process `find -printf` listing, its
//! `sftp.readdir` fallback, the browser's ordering, and a paged form for
//! folders with tens of thousands of entries. Mirrors `electron/remote-list.js`
//! and the `remote:list` handler.

use std::cmp::Ordering;
use std::ops::ControlFlow;

use serde::Serialize;

use super::shell_quote::{sh_quote, ShellQuoteError};
use super::trash::TRASH_DIR;
use super::{check_remote_path, DirItem, RemoteError, RemoteSession, SessionError, SessionErrorKind, S_IFDIR, S_IFMT};

/// `"dir"` or `"file"`; symlinks and every other type list as files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryType {
    Dir,
    File,
}

/// The attributes the widened listing carries beyond type/size/mtime/name.
/// Each is null (never `""`, never a number standing in for a name) when the
/// source cannot supply it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EntryAttrs {
    /// Permission bits as an octal string (`"644"`).
    pub mode: Option<String>,
    pub owner: Option<String>,
    pub group: Option<String>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    /// A symlink's target; null for anything that is not a link.
    pub target: Option<String>,
}

/// One listed entry: `{ name, type, size, modified }` plus, when the source
/// carried them, the [`EntryAttrs`] keys flattened in. `modified` is
/// milliseconds since the epoch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemoteEntry {
    pub name: String,
    #[serde(rename = "type")]
    pub entry_type: EntryType,
    pub size: u64,
    pub modified: i64,
    #[serde(flatten)]
    pub attrs: Option<EntryAttrs>,
}

/// The one-process listing command (`listCommand`):
///
/// `find -L <quoted path> -mindepth 1 -maxdepth 1 -not -name '.*' -not -name '@eaDir'
/// -not -name '#recycle' -not -name '.@__thumb' -printf
/// '%y\t%s\t%T@\t%f\t%m\t%u\t%g\t%U\t%G\t%l\n'`
///
/// with the path quoted by [`crate::remote::shell_quote::sh_quote`]. No
/// per-file shell loop, `stat` or `basename`. Unlike the JS (which only
/// escaped quotes), a path with control characters is refused here; the
/// listing then goes straight to the readdir fallback.
pub fn list_command(remote_path: &str) -> Result<String, ShellQuoteError> {
    let quoted = sh_quote(remote_path)?;
    Ok(format!(
        "find -L {quoted} -mindepth 1 -maxdepth 1 -not -name '.*' -not -name '@eaDir' -not -name '#recycle' \
         -not -name '.@__thumb' -printf '%y\\t%s\\t%T@\\t%f\\t%m\\t%u\\t%g\\t%U\\t%G\\t%l\\n'"
    ))
}

/// `parseInt(text, 10)`: optional sign and leading digits, `None` for NaN.
pub(crate) fn parse_int_prefix(text: &str) -> Option<i64> {
    let trimmed = text.trim_start();
    let (negative, digits) = match trimmed.as_bytes().first() {
        Some(b'-') => (true, &trimmed[1..]),
        Some(b'+') => (false, &trimmed[1..]),
        _ => (false, trimmed),
    };
    let end = digits.bytes().position(|byte| !byte.is_ascii_digit()).unwrap_or(digits.len());
    let value: i64 = digits[..end].parse().ok()?;
    Some(if negative { -value } else { value })
}

/// `parseFloat(text) || 0`, finite values only.
pub(crate) fn parse_float_or_zero(text: &str) -> f64 {
    let trimmed = text.trim();
    let parsed = trimmed.parse::<f64>().ok().or_else(|| {
        // parseFloat reads the longest numeric prefix.
        (1..trimmed.len()).rev().filter(|end| trimmed.is_char_boundary(*end)).find_map(|end| trimmed[..end].parse::<f64>().ok())
    });
    match parsed {
        Some(value) if value.is_finite() => value,
        _ => 0.0,
    }
}

fn size_of(text: &str) -> u64 {
    parse_int_prefix(text).and_then(|value| u64::try_from(value).ok()).unwrap_or(0)
}

/// One `find -printf` line, or `None` when it is skipped.
pub(crate) fn parse_list_line(line: &str) -> Option<RemoteEntry> {
    if line.is_empty() {
        return None;
    }
    let parts: Vec<&str> = line.split('\t').collect();
    if parts.len() < 4 {
        return None;
    }
    let (type_text, name) = (parts[0], parts[3]);
    if type_text.is_empty() || name.is_empty() || name == "." {
        return None;
    }
    let column = |index: usize| parts.get(index).copied().filter(|value| !value.is_empty()).map(str::to_string);
    let id_column = |index: usize| {
        parts.get(index).and_then(|value| parse_int_prefix(value)).and_then(|value| u32::try_from(value).ok())
    };
    let attrs = (parts.len() > 4).then(|| EntryAttrs {
        mode: column(4),
        owner: column(5),
        group: column(6),
        uid: id_column(7),
        gid: id_column(8),
        target: column(9),
    });
    Some(RemoteEntry {
        name: name.to_string(),
        entry_type: if type_text == "d" { EntryType::Dir } else { EntryType::File },
        size: size_of(parts[1]),
        modified: (parse_float_or_zero(parts[2]) * 1000.0).round() as i64,
        attrs,
    })
}

fn readdir_entry(item: &DirItem) -> RemoteEntry {
    let mode = item.attrs.mode.unwrap_or(0);
    RemoteEntry {
        name: item.filename.clone(),
        entry_type: if mode & S_IFMT == S_IFDIR { EntryType::Dir } else { EntryType::File },
        size: item.attrs.size.unwrap_or(0),
        modified: item.attrs.mtime.unwrap_or(0) as i64 * 1000,
        attrs: Some(EntryAttrs {
            mode: Some(format!("{:o}", mode & 0o7777)),
            owner: None,
            group: None,
            uid: item.attrs.uid,
            gid: item.attrs.gid,
            target: None,
        }),
    }
}

/// How the exec channel's failure bears on `exec_capable`.
pub(crate) fn exec_capability_after(error: &SessionError) -> Option<bool> {
    match error.kind {
        SessionErrorKind::ExecUnavailable => None,
        _ => Some(false),
    }
}

/// Parses `find -printf` output (`parseListOutput`). Per line, tab-separated:
/// type, size, mtime (fractional seconds), name, then optionally mode, owner,
/// group, uid, gid, target.
///
/// - Empty lines, lines with fewer than four columns, a blank type, and a
///   blank or `.` name are skipped.
/// - Type `d` is a dir; anything else a file. Size parses as an integer (0
///   when it does not); `modified` is `round(mtime * 1000)` (0 when it does
///   not parse).
/// - A four-column line yields `attrs: None`. A longer line yields
///   `Some(EntryAttrs)`, each blank column null and uid/gid null when not
///   integers.
/// - Names keep spaces and everything else between the tabs.
pub fn parse_list_output(stdout: &str) -> Vec<RemoteEntry> {
    stdout.split('\n').filter_map(parse_list_line).collect()
}

/// Maps an `sftp.readdir` listing into entries (`readdirEntries`).
///
/// The app's trash (`.winraid-trash`) is dropped by name. Type is dir when the
/// mode's type bits are `S_IFDIR`, file otherwise; size and mtime default to
/// 0 (`modified` = mtime * 1000). `attrs` is always `Some`: `mode` is
/// `(mode & 0o7777)` in octal (`"0"` when absent), uid/gid as reported (null
/// when absent), and owner, group and target always null, since readdir
/// cannot resolve names or read links.
pub fn readdir_entries(items: &[DirItem]) -> Vec<RemoteEntry> {
    items.iter().filter(|item| item.filename != TRASH_DIR).map(readdir_entry).collect()
}

/// The browser's name order, standing in for `a.name.localeCompare(b.name)`:
/// case-insensitive (Unicode lowercase), with the lowercase spelling first
/// when two names differ only in case (`a` < `A` < `b`), and digits compared
/// as text, not numbers (`file10` < `file2`).
pub fn compare_names(left: &str, right: &str) -> Ordering {
    left.to_lowercase()
        .cmp(&right.to_lowercase())
        .then_with(|| left.chars().map(char::is_uppercase).cmp(right.chars().map(char::is_uppercase)))
        .then_with(|| left.cmp(right))
}

/// Directories first, then [`compare_names`].
pub(crate) fn compare_entries(left: &RemoteEntry, right: &RemoteEntry) -> Ordering {
    let rank = |entry: &RemoteEntry| if entry.entry_type == EntryType::Dir { 0 } else { 1 };
    rank(left).cmp(&rank(right)).then_with(|| compare_names(&left.name, &right.name))
}

/// What `remote:list` hands the renderer (the handler's `sortEntries`):
/// dot-names dropped, directories first, then [`compare_names`].
pub fn sort_for_browser(entries: Vec<RemoteEntry>) -> Vec<RemoteEntry> {
    let mut kept: Vec<RemoteEntry> = entries.into_iter().filter(|entry| !entry.name.starts_with('.')).collect();
    kept.sort_by(compare_entries);
    kept
}

/// A full listing and what it learned about the connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListOutcome {
    /// Sorted for the browser ([`sort_for_browser`]).
    pub entries: Vec<RemoteEntry>,
    /// Whether the exec channel opened: `Some(true)` when the find command
    /// ran (whatever its exit code), `Some(false)` when the channel was
    /// refused or lost, `None` when the connection has no exec at all or the
    /// command was never attempted. Cached by the pool for
    /// `remote:exec-capable`.
    pub exec_capable: Option<bool>,
}

/// Lists one remote folder (`remote:list`).
///
/// `remote_path` failing `validate_remote_path` is `Refused("Invalid remote
/// path")` with no session call. Then [`list_command`] runs over exec; exit 0
/// with non-blank stdout is parsed with [`parse_list_output`]. Any other
/// outcome (non-zero exit, blank output, no exec, refused channel, an
/// unquotable path) falls back to `read_dir` and [`readdir_entries`]; a
/// readdir failure fails the listing with its message.
pub async fn list_directory<S: RemoteSession>(session: &S, remote_path: &str) -> Result<ListOutcome, RemoteError> {
    check_remote_path(remote_path)?;
    let mut exec_capable = None;
    if let Ok(command) = list_command(remote_path) {
        match session.exec(&command).await {
            Ok(output) => {
                exec_capable = Some(true);
                if output.code == 0 && !output.stdout.trim().is_empty() {
                    let entries = sort_for_browser(parse_list_output(&output.stdout));
                    return Ok(ListOutcome { entries, exec_capable });
                }
            }
            Err(error) => exec_capable = exec_capability_after(&error),
        }
    }
    let items = session.read_dir(remote_path).await?;
    Ok(ListOutcome { entries: sort_for_browser(readdir_entries(&items)), exec_capable })
}

/// One page of a paged listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListPage {
    /// 0 for the first page.
    pub index: usize,
    /// At most the page size, in server order (not sorted), dot-names and the
    /// trash already dropped.
    pub entries: Vec<RemoteEntry>,
}

/// How a paged listing ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PagedListSummary {
    /// Entries delivered across all pages.
    pub total: usize,
    /// As [`ListOutcome::exec_capable`].
    pub exec_capable: Option<bool>,
    /// True when `on_page` returned `Break` and the listing stopped early.
    pub stopped: bool,
    /// True when find exited non-zero after it had already delivered
    /// entries: what arrived is kept, no fallback runs and no page repeats.
    pub partial: bool,
}

/// Page callback of [`list_directory_paged`]; `Break` stops the listing.
pub type PageFn<'a> = &'a mut (dyn FnMut(ListPage) -> ControlFlow<()> + Send);

/// Lists one remote folder page by page, so a folder of tens of thousands of
/// entries reaches the renderer without the whole listing being built first.
///
/// Same path check and the same find-then-readdir choice as
/// [`list_directory`], but streamed: find's stdout is parsed line by line as
/// it arrives ([`RemoteSession::exec_streamed`]) and readdir is read one batch
/// at a time ([`RemoteSession::read_dir_batched`]). A page is handed to
/// `on_page` as soon as `page_size` entries are ready (the last page may be
/// shorter; an empty folder delivers no page), so no more than one page plus
/// one session chunk or batch is ever held. When `on_page` returns `Break`
/// the session stream is closed at once and nothing more is pulled.
///
/// Find exiting non-zero before delivering any entry falls back to readdir;
/// after delivering some it ends with `partial: true`. `page_size` 0 is
/// treated as 1.
pub async fn list_directory_paged<S: RemoteSession>(
    session: &S,
    remote_path: &str,
    page_size: usize,
    on_page: PageFn<'_>,
) -> Result<PagedListSummary, RemoteError> {
    check_remote_path(remote_path)?;
    let mut pager = Pager { page_size: page_size.max(1), buffer: Vec::new(), index: 0, delivered: 0, produced: 0, stopped: false };
    let mut exec_capable = None;

    if let Ok(command) = list_command(remote_path) {
        let mut pending: Vec<u8> = Vec::new();
        let streamed = session
            .exec_streamed(&command, &mut |chunk: &[u8]| {
                pending.extend_from_slice(chunk);
                while let Some(newline) = pending.iter().position(|byte| *byte == b'\n') {
                    let line: Vec<u8> = pending.drain(..=newline).collect();
                    let text = String::from_utf8_lossy(&line[..line.len() - 1]);
                    if let Some(entry) = parse_list_line(&text) {
                        if pager.push(entry, &mut *on_page).is_break() {
                            return ControlFlow::Break(());
                        }
                    }
                }
                ControlFlow::Continue(())
            })
            .await;
        if pager.stopped {
            return Ok(pager.summary(Some(true), false));
        }
        let (capable, failed) = match streamed {
            Ok(code) => (Some(true), code != 0),
            Err(error) => (exec_capability_after(&error), true),
        };
        exec_capable = capable;
        if capable == Some(true) && !pending.is_empty() {
            if let Some(entry) = parse_list_line(&String::from_utf8_lossy(&pending)) {
                let _ = pager.push(entry, &mut *on_page);
            }
        }
        if pager.produced > 0 {
            if !pager.stopped {
                let _ = pager.flush(&mut *on_page);
            }
            return Ok(pager.summary(exec_capable, failed && !pager.stopped));
        }
    }

    session
        .read_dir_batched(remote_path, &mut |batch: Vec<DirItem>| {
            for item in &batch {
                if item.filename == TRASH_DIR {
                    continue;
                }
                if pager.push(readdir_entry(item), &mut *on_page).is_break() {
                    return ControlFlow::Break(());
                }
            }
            ControlFlow::Continue(())
        })
        .await?;
    if !pager.stopped {
        let _ = pager.flush(&mut *on_page);
    }
    Ok(pager.summary(exec_capable, false))
}

/// Collects entries into pages of `page_size` and hands each one out.
struct Pager {
    page_size: usize,
    buffer: Vec<RemoteEntry>,
    index: usize,
    delivered: usize,
    produced: usize,
    stopped: bool,
}

impl Pager {
    fn push(
        &mut self,
        entry: RemoteEntry,
        on_page: &mut (dyn FnMut(ListPage) -> ControlFlow<()> + Send),
    ) -> ControlFlow<()> {
        if self.stopped {
            return ControlFlow::Break(());
        }
        if entry.name.starts_with('.') {
            return ControlFlow::Continue(());
        }
        self.produced += 1;
        self.buffer.push(entry);
        if self.buffer.len() >= self.page_size {
            self.flush(on_page)
        } else {
            ControlFlow::Continue(())
        }
    }

    fn flush(&mut self, on_page: &mut (dyn FnMut(ListPage) -> ControlFlow<()> + Send)) -> ControlFlow<()> {
        if self.buffer.is_empty() {
            return ControlFlow::Continue(());
        }
        let entries = std::mem::take(&mut self.buffer);
        self.delivered += entries.len();
        let index = self.index;
        self.index += 1;
        let flow = on_page(ListPage { index, entries });
        if flow.is_break() {
            self.stopped = true;
        }
        flow
    }

    fn summary(&self, exec_capable: Option<bool>, partial: bool) -> PagedListSummary {
        PagedListSummary { total: self.delivered, exec_capable, stopped: self.stopped, partial }
    }
}
