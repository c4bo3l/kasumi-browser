//! Portable exports of Kasumi bookmarks and history.
//!
//! Bookmarks use the Netscape bookmark HTML format understood by Chrome,
//! Edge, Firefox, and Safari. Browsers do not share a history import format,
//! so history is exported as CSV with both Unix and ISO-8601 UTC timestamps.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::config::create_private_dir_all;

use super::db::{BookmarkItem, HistoryItem};

#[derive(Debug, Default)]
pub struct ExportResult {
    pub files: Vec<PathBuf>,
    pub errors: Vec<String>,
}

impl ExportResult {
    pub fn success(&self) -> bool {
        self.errors.is_empty() && !self.files.is_empty()
    }
}

#[derive(Default)]
struct FolderNode<'a> {
    bookmarks: Vec<&'a BookmarkItem>,
    children: BTreeMap<String, FolderNode<'a>>,
}

fn escape_html(raw: &str) -> String {
    let mut escaped = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn escape_csv(raw: &str) -> String {
    // Spreadsheet applications evaluate a field as a formula when its first
    // non-whitespace character is one of = + - @ (or a tab/CR). Prefix such
    // fields with a single quote so attacker-controlled page titles cannot
    // execute as formulas when the exported history is opened.
    let formula_trigger = raw.starts_with('\t')
        || raw.starts_with('\r')
        || raw
            .chars()
            .find(|ch| !matches!(ch, ' ' | '\t' | '\n' | '\r'))
            .is_some_and(|ch| matches!(ch, '=' | '+' | '-' | '@'));
    let safe = if formula_trigger {
        format!("'{raw}")
    } else {
        raw.to_string()
    };
    if safe.chars().any(|ch| matches!(ch, ',' | '"' | '\n' | '\r')) {
        format!("\"{}\"", safe.replace('"', "\"\""))
    } else {
        safe
    }
}

/// Convert Unix epoch seconds into a compact UTC timestamp without adding a
/// date-time dependency to the shell.
pub fn format_iso_utc(epoch: u64) -> String {
    let days = (epoch / 86_400) as i64;
    let seconds = epoch % 86_400;

    // Howard Hinnant's civil_from_days algorithm, shifted to the Unix epoch.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    let year = year + if month <= 2 { 1 } else { 0 };

    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        year,
        month,
        day,
        seconds / 3_600,
        (seconds % 3_600) / 60,
        seconds % 60
    )
}

fn insert_bookmark<'a>(root: &mut FolderNode<'a>, bookmark: &'a BookmarkItem) {
    let folder = bookmark.folder.trim();
    let parts: Vec<&str> = if folder.is_empty() {
        vec!["Bookmarks"]
    } else {
        folder
            .split(" / ")
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect()
    };
    let parts = if parts.is_empty() {
        vec!["Bookmarks"]
    } else {
        parts
    };

    let mut node = root;
    for part in parts {
        node = node
            .children
            .entry(part.to_string())
            .or_insert_with(FolderNode::default);
    }
    node.bookmarks.push(bookmark);
}

fn render_folder<'a>(out: &mut String, name: &str, node: &FolderNode<'a>, depth: usize) {
    let indent = "    ".repeat(depth);
    out.push_str(&format!("{indent}<DT><H3>{}</H3>\n", escape_html(name)));
    out.push_str(&format!("{indent}<DL><p>\n"));

    let mut bookmarks = node.bookmarks.clone();
    bookmarks.sort_by(|a, b| {
        a.title
            .cmp(&b.title)
            .then_with(|| a.url.cmp(&b.url))
            .then(a.id.cmp(&b.id))
    });
    let child_indent = "    ".repeat(depth + 1);
    for bookmark in bookmarks {
        let title = if bookmark.title.trim().is_empty() {
            bookmark.url.as_str()
        } else {
            bookmark.title.as_str()
        };
        out.push_str(&format!(
            "{child_indent}<DT><A HREF=\"{}\" ADD_DATE=\"{}\">{}</A>\n",
            escape_html(&bookmark.url),
            bookmark.id.max(0),
            escape_html(title)
        ));
    }
    for (name, child) in &node.children {
        render_folder(out, name, child, depth + 1);
    }

    out.push_str(&format!("{indent}</DL><p>\n"));
}

