//! A Telegram account that only exists in memory.

use eay_gateway::core::telegram_account::{App, Chat, Connection, Connector, Folder, Fut, Kind, SavedLogin, SignIn, TgError};
use std::sync::{Arc, Mutex};

pub const KEY: &str = "auth-key-of-the-fake-account";

#[derive(Default)]
pub struct World {
    pub chats: Vec<Chat>,
    pub folders: Vec<Folder>,
    /// Chats that were left or deleted, in order.
    pub removed: Vec<String>,
    /// Answers for the next `remove` calls, before they work.
    pub errors: Vec<TgError>,
    pub two_step: bool,
    pub signed_out: bool,
}

#[derive(Clone, Default)]
pub struct Fake(pub Arc<Mutex<World>>);

impl Connector for Fake {
    fn open(&self, _: &App, _: Option<&SavedLogin>) -> Result<Arc<dyn Connection>, TgError> {
        Ok(Arc::new(self.clone()))
    }
}

impl Fake {
    fn now<T: Send + 'static>(&self, f: impl FnOnce(&mut World) -> Result<T, TgError>) -> Fut<'static, T> {
        let result = f(&mut self.0.lock().unwrap());
        Box::pin(async move { result })
    }
}

impl Connection for Fake {
    fn request_code<'a>(&'a self, _: &'a str) -> Fut<'a, ()> {
        self.now(|_| Ok(()))
    }
    fn sign_in<'a>(&'a self, code: &'a str) -> Fut<'a, SignIn> {
        self.now(|w| match code {
            "12345" if w.two_step => Ok(SignIn::Password { hint: Some("first pet".into()) }),
            "12345" => Ok(SignIn::Done { name: "Test User".into() }),
            _ => Err(TgError::Other("This code is wrong or expired.".into())),
        })
    }
    fn check_password<'a>(&'a self, password: &'a str) -> Fut<'a, SignIn> {
        self.now(|_| match password {
            "correct" => Ok(SignIn::Done { name: "Test User".into() }),
            _ => Err(TgError::Other("This password is wrong.".into())),
        })
    }
    fn saved_login(&self) -> Option<SavedLogin> {
        Some(SavedLogin { dc: 4, key: KEY.into() })
    }
    fn sign_out(&self) -> Fut<'_, ()> {
        self.now(|w| {
            w.signed_out = true;
            Ok(())
        })
    }
    fn chats(&self) -> Fut<'_, Vec<Chat>> {
        self.now(|w| Ok(w.chats.clone()))
    }
    fn folders(&self) -> Fut<'_, Vec<Folder>> {
        self.now(|w| Ok(w.folders.clone()))
    }
    fn remove<'a>(&'a self, chat: &'a Chat) -> Fut<'a, ()> {
        self.now(|w| {
            if !w.errors.is_empty() {
                return Err(w.errors.remove(0));
            }
            w.chats.retain(|c| c.id != chat.id);
            w.removed.push(chat.id.clone());
            Ok(())
        })
    }
    fn edit_folder<'a>(&'a self, id: Option<i32>, name: &'a str, add: &'a [Chat], remove: &'a [Chat]) -> Fut<'a, ()> {
        self.now(|w| {
            let id = id.unwrap_or_else(|| {
                let id = 2 + w.folders.len() as i32;
                w.folders.push(Folder { id, name: name.into(), chats: Vec::new() });
                id
            });
            let folder = w.folders.iter_mut().find(|f| f.id == id).unwrap();
            folder.chats.extend(add.iter().map(|c| c.id.clone()));
            folder.chats.retain(|id| !remove.iter().any(|c| c.id == *id));
            Ok(())
        })
    }
    fn delete_folder(&self, id: i32) -> Fut<'_, ()> {
        self.now(|w| {
            w.folders.retain(|f| f.id != id);
            Ok(())
        })
    }
}

pub fn chat(id: &str, name: &str, kind: Kind, owner: bool) -> Chat {
    Chat {
        id: id.into(),
        name: name.into(),
        kind,
        last_active: Some(1_700_000_000),
        owner,
        archived: false,
        folders: Vec::new(),
        peer: id.chars().next().unwrap(),
        number: id[1..].parse().unwrap(),
        access_hash: 987_654_321,
    }
}
