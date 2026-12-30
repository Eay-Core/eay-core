//! The Telegram side: one connection as the user's own account.
//!
//! It asks for the chat list only and drops the message texts Telegram sends along with it. There is
//! no call here that reads a chat or sends a message; keep it that way.

use super::{App, Chat, Connection, Connector, Folder, Fut, Kind, SavedLogin, SignIn, TgError};
use grammers_client::client::{LoginToken, PasswordToken};
use grammers_client::{Client, InvocationError, SignInError};
use grammers_mtsender::{ConnectionParams, SenderPool};
use grammers_session::storages::MemorySession;
use grammers_session::{Session, SessionData};
use grammers_tl_types as tl;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tl::enums::{DialogFilter, InputPeer};

/// Longer than the 60 s the library itself waits when Telegram asks for a short pause.
const CALL_TIMEOUT: Duration = Duration::from_secs(100);
const PAGE: i32 = 100;
/// Telegram's own notices, login codes among them.
const SERVICE_ACCOUNT: i64 = 777_000;

pub(super) struct Telegram;

impl Connector for Telegram {
    fn open(&self, app: &App, login: Option<&SavedLogin>) -> Result<Arc<dyn Connection>, TgError> {
        let mut data = SessionData::default();
        if let Some(login) = login {
            let key = hex::decode(&login.key).ok().and_then(|k| <[u8; 256]>::try_from(k).ok()).ok_or(TgError::SignedOut)?;
            data.home_dc = login.dc;
            data.dc_options.get_mut(&login.dc).ok_or(TgError::SignedOut)?.auth_key = Some(key);
        }
        let session = Arc::new(MemorySession::from(data));
        let params = ConnectionParams {
            // What the user sees in Telegram under Settings > Devices.
            device_model: "EAY Workspace".into(),
            app_version: env!("CARGO_PKG_VERSION").into(),
            ..Default::default()
        };
        // `updates` is dropped on purpose: new messages are thrown away unread.
        let SenderPool { runner, handle, .. } = SenderPool::with_configuration(session.clone(), app.api_id, params);
        tokio::spawn(runner.run());
        Ok(Arc::new(Account { client: Client::new(handle), session, api_hash: app.api_hash.clone(), code: Default::default() }))
    }
}

struct Account {
    client: Client,
    session: Arc<MemorySession>,
    api_hash: String,
    code: tokio::sync::Mutex<Option<LoginToken>>,
}

impl Drop for Account {
    fn drop(&mut self) {
        self.client.disconnect();
    }
}

impl From<InvocationError> for TgError {
    fn from(e: InvocationError) -> Self {
        let rpc = match e {
            InvocationError::Rpc(rpc) => rpc,
            InvocationError::Io(_) | InvocationError::Dropped(_) => return TgError::Offline,
            other => return TgError::Other(format!("Could not talk to Telegram: {other}")),
        };
        if rpc.code == 420 {
            return TgError::Wait(rpc.value.unwrap_or(60).into());
        }
        if rpc.code == 401 || rpc.name == "AUTH_KEY_DUPLICATED" {
            return TgError::SignedOut;
        }
        TgError::Other(match rpc.name.as_str() {
            "API_ID_INVALID" | "API_ID_PUBLISHED_FLOOD" => {
                "Telegram does not accept this API ID and API hash. Copy both from my.telegram.org.".into()
            }
            "PHONE_NUMBER_INVALID" => "Telegram does not know this phone number. Include the country code, like +62….".into(),
            "PHONE_NUMBER_BANNED" => "Telegram has banned this phone number.".into(),
            "PHONE_NUMBER_FLOOD" | "PHONE_PASSWORD_FLOOD" => "Too many sign-in attempts. Try again in a few hours.".into(),
            "FILTER_INCLUDE_TOO_MUCH" => "This folder is full. Telegram allows 100 chats in a folder, 200 with Premium.".into(),
            "DIALOG_FILTERS_TOO_MUCH" => "You have the most folders Telegram allows. Delete one first.".into(),
            "FILTER_INCLUDE_EMPTY" => "A folder needs at least one chat. Delete the folder instead.".into(),
            "CHANNEL_PRIVATE" => "You no longer have access to this chat.".into(),
            name => format!("Telegram refused this ({name})."),
        })
    }
}

