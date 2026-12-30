//! The user's own Telegram account: leave groups and channels, delete chats, keep folders tidy.
//!
//! Signed in, this can do anything the Telegram app can, so the module stays narrow on purpose: it has
//! no way to send a message or to read one, the login is stored encrypted and never returned or logged,
//! and an agent needs the user's approval for every change (see `tools::approval`).

mod api;
mod tools;

pub use tools::{approval, call_tool, tools, SERVER};

use crate::store::GatewayStore;
use futures::future::BoxFuture;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Notify;

const SETTING: &str = "telegram_account";
/// Between two chats, so a long clean-up does not look like abuse to Telegram.
const PACE: Duration = Duration::from_millis(1500);
/// Telegram can ask for a pause; past this the clean-up stops instead.
const MAX_WAIT_SECS: u64 = 15 * 60;
/// A half-finished sign-in is dropped after this.
const LOGIN_TTL: Duration = Duration::from_secs(15 * 60);
const MAX_FOLDER_NAME: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Private,
    Bot,
    Group,
    Channel,
}

#[derive(Debug, Clone, Serialize)]
pub struct Chat {
    /// `u…`, `g…` or `c…` plus Telegram's number.
    pub id: String,
    pub name: String,
    pub kind: Kind,
    /// Unix seconds of the newest message.
    pub last_active: Option<i64>,
    /// The user created it; these are never left.
    pub owner: bool,
    pub archived: bool,
    /// Folders that list this chat by name, not ones that match it by a rule such as "all groups".
    pub folders: Vec<i32>,
    #[serde(skip)]
    pub peer: char,
    #[serde(skip)]
    pub number: i64,
    #[serde(skip)]
    pub access_hash: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Folder {
    pub id: i32,
    pub name: String,
    #[serde(skip)]
    pub chats: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChatList {
    pub chats: Vec<Chat>,
    pub folders: Vec<Folder>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TgError {
    /// Telegram wants a pause of this many seconds.
    Wait(u64),
    SignedOut,
    Offline,
    Other(String),
}

impl std::fmt::Display for TgError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Wait(secs) => write!(f, "Telegram asks to wait {} minutes before trying again.", secs.div_ceil(60)),
            Self::SignedOut => write!(f, "Telegram signed EAY out. Sign in again."),
            Self::Offline => write!(f, "Could not reach Telegram. Check your connection and try again."),
            Self::Other(m) => write!(f, "{m}"),
        }
    }
}

/// The app the user registered at my.telegram.org.
#[derive(Clone, Serialize, Deserialize)]
pub struct App {
    pub api_id: i32,
    pub api_hash: String,
}

/// What lets a later connection act as the user. As good as the account itself.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedLogin {
    pub dc: i32,
    pub key: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct Account {
    #[serde(flatten)]
    app: App,
    #[serde(flatten)]
    login: SavedLogin,
    name: String,
}

pub enum SignIn {
    Done { name: String },
    Password { hint: Option<String> },
}

pub type Fut<'a, T> = BoxFuture<'a, Result<T, TgError>>;

/// One open connection; dropping it closes it. A trait so tests never reach Telegram.
pub trait Connection: Send + Sync {
    fn request_code<'a>(&'a self, phone: &'a str) -> Fut<'a, ()>;
    fn sign_in<'a>(&'a self, code: &'a str) -> Fut<'a, SignIn>;
    fn check_password<'a>(&'a self, password: &'a str) -> Fut<'a, SignIn>;
    fn saved_login(&self) -> Option<SavedLogin>;
    fn sign_out(&self) -> Fut<'_, ()>;
    fn chats(&self) -> Fut<'_, Vec<Chat>>;
    fn folders(&self) -> Fut<'_, Vec<Folder>>;
    /// Leaves a group or channel, or deletes a private chat on the user's side only.
    fn remove<'a>(&'a self, chat: &'a Chat) -> Fut<'a, ()>;
    /// `id` None makes a new folder called `name`.
    fn edit_folder<'a>(&'a self, id: Option<i32>, name: &'a str, add: &'a [Chat], remove: &'a [Chat]) -> Fut<'a, ()>;
    fn delete_folder(&self, id: i32) -> Fut<'_, ()>;
}