/// Render bookmarks as a Netscape bookmark file that other browsers can import.
pub fn bookmarks_html(bookmarks: &[BookmarkItem]) -> String {
    let mut root = FolderNode::default();
    for bookmark in bookmarks {
        insert_bookmark(&mut root, bookmark);
    }

    let mut out = String::from(
        "<!DOCTYPE NETSCAPE-Bookmark-file-1>\n\
         <!-- This is an automatically generated file. -->\n\
         <META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n\
         <TITLE>Bookmarks</TITLE>\n\
         <H1>Bookmarks</H1>\n\
         <DL><p>\n",
    );
    for (name, node) in &root.children {
        render_folder(&mut out, name, node, 1);
    }
    out.push_str("</DL><p>\n");
    out
}

/// Render history as portable CSV. `last_visited_epoch` is seconds since the
/// Unix epoch; `last_visited_utc` is the same instant in ISO-8601 UTC.
pub fn history_csv(history: &[HistoryItem]) -> String {
    let mut out = String::from("url,title,visit_count,last_visited_epoch,last_visited_utc\n");
    for item in history {
        out.push_str(&format!(
            "{},{},{},{},{}\n",
            escape_csv(&item.url),
            escape_csv(&item.title),
            item.visit_count,
            item.last_visited,
            escape_csv(&format_iso_utc(item.last_visited))
        ));
    }
    out
}

/// Create a new private export file atomically without following symlinks or
/// replacing an existing path. If the base name is already taken, append a
/// numeric suffix until an exclusive create succeeds.
fn write_export_file(
    directory: &Path,
    stem: &str,
    extension: &str,
    contents: &str,
) -> std::io::Result<PathBuf> {
    for suffix in 0..1000u32 {
        let name = if suffix == 0 {
            format!("{stem}.{extension}")
        } else {
            format!("{stem}-{suffix}.{extension}")
        };
        let path = directory.join(name);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(mut file) => {
                if let Err(error) = file
                    .write_all(contents.as_bytes())
                    .and_then(|()| file.sync_all())
                {
                    let _ = fs::remove_file(&path);
                    return Err(error);
                }
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not create a unique export file",
    ))
}

/// Write the requested export files into `directory`. All disk work happens on
/// the caller's background thread; this function never touches UI state.
pub fn export_data(
    directory: &Path,
    stamp: u64,
    bookmarks: Option<&[BookmarkItem]>,
    history: Option<&[HistoryItem]>,
) -> ExportResult {
    let mut result = ExportResult::default();
    if directory.as_os_str().is_empty() || !directory.is_absolute() {
        result
            .errors
            .push("Export folder is unavailable".to_string());
        return result;
    }
    if let Err(error) = create_private_dir_all(directory) {
        result
            .errors
            .push(format!("Cannot open export folder: {error}"));
        return result;
    }

    if let Some(bookmarks) = bookmarks {
        let stem = format!("kasumi-bookmarks-{stamp}");
        match write_export_file(directory, &stem, "html", &bookmarks_html(bookmarks)) {
            Ok(path) => result.files.push(path),
            Err(error) => result
                .errors
                .push(format!("Could not export bookmarks: {error}")),
        }
    }

    if let Some(history) = history {
        let stem = format!("kasumi-history-{stamp}");
        match write_export_file(directory, &stem, "csv", &history_csv(history)) {
            Ok(path) => result.files.push(path),
            Err(error) => result
                .errors
                .push(format!("Could not export history: {error}")),
        }
    }

    result
}

#[cfg(test)]
#[path = "export/tests.rs"]
mod tests;
