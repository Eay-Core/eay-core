//! Antigravity (app, IDE and CLI) keeps a SQLite file per conversation. Table `gen_metadata` has a protobuf
//! message per model call. What the fields mean was checked on several months of real calls in 2026:
//!
//! | Field | Meaning |
//! |---|---|
//! | `1.4.2`, `1.4.5` | Input tokens not from the cache, and from the cache |
//! | `1.4.3` | Output tokens, always `1.4.9` (thinking) + `1.4.10` (answer) |
//! | `1.4.6` | Who answered: 24 Gemini, 26 Claude, 31 a gateway |
//! | `1.4.11` | Id of the response, unique. The IDE has a copy of the app's conversations with the same ids |
//! | `1.9.4.1` | Unix time of the request; missing in newer versions |
//! | `1.19`, `1.21` | Model id, and the name shown to the user such as `Gemini 3.8 Flash (High)` |
//! | `2` | Steps of the call. `steps.metadata` field `1.1` is the time a step began, equal to `1.9.4.1` |
//!
//! The other fields hold the conversation. They are skipped by their length and never decoded.

use super::{wal, Call};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::path::{Path, PathBuf};

pub(super) fn databases(folder: &Path) -> Vec<PathBuf> {
    let files = ["antigravity", "antigravity-ide", "antigravity-cli"].iter().filter_map(|app| {
        let files = std::fs::read_dir(folder.join(app).join("conversations")).ok()?;
        Some(files.flatten().map(|f| f.path()).filter(|p| p.extension().is_some_and(|e| e == "db")))
    });
    files.flatten().collect()
}

/// The calls that went to Google directly, and how many were left out as not understood.
pub(super) fn read(file: &Path) -> Result<(Vec<Call>, usize), String> {
    let conn = open(file)?;
    let err = |e: rusqlite::Error| e.to_string();
    // One snapshot for both tables, while Antigravity may be writing.
    let tx = conn.unchecked_transaction().map_err(err)?;
    let mut records = tx.prepare("SELECT data FROM gen_metadata ORDER BY idx").map_err(err)?;
    let mut step = tx.prepare("SELECT metadata FROM steps WHERE idx = ?1").map_err(err)?;
    let mut step_time = |idx: u64| -> Option<u64> {
        let metadata: Vec<u8> = step.query_row([idx as i64], |r| r.get(0)).optional().ok()??;
        Message(&metadata).message(1)?.number(1)
    };
    let (mut calls, mut skipped) = (Vec::new(), 0);
    let mut rows = records.query([]).map_err(err)?;
    while let Some(row) = rows.next().map_err(err)? {
        let data: Vec<u8> = row.get(0).map_err(err)?;
        match call(Message(&data), &mut step_time) {
            Some(Found::Call(call)) => calls.push(call),
            Some(Found::NotOurs) => {}
            None => skipped += 1,
        }
    }
    Ok((calls, skipped))
}

/// Never writes to the file and never waits for Antigravity.
fn open(file: &Path) -> Result<Connection, String> {
    let mut url = reqwest::Url::from_file_path(file).map_err(|()| "not an absolute path")?;
    // Without a log file nobody has the database open. SQLite then wants to create one, unless told that
    // nothing will change.
    url.set_query(Some(if wal(file).exists() { "mode=ro" } else { "mode=ro&immutable=1" }));
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(url.as_str(), flags).map_err(|e| e.to_string())?;
    conn.busy_timeout(std::time::Duration::ZERO).map_err(|e| e.to_string())?;
    Ok(conn)
}

enum Found {
    Call(Call),
    /// Went through a gateway, which has its own row, or has no answer.
    NotOurs,
}

/// None if anything is not as described above.
fn call(record: Message, step_time: &mut impl FnMut(u64) -> Option<u64>) -> Option<Found> {
    let generation = record.message(1)?;
    let Some(usage) = generation.message(4).filter(|u| !u.0.is_empty()) else { return Some(Found::NotOurs) };
    let number = |field| usage.number(field).unwrap_or(0);
    match number(6) {
        24 | 26 => {}
        0 | 31 => return Some(Found::NotOurs),
        _ => return None,
    }
    let (fresh, output, cached) = (number(2), number(3), number(5));
    if output != number(9).checked_add(number(10))? || fresh.max(output).max(cached) > 100_000_000 {
        return None;
    }
    let started = generation.message(9).and_then(|m| m.message(4)?.number(1));
    let ts = started.or_else(|| step_time(varint(&mut record.bytes(2)?)?))?;
    // 2025 to 2100, so that another unit or field is not taken for the time.
    if !(1_735_689_600..4_102_444_800).contains(&ts) {
        return None;
    }
    let id = usage.text(11).filter(|id| !id.is_empty() && id.len() <= 100)?;
    let model = model(generation.text(19), generation.text(21))?;
    Some(Found::Call(Call {
        id: format!("agy_{id}"),
        ts: ts as f64,
        model,
        input_tokens: (fresh + cached) as i64,
        output_tokens: output as i64,
        cached_tokens: cached as i64,
    }))
}

/// Google's ids are partly internal (`gemini-pro-a`), so the shown name is used if it has a known price:
/// `Gemini 3.1 Pro (High)` is `gemini-3.1-pro`.
fn model(id: Option<&str>, shown: Option<&str>) -> Option<String> {
    let shown = shown.map(|name| {
        let name = name.split(" (").next().unwrap_or_default().to_lowercase().replace(' ', "-");
        if name.starts_with("claude") {
            name.replace('.', "-")
        } else {
            name
        }
    });
    let priced = shown.clone().filter(|name| crate::pricing::cost(name, 1_000_000, 0, 0, (0, 0)) > 0.0);
    priced.or_else(|| id.map(String::from)).or(shown).filter(|name| !name.is_empty() && name.len() <= 100)
}

/// A protobuf message, read without decoding the fields nobody asked for.
#[derive(Clone, Copy)]
struct Message<'a>(&'a [u8]);

enum Field<'a> {
    Number(u64),
    Bytes(&'a [u8]),
}

impl<'a> Message<'a> {
    /// The last field with this number, as protobuf wants it. None also if the message is broken.
    fn field(self, wanted: u64) -> Option<Field<'a>> {
        let (mut rest, mut found) = (self.0, None);
        while !rest.is_empty() {
            let key = varint(&mut rest)?;
            let value = match key & 7 {
                0 => Field::Number(varint(&mut rest)?),
                kind => {
                    let len = match kind {
                        1 => 8,
                        2 => usize::try_from(varint(&mut rest)?).ok()?,
                        5 => 4,
                        _ => return None,
                    };
                    let (bytes, after) = rest.split_at_checked(len)?;
                    rest = after;
                    Field::Bytes(bytes)
                }
            };
            if key >> 3 == wanted {
                found = Some(value);
            }
        }
        found
    }
    fn number(self, field: u64) -> Option<u64> {
        if let Field::Number(n) = self.field(field)? {
            Some(n)
        } else {
            None
        }
    }
    fn bytes(self, field: u64) -> Option<&'a [u8]> {
        if let Field::Bytes(b) = self.field(field)? {
            Some(b)
        } else {
            None
        }
    }
    fn message(self, field: u64) -> Option<Message<'a>> {
        self.bytes(field).map(Message)
    }
    fn text(self, field: u64) -> Option<&'a str> {
        std::str::from_utf8(self.bytes(field)?).ok()
    }
}

fn varint(rest: &mut &[u8]) -> Option<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let (byte, after) = rest.split_first()?;
        *rest = after;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}