pub trait Connector: Send + Sync {
    fn open(&self, app: &App, login: Option<&SavedLogin>) -> Result<Arc<dyn Connection>, TgError>;
}

#[derive(Clone)]
struct Pending {
    conn: Arc<dyn Connection>,
    app: App,
    started: Instant,
    /// Set once Telegram asked for the two-step password; the inner value is the user's hint.
    password: Option<Option<String>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NotRemoved {
    pub id: String,
    pub name: String,
    pub reason: String,
}

/// A running or finished clean-up.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Job {
    pub running: bool,
    pub total: usize,
    pub removed: usize,
    /// Left alone because the user owns them.
    pub skipped: Vec<NotRemoved>,
    pub failed: Vec<NotRemoved>,
    /// Telegram asked for a pause until this Unix time.
    pub waiting_until: Option<i64>,
    /// Why it stopped before the end.
    pub stopped: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub connected: bool,
    pub name: Option<String>,
    /// `code` or `password`: what a started sign-in waits for.
    pub login_step: Option<&'static str>,
    pub password_hint: Option<String>,
    pub job: Option<Job>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct FolderEdit {
    /// An existing folder. Without it `name` is used, which makes the folder if there is none.
    #[serde(default)]
    pub id: Option<i32>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub add: Vec<String>,
    #[serde(default)]
    pub remove: Vec<String>,
}

#[derive(Clone)]
pub struct TelegramAccount(Arc<Inner>);

struct Inner {
    connector: Box<dyn Connector>,
    pace: Duration,
    pending: Mutex<Option<Pending>>,
    list: Mutex<Option<ChatList>>,
    /// One list download at a time.
    loading: tokio::sync::Mutex<()>,
    /// The last clean-up and what stops it.
    job: Mutex<Option<(Job, Arc<Notify>)>>,
}

impl Default for TelegramAccount {
    fn default() -> Self {
        Self::with_connector(Box::new(api::Telegram), PACE)
    }
}

fn load(store: &GatewayStore) -> Option<Account> {
    let raw = store.get_setting(SETTING).filter(|r| !r.is_empty())?;
    serde_json::from_str(&store.cipher.decrypt(&raw).ok()?).ok()
}

pub fn is_connected(store: &GatewayStore) -> bool {
    load(store).is_some()
}

impl TelegramAccount {
    pub fn with_connector(connector: Box<dyn Connector>, pace: Duration) -> Self {
        Self(Arc::new(Inner {
            connector,
            pace,
            pending: Default::default(),
            list: Default::default(),
            loading: Default::default(),
            job: Default::default(),
        }))
    }

    pub fn status(&self, store: &GatewayStore) -> Status {
        let account = load(store);
        let pending = self.pending();
        Status {
            connected: account.is_some(),
            name: account.map(|a| a.name),
            login_step: pending.as_ref().map(|p| if p.password.is_some() { "password" } else { "code" }),
            password_hint: pending.and_then(|p| p.password.flatten()),
            job: self.0.job.lock().as_ref().map(|(job, _)| job.clone()),
        }
    }

    fn pending(&self) -> Option<Pending> {
        let mut pending = self.0.pending.lock();
        if pending.as_ref().is_some_and(|p| p.started.elapsed() > LOGIN_TTL) {
            *pending = None;
        }
        pending.clone()
    }

