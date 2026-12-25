//! Filters taken from RTK (Rust Token Killer), <https://github.com/rtk-ai/rtk>, commit a73d9bb, files
//! `src/cmds/git/git_cmd.rs` and `src/cmds/system/pipe_cmd.rs`. Apache License 2.0, see `LICENSE-RTK`.
//! Only code under that license was used, nothing from RTK's `engine` crate.
//!
//! Changed here: the diff keeps git's own header line and the lines on new, deleted, renamed and binary
//! files; search results keep their order, their indentation and lines that are not matches; files are
//! listed on one line per folder; the limits are higher; nothing is written to disk.

use std::collections::BTreeMap;

const MAX_DIFF_LINES: usize = 500;
const MAX_HUNK_LINES: usize = 100;
const MAX_LEADING_CONTEXT: usize = 3;
const MAX_MATCHES_PER_FILE: usize = 25;
const MAX_FILES_PER_DIR: usize = 40;

/// Lines a hunk header declares, and how wide the prefix of its body lines is.
struct Hunk {
    /// Lines left in each parent: one for `@@`, two for the `@@@` of a merge.
    parents: Vec<usize>,
    new: usize,
    prefix: usize,
    shown: usize,
    /// Changed lines left out.
    skipped: usize,
    context: Vec<String>,
}

impl Hunk {
    fn parse(line: &str) -> Option<Self> {
        let at_run = line.len() - line.trim_start_matches('@').len();
        if at_run < 2 {
            return None;
        }
        let (mut parents, mut new) = (Vec::new(), 0);
        for group in line[at_run..].split('@').next()?.split_whitespace() {
            let Some(rest) = group.strip_prefix(['-', '+']) else { continue };
            let count = rest.split_once(',').map_or(Some(1), |(_, c)| c.parse().ok())?;
            if group.starts_with('-') {
                parents.push(count);
            } else {
                new = count;
            }
        }
        let prefix = at_run - 1;
        if parents.len() != prefix {
            parents.resize(prefix, usize::MAX);
        }
        Some(Self { parents, new, prefix, shown: 0, skipped: 0, context: Vec::new() })
    }

    fn exhausted(&self) -> bool {
        self.new == 0 && self.parents.iter().all(|n| *n == 0)
    }

    fn consume(&mut self, markers: &[u8], add: bool, del: bool) {
        for (i, left) in self.parents.iter_mut().enumerate() {
            let column = markers.get(i).copied();
            let in_parent = if del { column == Some(b'-') } else { column != Some(b'+') };
            if in_parent {
                *left = left.saturating_sub(1);
            }
        }
        if add || !del {
            self.new = self.new.saturating_sub(1);
        }
    }

    fn close(self, out: &mut Vec<String>) {
        if self.skipped > 0 {
            out.push(format!("  ... ({} changed lines truncated)", self.skipped));
        }
    }
}

/// Drops `index`, `---` and `+++` lines and the context far before a change, and limits long hunks. What
/// comes before the first file, such as the message of `git show`, stays.
pub(super) fn compact_diff(diff: &str) -> Option<String> {
    let mut out: Vec<String> = Vec::new();
    let mut hunk: Option<Hunk> = None;
    let mut in_diff = false;
    for line in diff.lines() {
        if line.starts_with("diff --") {
            in_diff = true;
            if let Some(h) = hunk.take() {
                h.close(&mut out);
            }
            out.push(line.to_string());
        } else if !in_diff {
            out.push(line.to_string());
        } else if let Some(next) = Hunk::parse(line) {
            if let Some(h) = hunk.replace(next) {
                h.close(&mut out);
            }
            out.push(line.to_string());
        } else if let Some(h) = hunk.as_mut().filter(|h| !h.exhausted()) {
            if line.starts_with('\\') {
                continue;
            }
            let markers = &line.as_bytes()[..h.prefix.min(line.len())];
            let (add, del) = (markers.contains(&b'+'), markers.contains(&b'-'));
            h.consume(markers, add, del);
            if h.shown >= MAX_HUNK_LINES {
                h.skipped += usize::from(add || del);
            } else if add || del || h.shown > 0 {
                h.shown += 1 + h.context.len();
                out.append(&mut h.context);
                out.push(line.to_string());
            } else {
                // Only the last lines before the first change.
                if h.context.len() == MAX_LEADING_CONTEXT {
                    h.context.remove(0);
                }
                h.context.push(line.to_string());
            }
        } else if !["index ", "--- ", "+++ "].iter().any(|p| line.starts_with(p)) && !line.is_empty() && !line.starts_with('\\') {
            out.push(line.to_string());
        }
        if in_diff && out.len() >= MAX_DIFF_LINES {
            out.push("... (more changes truncated)".to_string());
            hunk = None;
            break;
        }
    }
    if let Some(h) = hunk {
        h.close(&mut out);
    }
    in_diff.then(|| out.join("\n"))
}

/// `path:line:text`, also with a Windows drive in front. A path has a dot or a slash, a letter and no
/// space, so that the time in a log line is not taken for one.
fn parse_match(line: &str) -> Option<(&str, &str, &str)> {
    let b = line.as_bytes();
    let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/');
    let skip = if drive { 2 } else { 0 };
    let colon = skip + line[skip..].find(':')?;
    let (path, (number, text)) = (&line[..colon], line[colon + 1..].split_once(':')?);
    let is_path = path.contains(['.', '/', '\\']) && path.contains(char::is_alphabetic) && !path.contains(char::is_whitespace);
    (is_path && !number.is_empty() && number.bytes().all(|c| c.is_ascii_digit())).then_some((path, number, text))
}

/// Names each file once instead of on every line.
pub(super) fn group_matches(output: &str) -> Option<String> {
    let mut out: Vec<String> = Vec::new();
    let (mut file, mut count) = ("", 0);
    let close = |out: &mut Vec<String>, count: usize| {
        if count > MAX_MATCHES_PER_FILE {
            out.push(format!("  +{} more in this file", count - MAX_MATCHES_PER_FILE));
        }
    };
    for line in output.lines() {
        let Some((path, number, text)) = parse_match(line) else {
            close(&mut out, count);
            (file, count) = ("", 0);
            out.push(line.to_string());
            continue;
        };
        if path != file {
            close(&mut out, count);
            (file, count) = (path, 0);
            out.push(format!("[file] {path}"));
        }
        count += 1;
        if count <= MAX_MATCHES_PER_FILE {
            out.push(format!("{number}:{text}"));
        }
    }
    close(&mut out, count);
    Some(out.join("\n"))
}

/// One line per folder with the names in it.
pub(super) fn group_paths(output: &str) -> Option<String> {
    let mut dirs: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut other: Vec<&str> = Vec::new();
    for line in output.lines().filter(|l| !l.trim().is_empty()) {
        if line.contains(": ") || line.ends_with(':') {
            other.push(line); // "find: x: Permission denied", "Exit code: 0"
            continue;
        }
        let (dir, name) = line.rsplit_once(['/', '\\']).unwrap_or((".", line));
        dirs.entry(dir).or_default().push(name);
    }
    let mut out: Vec<String> = other.into_iter().map(String::from).collect();
    for (dir, names) in dirs {
        let more = names.len().saturating_sub(MAX_FILES_PER_DIR);
        let more = if more > 0 { format!(", +{more} more") } else { String::new() };
        out.push(format!("{dir}/ ({}): {}{more}", names.len(), names[..names.len().min(MAX_FILES_PER_DIR)].join(", ")));
    }
    Some(out.join("\n"))
}
