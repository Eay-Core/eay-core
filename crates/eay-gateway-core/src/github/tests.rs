use super::{is_valid_repo_slug, parse_github_remote, save_auth, sync_project_tasks_at, StoredGitHubAuth};
use crate::store::{CreateTaskInput, GatewayStore};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[test]
fn parses_https_and_ssh_github_remotes() {
    assert_eq!(parse_github_remote("https://github.com/Eay-Core/eay-core.git"), Some(("Eay-Core".into(), "eay-core".into())));
    assert_eq!(parse_github_remote("git@github.com:nannndev/eay-workspace.git"), Some(("nannndev".into(), "eay-workspace".into())));
    assert_eq!(parse_github_remote("ssh://git@github.com/Eay-Core/site"), Some(("Eay-Core".into(), "site".into())));
    assert_eq!(parse_github_remote("https://gitlab.com/org/repo.git"), None);
}

#[test]
fn validates_repo_slugs_strictly() {
    assert!(is_valid_repo_slug("Eay-Core/eay-core"));
    assert!(is_valid_repo_slug("nannndev/eay-workspace"));
    assert!(!is_valid_repo_slug("../evil/repo"));
    assert!(!is_valid_repo_slug("owner/repo/extra"));
    assert!(!is_valid_repo_slug("owner/.hidden"));
}

/// A GitHub with 150 issues, newest first. Only #150 and #3 are open; #900 was deleted. Logs each request line.
async fn fake_github() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    let log: Arc<Mutex<Vec<String>>> = Default::default();
    let seen = log.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 16 * 1024];
            let n = socket.read(&mut buf).await.unwrap_or(0);
            let line = String::from_utf8_lossy(&buf[..n]).lines().next().unwrap_or("").to_string();
            let issue =
                |n: i64| json!({ "number": n, "title": format!("Issue {n}"), "state": if n == 150 || n == 3 { "open" } else { "closed" } });
            let (status, body) = if line.contains("&page=1 ") {
                ("200 OK", Value::from((51..=150).rev().map(issue).collect::<Vec<_>>()))
            } else if line.contains("&page=2 ") {
                ("200 OK", Value::from((1..=50).rev().map(issue).collect::<Vec<_>>()))
            } else if line.contains("/issues/900 ") {
                ("404 Not Found", json!({}))
            } else {
                ("200 OK", json!({}))
            };
            seen.lock().unwrap().push(line);
            let body = body.to_string();
            let head = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = socket.write_all(format!("{head}{body}").as_bytes()).await;
        }
    });
    (api, log)
}

#[tokio::test]
async fn sync_reads_every_page_and_only_deletes_when_asked() {
    let dir = tempfile::tempdir().unwrap();
    let store = GatewayStore::new(dir.path()).unwrap();
    let auth: StoredGitHubAuth =
        serde_json::from_value(json!({ "token": "t", "login": "me", "auth_method": "pat", "scopes": [] })).unwrap();
    save_auth(&store, &auth).unwrap();
    let pid = store.save_project(None, "Demo", "", &json!({}), None).unwrap().id;
    let link = |status: &str, num: i64| {
        let input = CreateTaskInput { title: format!("Issue {num}"), status: Some(status.into()), ..Default::default() };
        let id = store.create_task(&pid, &input).unwrap().id;
        store.set_task_github_link(&pid, &id, "o/r", num).unwrap();
        id
    };
    let old_closed = link("ready", 7); // on page 2
    let cancelled = link("cancelled", 8);
    let done_but_open = link("done", 3);
    let gone = link("ready", 900);
    let status = |id: &str| store.get_task_detail(&pid, id).unwrap().map(|d| d.task.status);
    let (api, log) = fake_github().await;

    let res = sync_project_tasks_at(&api, &store, &pid, None, "pull", Some("o/r"), None).await.unwrap();
    assert_eq!(status(&old_closed).as_deref(), Some("done"));
    assert_eq!(status(&cancelled).as_deref(), Some("cancelled"));
    assert_eq!(status(&gone).as_deref(), Some("ready"), "a pull never deletes");
    assert_eq!((res["updated_local"].as_i64(), res["deleted_local"].as_i64()), (Some(1), Some(0)));
    assert_eq!(res["pulled"], 100, "page 1 is imported, old closed issues are not");
    assert!(log.lock().unwrap().iter().all(|l| l.starts_with("GET ")), "a pull never writes to GitHub");

    log.lock().unwrap().clear();
    let res = sync_project_tasks_at(&api, &store, &pid, None, "both", Some("o/r"), None).await.unwrap();
    assert_eq!(status(&gone), None);
    assert_eq!((res["pulled"].as_i64(), res["deleted_local"].as_i64()), (Some(0), Some(1)));
    let writes: Vec<String> = log.lock().unwrap().iter().filter(|l| !l.starts_with("GET ")).cloned().collect();
    assert_eq!(writes, ["PATCH /repos/o/r/issues/3 HTTP/1.1"], "only the issue that is still open gets closed");
    assert_eq!(status(&done_but_open).as_deref(), Some("done"));
}