async fn within<T, E>(call: impl Future<Output = Result<T, E>>) -> Result<Result<T, E>, TgError> {
    tokio::time::timeout(CALL_TIMEOUT, call).await.map_err(|_| TgError::Offline)
}

fn signed_in(result: Result<grammers_client::peer::User, SignInError>) -> Result<SignIn, TgError> {
    match result {
        Ok(user) => Ok(SignIn::Done { name: user.full_name() }),
        Err(SignInError::PasswordRequired(token)) => Ok(SignIn::Password { hint: token.hint().map(String::from) }),
        Err(SignInError::InvalidCode) => Err(TgError::Other("This code is wrong or expired.".into())),
        Err(SignInError::InvalidPassword(_)) => Err(TgError::Other("This password is wrong.".into())),
        Err(SignInError::SignUpRequired) => {
            Err(TgError::Other("This number has no Telegram account. Create one in the Telegram app first.".into()))
        }
        Err(SignInError::Other(e)) => Err(e.into()),
    }
}

impl Account {
    async fn call<R: tl::RemoteCall>(&self, request: R) -> Result<R::Return, TgError> {
        Ok(within(self.client.invoke(&request)).await??)
    }

    /// Deletes a chat from this account only; the other side keeps its copy.
    async fn delete_history(&self, chat: &Chat) -> Result<(), TgError> {
        loop {
            let tl::enums::messages::AffectedHistory::History(left) = self
                .call(tl::functions::messages::DeleteHistory {
                    just_clear: false,
                    revoke: false,
                    peer: input_peer(chat),
                    max_id: 0,
                    min_date: None,
                    max_date: None,
                })
                .await?;
            // Long chats go in parts.
            if left.offset <= 0 {
                return Ok(());
            }
        }
    }

    async fn filters(&self) -> Result<Vec<DialogFilter>, TgError> {
        let tl::enums::messages::DialogFilters::Filters(f) = self.call(tl::functions::messages::GetDialogFilters {}).await?;
        Ok(f.filters)
    }
}

impl Connection for Account {
    fn request_code<'a>(&'a self, phone: &'a str) -> Fut<'a, ()> {
        Box::pin(async move {
            // On its own task: the library panics on answers it does not support, such as a paid SMS.
            let (client, phone, hash) = (self.client.clone(), phone.to_string(), self.api_hash.clone());
            let sent = tokio::spawn(async move { within(client.request_login_code(&phone, &hash)).await })
                .await
                .map_err(|_| TgError::Other("Telegram cannot send a code to this number for this app.".into()))???;
            *self.code.lock().await = Some(sent);
            Ok(())
        })
    }

    fn sign_in<'a>(&'a self, code: &'a str) -> Fut<'a, SignIn> {
        Box::pin(async move {
            let sent = self.code.lock().await;
            let sent = sent.as_ref().ok_or_else(|| TgError::Other("Ask for a new code first.".into()))?;
            signed_in(within(self.client.sign_in(sent, code)).await?)
        })
    }

    fn check_password<'a>(&'a self, password: &'a str) -> Fut<'a, SignIn> {
        Box::pin(async move {
            // Asked again for each try, because the values in it work once.
            let info = self.call(tl::functions::account::GetPassword {}).await?;
            signed_in(within(self.client.check_password(PasswordToken::new(info.into()), password)).await?)
        })
    }

    fn saved_login(&self) -> Option<SavedLogin> {
        let dc = self.session.home_dc_id().ok()?;
        let key = self.session.dc_option(dc).ok()??.auth_key?;
        Some(SavedLogin { dc, key: hex::encode(key) })
    }