    /// Asks Telegram to send a sign-in code to the user's other devices.
    pub async fn start_login(&self, store: &GatewayStore, api_id: i32, api_hash: &str, phone: &str) -> Result<(), String> {
        if is_connected(store) {
            return Err("A Telegram account is already connected. Disconnect it first.".into());
        }
        let api_hash = api_hash.trim().to_lowercase();
        if api_id <= 0 || api_hash.len() != 32 || !api_hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err("Copy the API ID (a number) and the API hash (32 letters and digits) from my.telegram.org.".into());
        }
        let phone: String = phone.chars().filter(|c| !c.is_whitespace() && !"-().".contains(*c)).collect();
        if !phone.strip_prefix('+').is_some_and(|d| (7..=15).contains(&d.len()) && d.chars().all(|c| c.is_ascii_digit())) {
            return Err("Enter the phone number with its country code, like +628123456789.".into());
        }
        let app = App { api_id, api_hash };
        let conn = self.0.connector.open(&app, None).map_err(|e| e.to_string())?;
        conn.request_code(&phone).await.map_err(|e| e.to_string())?;
        *self.0.pending.lock() = Some(Pending { conn, app, started: Instant::now(), password: None });
        Ok(())
    }

    pub async fn submit_code(&self, store: &GatewayStore, code: &str) -> Result<(), String> {
        let pending = self.pending().ok_or("This sign-in expired. Start again.")?;
        let code: String = code.chars().filter(char::is_ascii_digit).collect();
        if code.is_empty() {
            return Err("Enter the code Telegram sent you.".into());
        }
        let result = pending.conn.sign_in(&code).await;
        self.finish_login(store, pending, result).await
    }

    pub async fn submit_password(&self, store: &GatewayStore, password: &str) -> Result<(), String> {
        let pending = self.pending().filter(|p| p.password.is_some()).ok_or("This sign-in expired. Start again.")?;
        let result = pending.conn.check_password(password).await;
        self.finish_login(store, pending, result).await
    }

    async fn finish_login(&self, store: &GatewayStore, from: Pending, result: Result<SignIn, TgError>) -> Result<(), String> {
        let result = result.map_err(|e| e.to_string())?;
        // Cancelled or started again while Telegram answered.
        let current = |p: &Option<Pending>| p.as_ref().is_some_and(|p| Arc::ptr_eq(&p.conn, &from.conn));
        match result {
            SignIn::Password { hint } => {
                let mut pending = self.0.pending.lock();
                if current(&pending) {
                    *pending = Some(Pending { password: Some(hint), ..from });
                }
                Ok(())
            }
            SignIn::Done { name } => {
                let saved = {
                    let mut pending = self.0.pending.lock();
                    if current(&pending) {
                        *pending = None;
                        from.conn.saved_login().ok_or_else(|| "Telegram gave no login to save.".to_string()).and_then(|login| {
                            let json = serde_json::to_string(&Account { app: from.app.clone(), login, name }).map_err(|e| e.to_string())?;
                            store.set_setting(SETTING, &store.cipher.encrypt(&json)?)
                        })
                    } else {
                        Err("This sign-in was cancelled.".into())
                    }
                };
                if saved.is_err() {
                    // Never leave a signed-in device behind that the user cannot see here.
                    let _ = from.conn.sign_out().await;
                }
                saved
            }
        }
    }

    pub fn cancel_login(&self) {
        *self.0.pending.lock() = None;
    }

    /// Signs out at Telegram and forgets the login. Returns a note when Telegram could not be told.
    pub async fn disconnect(&self, store: &GatewayStore) -> Result<Option<String>, String> {
        self.cancel_job();
        let conn = self.connect(store);
        self.forget(store)?;
        *self.0.job.lock() = None;
        match conn {
            Ok((_, conn)) => match conn.sign_out().await {
                Ok(()) | Err(TgError::SignedOut) => Ok(None),
                Err(_) => Ok(Some(
                    "Telegram could not be reached. Also end the EAY Workspace session in Telegram under Settings > Devices.".into(),
                )),
            },
            Err(_) => Ok(None),
        }
    }

    fn forget(&self, store: &GatewayStore) -> Result<(), String> {
        *self.0.list.lock() = None;
        store.set_setting(SETTING, "")
    }

    fn connect(&self, store: &GatewayStore) -> Result<(Account, Arc<dyn Connection>), String> {
        let account = load(store).ok_or("No Telegram account is connected.")?;
        let conn = self.0.connector.open(&account.app, Some(&account.login)).map_err(|e| self.failed(store, &account, e))?;
        Ok((account, conn))
    }

