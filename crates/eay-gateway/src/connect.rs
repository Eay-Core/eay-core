//! `eay-gateway connect|disconnect`: points coding tools on this machine at the gateway, or undoes it.
//! It only edits their config files, so the gateway does not have to be running.

use eay_gateway::core::connect::{self, ConnectError, Dirs, State, ToolState};

const USAGE: &str = "USAGE:
  eay-gateway connect                        List the supported tools and their state
  eay-gateway connect <TOOL> [OPTIONS]       Point a tool at the gateway
  eay-gateway disconnect <TOOL> [--force]    Put back its previous settings

TOOLS: claude-code, codex, antigravity

OPTIONS:
  --url <URL>   Gateway address (default: http://127.0.0.1:<port>, port from EAY_GATEWAY_PORT or 20129)
  --key <KEY>   Virtual key (gw-sk-…) the tool should use
  --force       Also replace values that were edited after connecting";

/// Runs `connect` or `disconnect` with its arguments and returns the process exit code.
pub fn run(command: &str, args: &[String], port: u16) -> i32 {
    let (mut tool, mut url, mut key, mut force) = (None, format!("http://127.0.0.1:{port}"), None, false);
    let connecting = command == "connect";
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            option @ ("--url" | "--key") if connecting => match args.next() {
                Some(v) if option == "--url" => url = v.clone(),
                Some(v) => key = Some(v.as_str()),
                None => return usage_error(&format!("{option} requires a value")),
            },
            "--force" if !connecting => force = true,
            name if tool.is_none() && !name.starts_with('-') => tool = Some(name),
            other => return usage_error(&format!("unknown argument: {other}")),
        }
    }
    let result = Dirs::from_env().and_then(|dirs| match tool {
        None if connecting => Ok(connect::list(&dirs, &url).iter().map(describe).collect::<Vec<_>>().join("\n")),
        None => Err(ConnectError::BadRequest("name the tool to disconnect: claude-code, codex or antigravity".into())),
        Some(t) if connecting => connect::connect(&dirs, t, &url, key)
            .map(|s| format!("{}\nRestart {} if it is running. Undo with: eay-gateway disconnect {t}", describe(&s), s.name)),
        Some(t) => connect::disconnect(&dirs, t, &url, force).map(|s| describe(&s)),
    });
    match result {
        Ok(text) => {
            println!("{text}");
            0
        }
        Err(ConnectError::Edited(keys)) => {
            eprintln!("error: nothing was changed: {} changed since connecting", keys.join(", "));
            eprintln!("To restore the old values anyway: eay-gateway disconnect {} --force", tool.unwrap_or_default());
            1
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

fn usage_error(message: &str) -> i32 {
    eprintln!("error: {message}\n\n{USAGE}");
    2
}

fn describe(tool: &ToolState) -> String {
    let state = match (tool.state, tool.base_url.as_deref()) {
        (State::Unreadable, _) => tool.error.clone().unwrap_or_default(),
        (State::Connected, _) => "connected".into(),
        (State::Elsewhere, Some(url)) => format!("points to {url}"),
        _ if !tool.installed => "not installed".into(),
        _ => "not connected".into(),
    };
    format!("{:<12} {state}  ({})", tool.id, tool.config_path.display())
}