    fn sign_out(&self) -> Fut<'_, ()> {
        Box::pin(async move { self.call(tl::functions::auth::LogOut {}).await.map(drop) })
    }

    fn chats(&self) -> Fut<'_, Vec<Chat>> {
        Box::pin(async move {
            let mut request = tl::functions::messages::GetDialogs {
                exclude_pinned: false,
                folder_id: None,
                offset_date: 0,
                offset_id: 0,
                offset_peer: InputPeer::Empty,
                limit: PAGE,
                hash: 0,
            };
            let (mut chats, mut seen) = (Vec::new(), HashSet::new());
            loop {
                use tl::enums::messages::Dialogs;
                let (dialogs, messages, users, groups, more) = match self.call(request.clone()).await? {
                    Dialogs::Dialogs(d) => (d.dialogs, d.messages, d.users, d.chats, false),
                    Dialogs::Slice(d) => (d.dialogs, d.messages, d.users, d.chats, true),
                    Dialogs::NotModified(_) => break,
                };
                let page = read_page(dialogs, messages, users, groups);
                let before = seen.len();
                let last = page.iter().rev().find(|p| p.last_message.is_some()).map(|p| (p.last_message, input_peer(&p.chat)));
                chats.extend(page.into_iter().filter(|p| seen.insert(p.chat.id.clone())).filter(|p| !p.hidden).map(|p| p.chat));
                // A short page is not always the last one, so read on until nothing new comes.
                let (true, true, Some((Some((id, date)), peer))) = (more, seen.len() > before, last) else { break };
                (request.offset_id, request.offset_date, request.offset_peer) = (id, date, peer);
                request.exclude_pinned = true;
            }
            Ok(chats)
        })
    }

    fn folders(&self) -> Fut<'_, Vec<Folder>> {
        Box::pin(async move { Ok(self.filters().await?.into_iter().filter_map(read_folder).collect()) })
    }

    fn remove<'a>(&'a self, chat: &'a Chat) -> Fut<'a, ()> {
        Box::pin(async move {
            let gone = |e: &TgError| matches!(e, TgError::Other(m) if m.contains("USER_NOT_PARTICIPANT"));
            match chat.peer {
                'c' => {
                    let channel = tl::types::InputChannel { channel_id: chat.number, access_hash: chat.access_hash }.into();
                    match self.call(tl::functions::channels::LeaveChannel { channel }).await {
                        Err(e) if !gone(&e) => Err(e),
                        _ => Ok(()),
                    }
                }
                'g' => {
                    let leave = tl::functions::messages::DeleteChatUser {
                        revoke_history: false,
                        chat_id: chat.number,
                        user_id: tl::enums::InputUser::UserSelf,
                    };
                    match self.call(leave).await {
                        Err(e) if !gone(&e) => Err(e),
                        // A small group stays in the list after leaving until its history is deleted.
                        _ => self.delete_history(chat).await,
                    }
                }
                _ => self.delete_history(chat).await,
            }
        })
    }

    fn edit_folder<'a>(&'a self, id: Option<i32>, name: &'a str, add: &'a [Chat], remove: &'a [Chat]) -> Fut<'a, ()> {
        Box::pin(async move {
            let filters = self.filters().await?;
            let mut filter = match id {
                Some(id) => filters
                    .into_iter()
                    .find(|f| filter_id(f) == Some(id))
                    .ok_or_else(|| TgError::Other("This folder no longer exists.".into()))?,
                None => {
                    let used: HashSet<i32> = filters.iter().filter_map(filter_id).collect();
                    // 0 and 1 are "All chats" and the archive.
                    let id = (2..=255).find(|i| !used.contains(i)).ok_or_else(|| TgError::Other("You have too many folders.".into()))?;
                    new_filter(id, name)
                }
            };
            change_members(&mut filter, add, remove);
            let id = filter_id(&filter).unwrap_or_default();
            self.call(tl::functions::messages::UpdateDialogFilter { id, filter: Some(filter) }).await.map(drop)
        })
    }

    fn delete_folder(&self, id: i32) -> Fut<'_, ()> {
        Box::pin(async move { self.call(tl::functions::messages::UpdateDialogFilter { id, filter: None }).await.map(drop) })
    }
}

fn input_peer(chat: &Chat) -> InputPeer {
    let (id, access_hash) = (chat.number, chat.access_hash);
    match chat.peer {
        'c' => tl::types::InputPeerChannel { channel_id: id, access_hash }.into(),
        'g' => tl::types::InputPeerChat { chat_id: id }.into(),
        _ => tl::types::InputPeerUser { user_id: id, access_hash }.into(),
    }
}

/// The same id as `Chat::id`, or None for a peer that is not in the list, such as Saved Messages.
fn peer_id(peer: &InputPeer) -> Option<String> {
    match peer {
        InputPeer::User(u) => Some(format!("u{}", u.user_id)),
        InputPeer::Chat(c) => Some(format!("g{}", c.chat_id)),
        InputPeer::Channel(c) => Some(format!("c{}", c.channel_id)),
        _ => None,
    }
}