    /// The error text; a login that Telegram ended is forgotten, so the app offers to sign in again.
    fn failed(&self, store: &GatewayStore, account: &Account, e: TgError) -> String {
        if e == TgError::SignedOut && load(store).is_some_and(|a| a.login == account.login) {
            if let Err(e) = self.forget(store) {
                tracing::warn!("could not forget the ended Telegram login: {e}");
            }
        }
        e.to_string()
    }

    /// All chats and folders. Kept in memory until `refresh`, because a large account takes a while.
    pub async fn chats(&self, store: &GatewayStore, refresh: bool) -> Result<ChatList, String> {
        let _one = self.0.loading.lock().await;
        if let Some(list) = self.0.list.lock().clone().filter(|_| !refresh) {
            return Ok(list);
        }
        let (account, conn) = self.connect(store)?;
        let result = futures::try_join!(conn.chats(), conn.folders());
        let (chats, folders) = result.map_err(|e| self.failed(store, &account, e))?;
        let mut list = ChatList { chats, folders };
        list.link_folders();
        // Disconnected, or another account signed in, while this ran.
        if load(store).is_none_or(|a| a.login != account.login) {
            return Err("No Telegram account is connected.".into());
        }
        *self.0.list.lock() = Some(list.clone());
        Ok(list)
    }

    /// The chats behind `ids`, only from the list the user was shown.
    pub(crate) fn pick(&self, ids: &[String]) -> Result<Vec<Chat>, String> {
        let list = self.0.list.lock();
        let list = list.as_ref().ok_or("Load the chat list first.")?;
        let mut seen = HashSet::new();
        ids.iter()
            .filter(|id| seen.insert(id.as_str()))
            .map(|id| {
                list.chats.iter().find(|c| c.id == *id).cloned().ok_or_else(|| format!("Chat '{id}' is not in the list. Refresh the list."))
            })
            .collect()
    }

    /// Starts leaving groups and channels and deleting private chats, one by one in the background.
    pub fn remove(&self, store: &Arc<GatewayStore>, ids: &[String]) -> Result<Job, String> {
        let (owned, chats): (Vec<Chat>, Vec<Chat>) = self.pick(ids)?.into_iter().partition(|c| c.owner);
        if owned.is_empty() && chats.is_empty() {
            return Err("Choose at least one chat.".into());
        }
        let (account, conn) = self.connect(store)?;
        let cancel = Arc::new(Notify::new());
        let started = {
            let mut job = self.0.job.lock();
            if job.as_ref().is_some_and(|(j, _)| j.running) {
                return Err("A clean-up is already running. Wait for it or stop it first.".into());
            }
            let skipped = owned.into_iter().map(|c| not_removed(c, "You own it".into())).collect();
            let new = Job { running: !chats.is_empty(), total: chats.len(), skipped, ..Default::default() };
            *job = Some((new.clone(), cancel.clone()));
            new
        };
        if started.running {
            let (this, store) = (self.clone(), store.clone());
            tokio::spawn(async move {
                let stopped = this.run_job(&store, &account, conn, chats, &cancel).await;
                this.update_job(&cancel, |j| {
                    j.running = false;
                    j.waiting_until = None;
                    j.stopped = stopped;
                });
            });
        }
        Ok(started)
    }

