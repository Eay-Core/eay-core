//! Token usage that coding apps keep on this machine, for requests that never went through the gateway.
//! Off until the `import_antigravity_usage` setting is on. Only Antigravity so far: another app needs its
//! own reader that returns `Call`s.

mod antigravity;

use crate::store::GatewayStore;
use serde::Serialize;
use std::path::{Path, PathBuf};

/// One model call an app made by itself.
pub(crate) struct Call {
    /// The same for every copy of the call, so that it is counted once.
    pub id: String,
    pub ts: f64,
    pub model: String,
    /// Includes `cached_tokens`, as on every usage row.
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cached_tokens: i64,
}

#[derive(Debug, Default, PartialEq, Serialize)]
pub struct ImportReport {
    /// Calls added to the usage log.
    pub imported: usize,
    /// Calls left out because their numbers do not look as expected.
    pub skipped: usize,
    /// Files that are new or changed since the last import.
    pub files: usize,
    /// Files that could not be read or have another format. They are tried again next time.
    pub unreadable: Vec<String>,
}

pub fn enabled(store: &GatewayStore) -> bool {
    store.get_setting("import_antigravity_usage").as_deref() == Some("true")
}

/// Adds the calls that are not in the usage log yet. Reads many files: not for an async thread.
pub fn import(store: &GatewayStore) -> ImportReport {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    home.map_or_else(ImportReport::default, |home| import_from(store, &Path::new(&home).join(".gemini")))
}

fn import_from(store: &GatewayStore, folder: &Path) -> ImportReport {
    let mut report = ImportReport::default();
    for file in antigravity::databases(folder) {
        let (name, stamp) = (file.to_string_lossy().into_owned(), stamp(&file));
        if store.imported_stamp(&name).as_deref() == Some(&stamp) {
            continue;
        }
        report.files += 1;
        let saved = antigravity::read(&file).and_then(|(calls, skipped)| {
            report.skipped += skipped;
            store.save_local_usage("antigravity", &calls, &name, &stamp).map_err(|e| e.to_string())
        });
        match saved {
            Ok(added) => report.imported += added,
            Err(e) => {
                tracing::warn!("[usage import] {name}: {e}");
                report.unreadable.push(name);
            }
        }
    }
    report
}

/// Changes whenever something is written to the database, also while that is still in its log file.
fn stamp(file: &Path) -> String {
    let part = |path: PathBuf| {
        let meta = std::fs::metadata(path).ok()?;
        let modified = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
        Some((meta.len(), modified.as_nanos()))
    };
    format!("{:?} {:?}", part(file.to_path_buf()), part(wal(file)))
}

fn wal(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push("-wal");
    name.into()
}

#[cfg(test)]
mod tests;