fn key(peer: &tl::enums::Peer) -> (char, i64) {
    match peer {
        tl::enums::Peer::User(u) => ('u', u.user_id),
        tl::enums::Peer::Chat(c) => ('g', c.chat_id),
        tl::enums::Peer::Channel(c) => ('c', c.channel_id),
    }
}

struct Entry {
    chat: Chat,
    /// `(id, date)` of the newest message; the next page starts there.
    last_message: Option<(i32, i32)>,
    /// Never shown, so nobody can delete it by accident: Saved Messages and Telegram's own notices.
    hidden: bool,
}

fn read_page(
    dialogs: Vec<tl::enums::Dialog>,
    messages: Vec<tl::enums::Message>,
    users: Vec<tl::enums::User>,
    groups: Vec<tl::enums::Chat>,
) -> Vec<Entry> {
    let mut last: HashMap<(char, i64), (i32, i32)> = HashMap::new();
    for m in &messages {
        match m {
            tl::enums::Message::Message(m) => last.insert(key(&m.peer_id), (m.id, m.date)),
            tl::enums::Message::Service(m) => last.insert(key(&m.peer_id), (m.id, m.date)),
            tl::enums::Message::Empty(_) => None,
        };
    }
    // (name, kind, owner, access hash, hidden)
    type Peer = (String, Kind, bool, i64, bool);
    let mut peers: HashMap<(char, i64), Peer> = HashMap::new();
    for u in users {
        let tl::enums::User::User(u) = u else { continue };
        let name = [u.first_name, u.last_name].into_iter().flatten().collect::<Vec<_>>().join(" ").trim().to_string();
        let name = if u.deleted { "Deleted account".into() } else { name };
        let kind = if u.bot { Kind::Bot } else { Kind::Private };
        peers.insert(('u', u.id), (name, kind, false, u.access_hash.unwrap_or(0), u.is_self || u.id == SERVICE_ACCOUNT));
    }
    for g in groups {
        use tl::enums::Chat as C;
        let (key, value) = match g {
            C::Chat(c) => (('g', c.id), (c.title, Kind::Group, c.creator, 0, false)),
            C::Forbidden(c) => (('g', c.id), (c.title, Kind::Group, false, 0, false)),
            C::Channel(c) => {
                let kind = if c.broadcast { Kind::Channel } else { Kind::Group };
                (('c', c.id), (c.title, kind, c.creator, c.access_hash.unwrap_or(0), false))
            }
            C::ChannelForbidden(c) => {
                let kind = if c.broadcast { Kind::Channel } else { Kind::Group };
                (('c', c.id), (c.title, kind, false, c.access_hash, false))
            }
            _ => continue,
        };
        peers.insert(key, value);
    }
    dialogs
        .into_iter()
        .filter_map(|d| {
            let tl::enums::Dialog::Dialog(d) = d else { return None };
            let key = key(&d.peer);
            let (name, kind, owner, access_hash, hidden) = peers.get(&key)?.clone();
            let last_message = last.get(&key).copied();
            let chat = Chat {
                id: format!("{}{}", key.0, key.1),
                name: if name.is_empty() { "No name".into() } else { name },
                kind,
                last_active: last_message.map(|(_, date)| date.into()),
                owner,
                archived: d.folder_id == Some(1),
                folders: Vec::new(),
                peer: key.0,
                number: key.1,
                access_hash,
            };
            Some(Entry { chat, last_message, hidden })
        })
        .collect()
}

fn filter_id(filter: &DialogFilter) -> Option<i32> {
    match filter {
        DialogFilter::Filter(f) => Some(f.id),
        DialogFilter::Chatlist(f) => Some(f.id),
        DialogFilter::Default => None,
    }
}

fn read_folder(filter: DialogFilter) -> Option<Folder> {
    let (id, tl::enums::TextWithEntities::Entities(title), pinned, included) = match filter {
        DialogFilter::Filter(f) => (f.id, f.title, f.pinned_peers, f.include_peers),
        DialogFilter::Chatlist(f) => (f.id, f.title, f.pinned_peers, f.include_peers),
        DialogFilter::Default => return None,
    };
    Some(Folder { id, name: title.text, chats: pinned.iter().chain(&included).filter_map(peer_id).collect() })
}