    /// Returns why it stopped early, if it did.
    async fn run_job(
        &self,
        store: &GatewayStore,
        account: &Account,
        conn: Arc<dyn Connection>,
        chats: Vec<Chat>,
        cancel: &Arc<Notify>,
    ) -> Option<String> {
        for (i, chat) in chats.into_iter().enumerate() {
            if i > 0 && stopped(cancel, self.0.pace).await {
                return Some("Stopped by you.".into());
            }
            loop {
                match conn.remove(&chat).await {
                    Ok(()) => {
                        if let Some(list) = self.0.list.lock().as_mut() {
                            list.chats.retain(|c| c.id != chat.id);
                        }
                        self.update_job(cancel, |j| j.removed += 1);
                    }
                    Err(TgError::Wait(secs)) if secs <= MAX_WAIT_SECS => {
                        self.update_job(cancel, |j| j.waiting_until = Some(chrono::Utc::now().timestamp() + secs as i64));
                        if stopped(cancel, Duration::from_secs(secs)).await {
                            return Some("Stopped by you.".into());
                        }
                        self.update_job(cancel, |j| j.waiting_until = None);
                        continue;
                    }
                    Err(TgError::Other(reason)) => self.update_job(cancel, |j| j.failed.push(not_removed(chat, reason))),
                    // The rest would fail the same way.
                    Err(e) => return Some(self.failed(store, account, e)),
                }
                break;
            }
        }
        None
    }

    /// Changes the clean-up that `cancel` belongs to, if it is still the current one.
    fn update_job(&self, cancel: &Arc<Notify>, change: impl FnOnce(&mut Job)) {
        if let Some((job, _)) = self.0.job.lock().as_mut().filter(|(_, c)| Arc::ptr_eq(c, cancel)) {
            change(job);
        }
    }

    /// Stops the clean-up after the chat it is on.
    pub fn cancel_job(&self) {
        if let Some((_, cancel)) = self.0.job.lock().as_ref().filter(|(j, _)| j.running) {
            cancel.notify_one();
        }
    }

    pub async fn edit_folder(&self, store: &GatewayStore, edit: &FolderEdit) -> Result<ChatList, String> {
        let (add, remove) = (self.pick(&edit.add)?, self.pick(&edit.remove)?);
        if add.is_empty() && remove.is_empty() {
            return Err("Choose at least one chat.".into());
        }
        let name = edit.name.trim();
        let id = edit.id.or_else(|| self.folder_named(name).map(|f| f.id));
        if id.is_none() && !(1..=MAX_FOLDER_NAME).contains(&name.chars().count()) {
            return Err(format!("A folder name has 1 to {MAX_FOLDER_NAME} characters."));
        }
        if id.is_none() && add.is_empty() {
            return Err(format!("There is no folder called '{name}'."));
        }
        let (account, conn) = self.connect(store)?;
        conn.edit_folder(id, name, &add, &remove).await.map_err(|e| self.failed(store, &account, e))?;
        self.reload_folders(store, &account, conn.as_ref()).await
    }

    /// Deletes the folder only; its chats stay.
    pub async fn delete_folder(&self, store: &GatewayStore, id: i32) -> Result<ChatList, String> {
        let (account, conn) = self.connect(store)?;
        conn.delete_folder(id).await.map_err(|e| self.failed(store, &account, e))?;
        self.reload_folders(store, &account, conn.as_ref()).await
    }

    pub(crate) fn folder_named(&self, name: &str) -> Option<Folder> {
        let name = name.trim().to_lowercase();
        self.0.list.lock().as_ref()?.folders.iter().find(|f| f.name.trim().to_lowercase() == name).cloned()
    }

    async fn reload_folders(&self, store: &GatewayStore, account: &Account, conn: &dyn Connection) -> Result<ChatList, String> {
        let folders = conn.folders().await.map_err(|e| self.failed(store, account, e))?;
        let mut list = self.0.list.lock();
        let list = list.as_mut().ok_or("Load the chat list first.")?;
        list.folders = folders;
        list.link_folders();
        Ok(list.clone())
    }
}

impl ChatList {
    fn link_folders(&mut self) {
        for chat in &mut self.chats {
            chat.folders = self.folders.iter().filter(|f| f.chats.contains(&chat.id)).map(|f| f.id).collect();
        }
    }
}

/// Waits; true when the user stopped the clean-up meanwhile.
async fn stopped(cancel: &Notify, time: Duration) -> bool {
    tokio::select! {
        biased;
        _ = cancel.notified() => true,
        _ = tokio::time::sleep(time) => false,
    }
}

fn not_removed(chat: Chat, reason: String) -> NotRemoved {
    NotRemoved { id: chat.id, name: chat.name, reason }
}
