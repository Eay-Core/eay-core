#![allow(clippy::unwrap_used)]
//! Every database here is made up; the layout is the one of Antigravity 2.43.

use super::*;
use rusqlite::{params, Connection};

fn varint(mut n: u64) -> Vec<u8> {
    let mut out = Vec::new();
    while n > 127 {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
    out
}

fn num(field: u64, n: u64) -> Vec<u8> {
    [varint(field << 3), varint(n)].concat()
}

fn bytes(field: u64, b: impl AsRef<[u8]>) -> Vec<u8> {
    [varint(field << 3 | 2), varint(b.as_ref().len() as u64), b.as_ref().to_vec()].concat()
}

const T: u64 = 1_790_000_000;

struct Rec {
    id: &'static str,
    by: u64,
    /// fresh input, cached input, thinking, answer
    tokens: [u64; 4],
    output: u64,
    time: Option<u64>,
    model: (&'static str, &'static str),
}

const CALL: Rec =
    Rec { id: "r1", by: 24, tokens: [1000, 9000, 40, 60], output: 100, time: Some(T), model: ("gemini-pro-a", "Gemini 3.1 Pro (High)") };

impl Rec {
    fn encode(&self) -> Vec<u8> {
        let [fresh, cached, thinking, answer] = self.tokens;
        let usage = [
            num(1, 1016),
            num(2, fresh),
            num(3, self.output),
            num(5, cached),
            num(6, self.by),
            num(9, thinking),
            num(10, answer),
            bytes(11, self.id),
        ]
        .concat();
        // A fixed64, a fixed32 and the prompt, which are only stepped over.
        let other = [bytes(2, "the secret prompt"), varint(5 << 3 | 1), vec![0; 8], varint(6 << 3 | 5), vec![0; 4]].concat();
        let time = self.time.map_or(vec![], |t| bytes(9, bytes(4, num(1, t))));
        bytes(1, [other, bytes(4, usage), time, bytes(19, self.model.0), bytes(21, self.model.1)].concat())
            .into_iter()
            .chain(bytes(2, varint(300)))
            .collect()
    }
}

/// Opens a conversation file as Antigravity does, with write-ahead logging.
fn conversation(folder: &Path, app: &str, records: &[Vec<u8>]) -> Connection {
    let dir = folder.join(app).join("conversations");
    std::fs::create_dir_all(&dir).unwrap();
    let conn = Connection::open(dir.join("one # 100%.db")).unwrap();
    conn.pragma_update(None, "journal_mode", "wal").unwrap();
    conn.execute_batch(
        "CREATE TABLE gen_metadata (idx integer PRIMARY KEY, data blob); CREATE TABLE steps (idx integer PRIMARY KEY, metadata blob)",
    )
    .unwrap();
    conn.execute("INSERT INTO steps VALUES (300, ?1)", [bytes(1, num(1, T + 7))]).unwrap();
    for data in records {
        conn.execute("INSERT INTO gen_metadata (data) VALUES (?1)", params![data]).unwrap();
    }
    conn
}

fn setup() -> (tempfile::TempDir, GatewayStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = GatewayStore::new(dir.path().join("data")).unwrap();
    (dir, store)
}

fn report(imported: usize, skipped: usize, files: usize) -> ImportReport {
    ImportReport { imported, skipped, files, unreadable: vec![] }
}

#[test]
fn a_call_is_counted_once_across_copies_later_imports_and_restarts() {
    let (dir, store) = setup();
    let app = conversation(dir.path(), "antigravity", &[CALL.encode()]);
    drop(conversation(dir.path(), "antigravity-ide", &[CALL.encode()])); // a closed copy
    assert!(!dir.path().join("antigravity-ide/conversations/one # 100%.db-wal").exists());
    assert_eq!(import_from(&store, dir.path()), report(1, 0, 2));
    assert!(!dir.path().join("antigravity-ide/conversations/one # 100%.db-wal").exists(), "reading leaves no files behind");
    let row = &store.list_usage(9)[0];
    for (field, value) in [
        ("model", "gemini-3.1-pro".into()),
        ("app", "antigravity".into()),
        ("provider", "antigravity".into()),
        ("source", "antigravity-local".into()),
        ("ts", (T as f64).into()),
        ("input_tokens", 10_000.into()),
        ("cached_tokens", 9000.into()),
        ("output_tokens", 100.into()),
        ("key_id", serde_json::Value::Null),
        ("account_id", serde_json::Value::Null),
    ] {
        assert_eq!(row[field], value, "{field}");
    }
    let cost = store.analytics(None, 0, Some("antigravity"))["days"][0]["cost"].as_f64().unwrap();
    assert!((cost - (1000.0 * 2.0 + 9000.0 * 0.2 + 100.0 * 12.0) / 1e6).abs() < 1e-9, "{cost}");

    assert_eq!(import_from(&store, dir.path()), report(0, 0, 0), "nothing changed");
    let store = GatewayStore::new(dir.path().join("data")).unwrap();
    // Antigravity goes on writing. Its transaction is not visible yet and does not hold up the import.
    app.execute_batch("BEGIN IMMEDIATE").unwrap();
    app.execute("INSERT INTO gen_metadata (data) VALUES (?1)", params![Rec { id: "r2", ..CALL }.encode()]).unwrap();
    assert_eq!(import_from(&store, dir.path()).imported, 0);
    app.execute_batch("COMMIT").unwrap();
    assert_eq!(import_from(&store, dir.path()), report(1, 0, 1));
    assert_eq!(store.list_usage(9).len(), 2);
}

#[test]
fn only_understood_calls_that_went_to_google_are_imported() {
    let (dir, store) = setup();
    let not_understood = [
        Rec { id: "sum", output: 101, ..CALL },
        Rec { id: "who", by: 77, ..CALL },
        Rec { id: "milliseconds", time: Some(T * 1000), ..CALL },
        Rec { id: "", ..CALL },
        Rec { id: "huge", tokens: [u64::MAX, 1, 40, 60], ..CALL },
    ];
    let not_ours = [Rec { id: "gateway", by: 31, ..CALL }.encode(), bytes(1, bytes(4, "")), bytes(1, bytes(2, "failed"))];
    let ours = [
        Rec { id: "no-time", time: None, ..CALL },
        Rec { id: "claude", by: 26, model: ("claude-opus-5-5-medium", "Claude Opus 5.5 (Medium)"), ..CALL },
        Rec { id: "renamed", model: ("gemini-4-neon", "Gemini Neon (High)"), ..CALL },
    ];
    let mut records: Vec<Vec<u8>> = not_understood.iter().chain(&ours).map(Rec::encode).collect();
    records.extend(not_ours);
    records.push(CALL.encode()[..40].to_vec());
    records.push(vec![0xff; 30]);
    let _open = conversation(dir.path(), "antigravity-cli", &records);
    let other = dir.path().join("antigravity/conversations");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("text.db"), "not a database, and long enough to be looked at").unwrap();
    Connection::open(other.join("new.db")).unwrap().execute_batch("CREATE TABLE calls (x)").unwrap();
    std::fs::write(other.join("old.pb"), "left alone").unwrap();

    let first = import_from(&store, dir.path());
    assert_eq!((first.imported, first.skipped, first.files), (3, 7, 3), "{first:?}");
    assert_eq!(first.unreadable.len(), 2, "{first:?}");
    assert_eq!(import_from(&store, dir.path()).unreadable.len(), 2, "still reported");
    let rows = store.list_usage(20);
    let mut found: Vec<_> = rows.iter().map(|r| (r["model"].as_str().unwrap(), r["ts"].as_f64().unwrap() as u64 - T)).collect();
    found.sort_unstable();
    assert_eq!(found, [("claude-opus-5-5", 0), ("gemini-3.1-pro", 7), ("gemini-4-neon", 0)]);
}

#[test]
fn cleared_usage_does_not_come_back() {
    let (dir, store) = setup();
    let app = conversation(dir.path(), "antigravity", &[CALL.encode()]);
    let later = Rec { id: "later", time: Some(4_000_000_000), ..CALL };
    import_from(&store, dir.path());
    store.clear_usage().unwrap();
    app.execute("INSERT INTO gen_metadata (data) VALUES (?1)", params![later.encode()]).unwrap();
    assert_eq!(import_from(&store, dir.path()), report(1, 0, 1));
}