fn new_filter(id: i32, name: &str) -> DialogFilter {
    tl::types::DialogFilter {
        contacts: false,
        non_contacts: false,
        groups: false,
        broadcasts: false,
        bots: false,
        exclude_muted: false,
        exclude_read: false,
        exclude_archived: false,
        title_noanimate: false,
        id,
        title: tl::types::TextWithEntities { text: name.into(), entities: Vec::new() }.into(),
        emoticon: None,
        color: None,
        pinned_peers: Vec::new(),
        include_peers: Vec::new(),
        exclude_peers: Vec::new(),
    }
    .into()
}

fn change_members(filter: &mut DialogFilter, add: &[Chat], remove: &[Chat]) {
    let (pinned, included, mut excluded) = match filter {
        DialogFilter::Filter(f) => (&mut f.pinned_peers, &mut f.include_peers, Some(&mut f.exclude_peers)),
        DialogFilter::Chatlist(f) => (&mut f.pinned_peers, &mut f.include_peers, None),
        DialogFilter::Default => return,
    };
    let is = |peer: &InputPeer, chat: &Chat| peer_id(peer).as_deref() == Some(chat.id.as_str());
    for chat in remove {
        pinned.retain(|p| !is(p, chat));
        included.retain(|p| !is(p, chat));
    }
    for chat in add {
        if let Some(excluded) = &mut excluded {
            excluded.retain(|p| !is(p, chat));
        }
        if !pinned.iter().chain(included.iter()).any(|p| is(p, chat)) {
            included.push(input_peer(chat));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn chat(id: &str) -> Chat {
        let (peer, number) = (id.chars().next().unwrap(), id[1..].parse().unwrap());
        Chat {
            id: id.into(),
            name: id.into(),
            kind: Kind::Group,
            last_active: None,
            owner: false,
            archived: false,
            folders: Vec::new(),
            peer,
            number,
            access_hash: 7,
        }
    }

    fn members(filter: DialogFilter) -> Vec<String> {
        read_folder(filter).unwrap().chats
    }

    #[test]
    fn folder_edits_keep_other_members_and_never_add_twice() {
        let mut filter = new_filter(2, "Slots");
        change_members(&mut filter, &[chat("c1"), chat("g2"), chat("c1")], &[]);
        assert_eq!(members(filter.clone()), ["c1", "g2"]);
        change_members(&mut filter, &[chat("u3"), chat("g2")], &[chat("c1")]);
        assert_eq!(members(filter), ["g2", "u3"]);
    }

    #[test]
    fn adding_a_chat_takes_it_off_the_folders_exclude_list() {
        let DialogFilter::Filter(mut f) = new_filter(2, "Work") else { unreachable!() };
        f.exclude_peers = vec![input_peer(&chat("c1")), input_peer(&chat("c2"))];
        let mut filter = DialogFilter::Filter(f);
        change_members(&mut filter, &[chat("c1")], &[]);
        let DialogFilter::Filter(f) = filter else { unreachable!() };
        assert_eq!(f.exclude_peers.iter().filter_map(peer_id).collect::<Vec<_>>(), ["c2"]);
    }

    #[test]
    fn telegram_errors_become_waits_sign_outs_or_plain_text() {
        let rpc = |code, name: &str, value| {
            TgError::from(InvocationError::Rpc(grammers_mtsender::RpcError { code, name: name.into(), value, caused_by: None }))
        };
        assert!(matches!(rpc(420, "FLOOD_WAIT", Some(300)), TgError::Wait(300)));
        assert!(matches!(rpc(401, "AUTH_KEY_UNREGISTERED", None), TgError::SignedOut));
        assert!(matches!(rpc(400, "API_ID_INVALID", None), TgError::Other(m) if m.contains("my.telegram.org")));
    }

    #[tokio::test]
    async fn a_saved_login_opens_the_same_session_again() {
        let app = App { api_id: 1, api_hash: "x".into() };
        let login = SavedLogin { dc: 4, key: hex::encode([9u8; 256]) };
        let conn = Telegram.open(&app, Some(&login)).unwrap();
        let again = conn.saved_login().unwrap();
        assert_eq!((again.dc, again.key), (login.dc, login.key));
        let broken = SavedLogin { dc: 4, key: "00".into() };
        assert!(matches!(Telegram.open(&app, Some(&broken)), Err(TgError::SignedOut)));
    }
}
