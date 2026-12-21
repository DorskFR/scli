//! scli — token-frugal Slack CLI.
//!
//! One file on purpose (mirrors the `yt` project). Compact, line-oriented output;
//! a single user token (`SLACK_TOKEN`, xoxp-…) drives everything.

use std::io::Read as _;
use std::path::PathBuf;

use anyhow::{anyhow, bail, Context, Result};
use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;
use serde_json::Value;

const API: &str = "https://slack.com/api";

/// Slack Web API base URL; `SCLI_API_URL` overrides it (mock servers, proxies).
fn api_base(env: Option<String>) -> String {
    env.filter(|s| !s.is_empty())
        .map(|s| s.trim_end_matches('/').to_string())
        .unwrap_or_else(|| API.to_string())
}

#[derive(Parser)]
#[command(
    version,
    about = "Token-frugal Slack CLI (env: SLACK_TOKEN; config: ~/.config/scli/config.json)"
)]
struct Cli {
    /// Named workspace from config to use (overrides default).
    #[arg(long, global = true)]
    workspace: Option<String>,
    /// Read commands: emit one raw Slack JSON record per line (NDJSON) instead of text.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Read-only Slack operations (safe to expose broadly).
    #[command(subcommand)]
    Read(ReadCmd),

    /// State-changing Slack operations (posting, reacting, credentials).
    #[command(subcommand)]
    Write(WriteCmd),

    /// Print a shell completion script: scli completions <bash|zsh|fish|powershell|elvish>
    ///
    /// e.g. `scli completions fish > ~/.config/fish/completions/scli.fish`
    Completions {
        /// Shell to generate completions for.
        shell: Shell,
    },
}

/// Read-only tier: nothing here mutates Slack state.
#[derive(Subcommand)]
enum ReadCmd {
    /// List channels as `ID\tNAME` (public, private, DMs, group DMs).
    Channels {
        /// Which conversation kinds to list.
        #[arg(long, value_enum, default_value_t = ChannelType::All)]
        r#type: ChannelType,
        /// Optional case-insensitive substring filter (client-side).
        filter: Option<String>,
    },
    /// List users as `ID\tNAME\tREAL_NAME`.
    Users {
        /// Optional case-insensitive substring filter (client-side).
        filter: Option<String>,
    },
    /// List configured workspaces.
    Workspaces,

    /// Search cached channels AND users by case-insensitive substring.
    ///
    /// Prints `chan|user\tID\tNAME` — the quick way to find an id.
    Ls {
        /// Case-insensitive substring matched against channel and user names.
        query: String,
    },

    /// Read recent messages in a channel.
    Messages {
        /// Channel ID (C…/G…/D…) or #name / @user.
        channel: String,
        /// Max messages to fetch (Slack caps history at 1000).
        #[arg(short, long, default_value_t = 20, value_parser = history_limit)]
        limit: u32,
    },
    /// Read a thread's replies.
    Thread {
        /// Channel ID (C…/G…/D…) or #name / @user.
        channel: String,
        /// Thread parent message ts, e.g. 1700000000.000100.
        ts: String,
    },
    /// Read a DM with a user.
    Dm {
        /// User ID (U…/W…) or @name.
        user: String,
        /// Max messages to fetch (Slack caps history at 1000).
        #[arg(short, long, default_value_t = 20, value_parser = history_limit)]
        limit: u32,
    },

    /// List attachments on a message; optionally download them.
    Files {
        /// Channel ID (C…/G…/D…) or #name / @user.
        channel: String,
        /// Message ts, e.g. 1700000000.000100.
        ts: String,
        /// Download files into this directory instead of just listing.
        #[arg(long)]
        download: Option<PathBuf>,
    },

    /// Full-text message search (Slack `search.messages`; needs the `search:read`
    /// scope on a user token).
    ///
    /// The query passes through verbatim, so Slack modifiers work as-is:
    /// `in:#chan`, `from:@user`, `before:`/`after:`/`on:`, `has:link`, "exact phrase".
    /// Prints `CHANNEL_ID\tCHANNEL\tTS\tUSER\tTEXT` — a hit's ts feeds `read thread`.
    Search {
        /// Slack search query, modifiers included.
        query: String,
        /// Max hits to return; above 100 pages through results (capped at 1000).
        #[arg(short, long, default_value_t = 20, value_parser = search_limit)]
        limit: u32,
        /// Result order.
        #[arg(long, value_enum, default_value_t = SearchSort::Score)]
        sort: SearchSort,
    },

    /// Compose a message payload locally without sending (prints JSON for inspection).
    Draft {
        /// Channel ID (C…/G…/D…) or #name / @user.
        channel: String,
        /// Message text, or omit / "-" to read from stdin.
        #[arg(allow_hyphen_values = true)]
        text: Option<String>,
        /// Reply in this thread (parent message ts).
        #[arg(long)]
        thread: Option<String>,
    },
}

/// Write tier: everything here changes Slack (or local credential) state.
#[derive(Subcommand)]
enum WriteCmd {
    /// Send a message; optionally in a thread and/or with file attachments.
    ///
    /// `&`, `<` and `>` are escaped so the text shows as written; well-formed
    /// `<@U…>`, `<#C…>` and `<https://…|label>` stay live. `<!here>`, `<!channel>`,
    /// `<!everyone>` and `<!subteam^…>` are shown literally unless --allow-broadcast.
    Send {
        /// Channel ID (C…/G…/D…) or #name / @user.
        channel: String,
        /// Message text, or omit / "-" to read from stdin.
        #[arg(allow_hyphen_values = true)]
        text: Option<String>,
        /// Reply in this thread (parent message ts).
        #[arg(long)]
        thread: Option<String>,
        /// Attach a file (repeatable).
        #[arg(short, long)]
        file: Vec<PathBuf>,
        /// Send the text verbatim as Slack markup (no escaping at all).
        #[arg(long)]
        raw: bool,
        /// Keep <!here>/<!channel>/<!everyone>/<!subteam^…> as real broadcast mentions.
        #[arg(long)]
        allow_broadcast: bool,
    },

    /// Add a reaction to a message.
    React {
        /// Channel ID (C…/G…/D…) or #name / @user.
        channel: String,
        /// Message ts, e.g. 1700000000.000100.
        ts: String,
        /// Emoji name without colons, e.g. thumbsup
        emoji: String,
    },

    /// Replace the text of a sent message (chat.update); same escaping as `send`.
    ///
    /// Only messages the token owns can be edited; thread replies have their own ts.
    /// Attachments and files on the message are kept.
    Edit {
        /// Channel ID (C…/G…/D…) or #name / @user.
        channel: String,
        /// Message ts, e.g. 1700000000.000100.
        ts: String,
        /// New message text, or omit / "-" to read from stdin.
        #[arg(allow_hyphen_values = true)]
        text: Option<String>,
        /// Send the text verbatim as Slack markup (no escaping at all).
        #[arg(long)]
        raw: bool,
        /// Keep <!here>/<!channel>/<!everyone>/<!subteam^…> as real broadcast mentions.
        #[arg(long)]
        allow_broadcast: bool,
    },

    /// Delete a message (chat.delete); thread replies have their own ts.
    Delete {
        /// Channel ID (C…/G…/D…) or #name / @user.
        channel: String,
        /// Message ts, e.g. 1700000000.000100.
        ts: String,
    },

    /// Reminders (DEPRECATED by Slack since 2023 — may stop working).
    #[command(subcommand)]
    Remind(Remind),

    /// Save a workspace to config.
    ///
    /// Use a normal token (xoxp-/xoxb-), or a browser-session token (xoxc-…)
    /// together with its `d` cookie (xoxd-…) copied from the Slack web client.
    /// Pipe the token on stdin (`scli write auth myteam < token.txt`) to keep it
    /// out of shell history and the process list.
    Auth {
        /// Workspace name to save under, e.g. myteam.
        name: String,
        /// Slack token (xoxp-/xoxb-/xoxc-…), or omit / "-" to read it from stdin.
        token: Option<String>,
        /// The `d` cookie (xoxd-…) for an xoxc- session token; defaults to $SLACK_COOKIE.
        #[arg(long)]
        cookie: Option<String>,
    },
    /// Set the default workspace.
    Default {
        /// Name of a workspace saved with `scli write auth`.
        name: String,
    },

    /// Force-refresh the local id<->name cache now.
    Sync,

    /// Update scli in place to the latest GitHub release.
    Update {
        /// Only report whether a newer version exists; don't install.
        #[arg(long)]
        check: bool,
    },
}

#[derive(Subcommand)]
enum Remind {
    /// List your reminders.
    List,
    /// Create a reminder: scli write remind add "text" --at "in 30 minutes"
    Add {
        /// Reminder text.
        #[arg(allow_hyphen_values = true)]
        text: String,
        /// When, in Slack's natural language or a unix ts, e.g. 'in 30 minutes'.
        #[arg(long)]
        at: String,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
enum ChannelType {
    Public,
    Private,
    Dm,
    Mpim,
    All,
}

impl ChannelType {
    fn api_types(self) -> &'static str {
        match self {
            Self::Public => "public_channel",
            Self::Private => "private_channel",
            Self::Dm => "im",
            Self::Mpim => "mpim",
            Self::All => "public_channel,private_channel,mpim,im",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
enum SearchSort {
    Score,
    Timestamp,
}

impl SearchSort {
    fn as_str(self) -> &'static str {
        match self {
            Self::Score => "score",
            Self::Timestamp => "timestamp",
        }
    }
}

const HISTORY_LIMIT_MAX: u32 = 1000;

fn history_limit(s: &str) -> Result<u32, String> {
    let n: u32 = s.parse().map_err(|e| format!("{e}"))?;
    if n == 0 {
        return Err("must be at least 1".into());
    }
    Ok(n.min(HISTORY_LIMIT_MAX))
}

/// Print one text-mode line: server-sourced text is made terminal-safe.
macro_rules! out {
    ($($arg:tt)*) => {
        write_stdout(&sanitize_display(&format!($($arg)*)))
    };
}

/// Write a line to stdout; a closed pipe (`| head`) ends the process quietly
/// with status 0 instead of a panic.
fn write_stdout(line: &str) {
    use std::io::Write as _;
    let mut out = std::io::stdout().lock();
    if let Err(e) = writeln!(out, "{line}") {
        if e.kind() == std::io::ErrorKind::BrokenPipe {
            std::process::exit(0);
        }
        panic!("failed printing to stdout: {e}");
    }
}

fn display_unsafe(c: char) -> bool {
    (c.is_control() && c != '\n' && c != '\t')
        || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Make server-sourced text safe for a terminal: control characters (except
/// newline and tab) and bidi overrides become visible `\x..`/`\u{..}` escapes;
/// a CR that ends a CRLF line is dropped.
fn sanitize_display(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.chars().any(display_unsafe) {
        return s.into();
    }
    let mut out = String::with_capacity(s.len() + 8);
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' && chars.peek() == Some(&'\n') {
            continue;
        }
        if !display_unsafe(c) {
            out.push(c);
        } else if (c as u32) < 0x100 {
            out.push_str(&format!("\\x{:02x}", c as u32));
        } else {
            out.push_str(&format!("\\u{{{:x}}}", c as u32));
        }
    }
    out.into()
}

const SEARCH_PAGE_MAX: u32 = 100;
const SEARCH_LIMIT_MAX: u32 = 1000;

fn search_limit(s: &str) -> Result<u32, String> {
    let n: u32 = s.parse().map_err(|e| format!("{e}"))?;
    if n == 0 {
        return Err("must be at least 1".into());
    }
    Ok(n.min(SEARCH_LIMIT_MAX))
}

fn main() {
    if let Err(e) = run() {
        // Bold red "error:" via anstream: color is auto-stripped when stderr is
        // not a TTY or NO_COLOR/CLICOLOR say so (agent-safe).
        let red = anstyle::Style::new()
            .fg_color(Some(anstyle::AnsiColor::Red.into()))
            .bold();
        let msg = sanitize_display(&format!("{e:#}")).into_owned();
        anstream::eprintln!("{red}error:{red:#} {msg}");
        std::process::exit(exit_code(&e));
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();

    // `update` manages the binary itself; no Slack client and no update notice.
    if let Cmd::Write(WriteCmd::Update { check }) = cli.cmd {
        return self_update(check);
    }

    // `completions` emits a shell script to stdout; no Slack client, no notice.
    if let Cmd::Completions { shell } = cli.cmd {
        let mut cmd = Cli::command();
        let name = cmd.get_name().to_string();
        let mut buf = Vec::new();
        clap_complete::generate(shell, &mut cmd, name, &mut buf);
        write_stdout(String::from_utf8_lossy(&buf).trim_end_matches('\n'));
        return Ok(());
    }

    // Best-effort "newer version available" notice on every other command.
    update_notice();

    // Offline commands handled before building a client.
    match &cli.cmd {
        Cmd::Write(WriteCmd::Auth {
            name,
            token,
            cookie,
        }) => {
            if token.as_deref().is_some_and(|t| t != "-") || cookie.is_some() {
                eprintln!(
                    "warning: credentials on the command line end up in shell history and the \
                     process list; pipe the token on stdin and set SLACK_COOKIE instead"
                );
            }
            let token = read_secret(token.clone())?;
            let cookie = cookie.clone().or_else(|| {
                std::env::var("SLACK_COOKIE")
                    .ok()
                    .filter(|c| !c.is_empty() && token.starts_with("xoxc-"))
            });
            return auth(name, &token, cookie.as_deref());
        }
        Cmd::Read(ReadCmd::Workspaces) => return workspaces(cli.json),
        Cmd::Write(WriteCmd::Default { name }) => return set_default(name),
        Cmd::Read(ReadCmd::Draft {
            channel,
            text,
            thread,
        }) => {
            let body = read_text(text.clone())?;
            let mut p = serde_json::json!({ "channel": channel, "text": body });
            if let Some(t) = thread {
                p["thread_ts"] = Value::String(t.clone());
            }
            write_stdout(&p.to_string());
            return Ok(());
        }
        _ => {}
    }

    let mut c = Client::resolve(cli.workspace.as_deref())?;
    c.json = cli.json;

    match cli.cmd {
        Cmd::Read(r) => match r {
            ReadCmd::Channels { r#type, filter } => c.channels(r#type, filter.as_deref()),
            ReadCmd::Users { filter } => c.users(filter.as_deref()),
            ReadCmd::Messages { channel, limit } => c.read(&channel, limit),
            ReadCmd::Thread { channel, ts } => c.thread(&channel, &ts),
            ReadCmd::Dm { user, limit } => c.dm(&user, limit),
            ReadCmd::Files {
                channel,
                ts,
                download,
            } => c.files(&channel, &ts, download),
            ReadCmd::Ls { query } => c.ls(&query),
            ReadCmd::Search { query, limit, sort } => c.search(&query, limit, sort),
            // offline reads already handled
            ReadCmd::Workspaces | ReadCmd::Draft { .. } => unreachable!(),
        },
        Cmd::Write(w) => match w {
            WriteCmd::Send {
                channel,
                text,
                thread,
                file,
                raw,
                allow_broadcast,
            } => {
                let text = outgoing_text(read_text(text)?, raw, allow_broadcast);
                c.send(&channel, text, thread, &file)
            }
            WriteCmd::Edit {
                channel,
                ts,
                text,
                raw,
                allow_broadcast,
            } => {
                let text = outgoing_text(read_text(text)?, raw, allow_broadcast);
                c.edit(&channel, &ts, &text)
            }
            WriteCmd::React { channel, ts, emoji } => c.react(&channel, &ts, &emoji),
            WriteCmd::Delete { channel, ts } => c.delete(&channel, &ts),
            WriteCmd::Remind(Remind::List) => c.remind_list(),
            WriteCmd::Remind(Remind::Add { text, at }) => c.remind_add(&text, &at),
            WriteCmd::Sync => c.sync(),
            // offline writes already handled
            WriteCmd::Auth { .. } | WriteCmd::Default { .. } | WriteCmd::Update { .. } => {
                unreachable!()
            }
        },
        // self-managed commands already handled
        Cmd::Completions { .. } => unreachable!(),
    }?;
    Ok(())
}

/// Case-insensitive substring test.
fn contains_ci(haystack: &str, needle: &str) -> bool {
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

fn outgoing_text(text: String, raw: bool, allow_broadcast: bool) -> String {
    if raw {
        return text;
    }
    let (escaped, neutralized) = escape_mrkdwn(&text, allow_broadcast);
    if !neutralized.is_empty() {
        eprintln!(
            "note: sent {} as plain text (no notification); pass --allow-broadcast to ping",
            neutralized.join(" ")
        );
    }
    escaped
}

/// Read message text from an arg, or stdin when omitted / "-".
fn read_text(arg: Option<String>) -> Result<String> {
    match arg.as_deref() {
        Some("-") | None => {
            let mut s = String::new();
            std::io::stdin()
                .read_to_string(&mut s)
                .context("reading stdin")?;
            Ok(s.trim_end().to_string())
        }
        Some(t) => Ok(t.to_string()),
    }
}

/// A secret from an arg, or from stdin when omitted / "-" (first line on a TTY).
fn read_secret(arg: Option<String>) -> Result<String> {
    use std::io::IsTerminal as _;
    let raw = match arg.as_deref() {
        Some("-") | None => {
            let stdin = std::io::stdin();
            let mut s = String::new();
            if stdin.is_terminal() {
                eprint!("token: ");
                stdin.read_line(&mut s).context("reading token")?;
            } else {
                stdin
                    .lock()
                    .read_to_string(&mut s)
                    .context("reading stdin")?;
            }
            s
        }
        Some(t) => t.to_string(),
    };
    let token = raw.trim().to_string();
    if token.is_empty() {
        bail!("no token given (pass it on stdin)");
    }
    Ok(token)
}

// ---------------------------------------------------------------------------
// HTTP client
// ---------------------------------------------------------------------------

struct Client {
    token: String,
    /// The `d` cookie value (without the `d=` prefix), required for xoxc- tokens.
    cookie: Option<String>,
    /// Cache key for this workspace: config name, or `env-<hash>` for SLACK_TOKEN.
    workspace: String,
    /// Read commands print raw Slack records as NDJSON instead of text.
    json: bool,
    /// `SCLI_API_URL`, when set.
    api_override: Option<String>,
    /// Base dir for the id<->name cache; `None` disables caching.
    cache_dir: Option<PathBuf>,
    api: ureq::Agent,
    api_timeout: std::time::Duration,
    files: ureq::Agent,
}

const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const API_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
const TRANSFER_STALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Agent for Web API calls: bounded connect and total time.
fn api_agent(timeout: std::time::Duration) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(CONNECT_TIMEOUT)
        .timeout(timeout)
        .build()
}

/// Agent for file transfers: no total limit, but a stalled read or write fails;
/// credentials are never carried across redirects.
fn file_agent(stall: std::time::Duration) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(CONNECT_TIMEOUT)
        .timeout_read(stall)
        .timeout_write(stall)
        .redirect_auth_headers(ureq::RedirectAuthHeaders::Never)
        .build()
}

impl Client {
    fn resolve(workspace: Option<&str>) -> Result<Client> {
        // env wins when set and no explicit --workspace
        if workspace.is_none() {
            if let Ok(token) = std::env::var("SLACK_TOKEN") {
                if !token.is_empty() {
                    let cookie = std::env::var("SLACK_COOKIE").ok().filter(|s| !s.is_empty());
                    // Synthetic, token-scoped key so distinct env tokens don't share a cache.
                    let key = format!("env-{}", short_hash(&token));
                    return Client::new(token, cookie, key);
                }
            }
        }
        let cfg = load_config()?;
        let servers = cfg.get("servers").and_then(Value::as_object);
        let name = match workspace {
            Some(n) => n.to_string(),
            None => match cfg.get("default").and_then(Value::as_str) {
                Some(d) => d.to_string(),
                None => match servers {
                    Some(s) if s.len() == 1 => s.keys().next().unwrap().clone(),
                    _ => {
                        bail!("no workspace: set SLACK_TOKEN, or `scli write auth <name> <token>`")
                    }
                },
            },
        };
        let server = servers
            .and_then(|s| s.get(&name))
            .ok_or_else(|| anyhow!("unknown workspace '{name}'"))?;
        let token = server
            .get("token")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("workspace '{name}' has no token"))?
            .to_string();
        let cookie = server
            .get("cookie")
            .and_then(Value::as_str)
            .map(str::to_string);
        Client::new(token, cookie, name)
    }

    /// Build a client, validating that xoxc- session tokens carry a cookie.
    fn new(token: String, cookie: Option<String>, workspace: String) -> Result<Client> {
        if token.starts_with("xoxc-") && cookie.is_none() {
            bail!("xoxc- session token needs a cookie: pass --cookie xoxd-… (or set SLACK_COOKIE)");
        }
        Ok(Client {
            token,
            cookie,
            workspace,
            json: false,
            api_override: api_override(),
            cache_dir: cache_base().ok(),
            api: api_agent(API_TIMEOUT),
            api_timeout: API_TIMEOUT,
            files: file_agent(TRANSFER_STALL_TIMEOUT),
        })
    }

    /// POST application/x-www-form-urlencoded (the Slack Web API convention).
    fn call(&self, method: &str, params: &[(&str, &str)]) -> Result<Value> {
        let base = api_base(self.api_override.clone());
        let mut req = self
            .api
            .post(&format!("{base}/{method}"))
            .set("Authorization", &format!("Bearer {}", self.token));
        if let Some(c) = &self.cookie {
            req = req.set("Cookie", &format!("d={c}"));
        }
        read(req.send_form(params), method, self.api_timeout)
    }

    /// GET a file URL; the token and session cookie go only to Slack-owned hosts.
    fn get_bytes(&self, url: &str) -> Result<Vec<u8>> {
        let auth = file_auth_allowed(url, self.api_override.as_deref())
            .then_some((self.token.as_str(), self.cookie.as_deref()));
        fetch_file(&self.files, url, auth)
    }

    // --- channels / users -------------------------------------------------

    fn channels(&self, kind: ChannelType, filter: Option<&str>) -> Result<()> {
        let types = kind.api_types();
        let users = if types.contains("im") {
            self.maps(&[Dir::Users], false)?.0.users
        } else {
            Vec::new()
        };
        let mut cursor = String::new();
        let mut n = 0;
        loop {
            let v = self.call(
                "conversations.list",
                &[
                    ("types", types),
                    ("limit", "200"),
                    ("exclude_archived", "true"),
                    ("cursor", &cursor),
                ],
            )?;
            for ch in v["channels"].as_array().unwrap_or(&vec![]).iter() {
                let id = ch["id"].as_str().unwrap_or("");
                let name = match ch["name"].as_str() {
                    Some(n) => flatten(n),
                    None => dm_label(ch["user"].as_str().unwrap_or("?"), &users),
                };
                if filter.map(|q| contains_ci(&name, q)).unwrap_or(true) {
                    if self.json {
                        emit_json(ch)?;
                    } else {
                        out!("{id}\t{name}");
                    }
                    n += 1;
                }
            }
            cursor = next_cursor(&v);
            if cursor.is_empty() {
                break;
            }
        }
        if n == 0 && !self.json {
            eprintln!("no channels");
        }
        Ok(())
    }

    fn users(&self, filter: Option<&str>) -> Result<()> {
        let mut cursor = String::new();
        let mut n = 0;
        loop {
            let v = self.call("users.list", &[("limit", "200"), ("cursor", &cursor)])?;
            for u in v["members"].as_array().unwrap_or(&vec![]).iter() {
                if u["deleted"].as_bool().unwrap_or(false) {
                    continue;
                }
                let id = u["id"].as_str().unwrap_or("");
                let name = flatten(u["name"].as_str().unwrap_or(""));
                let real = flatten(u["profile"]["real_name"].as_str().unwrap_or(""));
                if filter
                    .map(|q| contains_ci(&name, q) || contains_ci(&real, q))
                    .unwrap_or(true)
                {
                    if self.json {
                        emit_json(u)?;
                    } else {
                        out!("{id}\t{name}\t{real}");
                    }
                    n += 1;
                }
            }
            cursor = next_cursor(&v);
            if cursor.is_empty() {
                break;
            }
        }
        if n == 0 && !self.json {
            eprintln!("no users");
        }
        Ok(())
    }

    // --- reading ----------------------------------------------------------

    fn read(&self, channel: &str, limit: u32) -> Result<()> {
        let id = self.resolve_channel(channel, false)?;
        let msgs =
            self.paged_messages("conversations.history", &[("channel", &id)], Some(limit))?;
        self.print_messages(&msgs)
    }

    fn thread(&self, channel: &str, ts: &str) -> Result<()> {
        let id = self.resolve_channel(channel, false)?;
        let msgs = self.paged_messages(
            "conversations.replies",
            &[("channel", &id), ("ts", ts)],
            None,
        )?;
        self.print_messages(&msgs)
    }

    /// Follow `next_cursor` until exhausted or `max` messages collected. Slack
    /// may under-fill a page, and `conversations.replies` repeats the parent on
    /// every page, so pages are merged with `merge_page`.
    fn paged_messages(
        &self,
        method: &str,
        params: &[(&str, &str)],
        max: Option<u32>,
    ) -> Result<Vec<Value>> {
        let mut acc: Vec<Value> = Vec::new();
        let mut cursor = String::new();
        loop {
            let lim = page_limit(acc.len(), max).to_string();
            let mut p = params.to_vec();
            p.push(("limit", &lim));
            if !cursor.is_empty() {
                p.push(("cursor", &cursor));
            }
            let v = self.call(method, &p)?;
            cursor = next_cursor(&v);
            if !merge_page(&mut acc, &v, max) || cursor.is_empty() {
                return Ok(acc);
            }
        }
    }

    fn dm(&self, user: &str, limit: u32) -> Result<()> {
        let uid = self.resolve_user(user)?;
        let id = self.existing_dm(&uid, user)?;
        self.read(&id, limit)
    }

    fn print_messages(&self, msgs: &[Value]) -> Result<()> {
        let msgs = chronological(msgs);
        if self.json {
            return emit_json_all(msgs.iter());
        }
        if msgs.is_empty() {
            eprintln!("no messages");
            return Ok(());
        }
        for m in &msgs {
            out!("{}", message_line(m));
        }
        Ok(())
    }

    /// `scli read search` — server-side full-text search via `search.messages`.
    /// Tier-2 rate limit (~20 req/min): a 429 is surfaced, never retried here.
    fn search(&self, query: &str, limit: u32, sort: SearchSort) -> Result<()> {
        let sort = sort.as_str();
        let count = limit.clamp(1, SEARCH_PAGE_MAX).to_string();
        let (matches, total) = collect_search(limit, |page| {
            let page = page.to_string();
            self.call(
                "search.messages",
                &[
                    ("query", query),
                    ("count", &count),
                    ("sort", sort),
                    ("page", &page),
                ],
            )
        })?;
        if self.json {
            emit_json_all(matches.iter())?;
        } else {
            if matches.is_empty() {
                eprintln!("no matches");
                return Ok(());
            }
            for m in &matches {
                let chan_id = m["channel"]["id"].as_str().unwrap_or("");
                let chan = flatten(m["channel"]["name"].as_str().unwrap_or(""));
                let ts = m["ts"].as_str().unwrap_or("");
                let user = flatten(m["username"].as_str().or(m["user"].as_str()).unwrap_or("?"));
                let text = flatten(m["text"].as_str().unwrap_or(""));
                out!("{chan_id}\t{chan}\t{ts}\t{user}\t{text}");
            }
        }
        if let Some(hint) = search_hint(matches.len(), total, limit) {
            eprintln!("{hint}");
        }
        Ok(())
    }

    // --- files ------------------------------------------------------------

    /// The message with exactly this ts: a top-level message via history, else
    /// a thread reply found by paging the thread.
    fn message(&self, channel: &str, ts: &str) -> Result<Value> {
        let v = self.call(
            "conversations.history",
            &[
                ("channel", channel),
                ("latest", ts),
                ("oldest", ts),
                ("inclusive", "true"),
                ("limit", "1"),
            ],
        )?;
        if let Some(m) = message_with_ts(&v, ts) {
            return Ok(m);
        }
        let thread = self.paged_messages(
            "conversations.replies",
            &[("channel", channel), ("ts", ts)],
            None,
        )?;
        find_ts(&thread, ts).ok_or_else(|| anyhow!("message {ts} not found"))
    }

    fn files(&self, channel: &str, ts: &str, download: Option<PathBuf>) -> Result<()> {
        let id = self.resolve_channel(channel, false)?;
        let msg = self.message(&id, ts)?;
        let files = msg["files"].as_array().cloned().unwrap_or_default();
        let attachments = msg["attachments"].as_array().cloned().unwrap_or_default();
        if self.json {
            emit_json_all(attachments.iter().chain(files.iter()))?;
            if download.is_none() {
                return Ok(());
            }
        } else if files.is_empty() && attachments.is_empty() {
            eprintln!("no files or attachments");
            return Ok(());
        }
        // Link/rich attachments (unfurls, bot/app cards): content lives in the
        // attachments array, not files. Downloading applies to uploaded files only.
        if !self.json {
            for a in &attachments {
                out!("attachment\t{}", attachment_text(a));
            }
        }
        if let Some(dir) = &download {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        for f in &files {
            let raw_name = f["name"].as_str().unwrap_or("file");
            let name = &flatten(raw_name);
            let fid = f["id"].as_str().unwrap_or("");
            let url = f["url_private_download"]
                .as_str()
                .or(f["url_private"].as_str())
                .unwrap_or("");
            match &download {
                None if self.json => {}
                None => out!("{name}\t{url}"),
                Some(dir) => match download_url(f, api_override().as_deref()) {
                    Err(reason) => {
                        if self.json {
                            emit_json(&serde_json::json!({
                                "skipped": raw_name, "id": fid, "reason": reason
                            }))?;
                        } else {
                            out!("skipped {name}\t({reason})");
                        }
                    }
                    Ok(url) => {
                        let bytes = self.get_bytes(url)?;
                        let path = write_new_file(dir, &safe_file_name(name, fid), fid, &bytes)?;
                        if self.json {
                            emit_json(&serde_json::json!({
                                "saved": path.display().to_string(), "id": fid
                            }))?;
                        } else {
                            out!("saved {}", path.display());
                        }
                    }
                },
            }
        }
        Ok(())
    }

    // --- sending ----------------------------------------------------------

    fn send(
        &self,
        channel: &str,
        text: String,
        thread: Option<String>,
        files: &[PathBuf],
    ) -> Result<()> {
        let id = self.resolve_channel(channel, true)?;
        if files.is_empty() {
            let mut params = vec![("channel", id.as_str()), ("text", text.as_str())];
            if let Some(t) = &thread {
                params.push(("thread_ts", t));
            }
            let v = self.call("chat.postMessage", &params)?;
            out!("{}", v["ts"].as_str().unwrap_or("ok"));
        } else {
            let mut ids = Vec::with_capacity(files.len());
            for f in files {
                ids.push(self.upload_file(f)?);
            }
            let v = self.complete_upload(&id, &ids, &text, thread.as_deref())?;
            out!("{}", shared_ts(&v).unwrap_or_else(|| ids.join(",")));
        }
        Ok(())
    }

    /// First two steps of the external upload flow (files.upload is deprecated):
    /// reserve an upload URL, then POST the bytes. Returns the file id.
    fn upload_file(&self, path: &PathBuf) -> Result<String> {
        let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        let filename = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("upload");
        let len = bytes.len().to_string();

        let v = self.call(
            "files.getUploadURLExternal",
            &[("filename", filename), ("length", &len)],
        )?;
        let upload_url = v["upload_url"]
            .as_str()
            .ok_or_else(|| anyhow!("no upload_url returned"))?;
        let file_id = v["file_id"]
            .as_str()
            .ok_or_else(|| anyhow!("no file_id returned"))?
            .to_string();

        self.files
            .post(upload_url)
            .send_bytes(&bytes)
            .map_err(|e| transfer_error("uploading file bytes", e))?;
        Ok(file_id)
    }

    /// Final step: attach every uploaded file to a single message.
    fn complete_upload(
        &self,
        channel: &str,
        ids: &[String],
        comment: &str,
        thread: Option<&str>,
    ) -> Result<Value> {
        let files_json = files_payload(ids).to_string();
        let mut params = vec![
            ("files", files_json.as_str()),
            ("channel_id", channel),
            ("initial_comment", comment),
        ];
        if let Some(t) = thread {
            params.push(("thread_ts", t));
        }
        self.call("files.completeUploadExternal", &params)
    }

    fn react(&self, channel: &str, ts: &str, emoji: &str) -> Result<()> {
        let id = self.resolve_channel(channel, true)?;
        let name = emoji.trim_matches(':');
        self.call(
            "reactions.add",
            &[("channel", &id), ("timestamp", ts), ("name", name)],
        )?;
        out!("ok");
        Ok(())
    }

    fn edit(&self, channel: &str, ts: &str, text: &str) -> Result<()> {
        if text.is_empty() {
            bail!("refusing to edit to empty text; use `scli write delete` to remove a message");
        }
        let id = self.resolve_channel(channel, true)?;
        let v = self.call(
            "chat.update",
            &[("channel", &id), ("ts", ts), ("text", text)],
        )?;
        let ts = v["ts"].as_str().unwrap_or(ts);
        out!("edited\t{id}\t{ts}");
        Ok(())
    }

    fn delete(&self, channel: &str, ts: &str) -> Result<()> {
        let id = self.resolve_channel(channel, true)?;
        self.call("chat.delete", &[("channel", &id), ("ts", ts)])?;
        out!("deleted\t{id}\t{ts}");
        Ok(())
    }

    // --- reminders (deprecated) ------------------------------------------

    fn remind_list(&self) -> Result<()> {
        eprintln!("warning: Slack reminders.* is deprecated and may stop working");
        let v = self.call("reminders.list", &[])?;
        let rs = v["reminders"].as_array().cloned().unwrap_or_default();
        if rs.is_empty() {
            eprintln!("no reminders");
            return Ok(());
        }
        for r in &rs {
            let id = r["id"].as_str().unwrap_or("");
            let time = r["time"].as_i64().unwrap_or(0);
            let text = flatten(r["text"].as_str().unwrap_or(""));
            out!("{id}\t{time}\t{text}");
        }
        Ok(())
    }

    fn remind_add(&self, text: &str, at: &str) -> Result<()> {
        eprintln!("warning: Slack reminders.* is deprecated and may stop working");
        let v = self.call("reminders.add", &[("text", text), ("time", at)])?;
        out!("{}", v["reminder"]["id"].as_str().unwrap_or("ok"));
        Ok(())
    }

    // --- cache ------------------------------------------------------------

    /// The cached directories, refetching each of `dirs` that is stale (or all
    /// of them with `force`). Returns the maps and whether anything was fetched.
    fn maps(&self, dirs: &[Dir], force: bool) -> Result<(Maps, bool)> {
        let mut m = self.load_maps().unwrap_or_default();
        let mut fetched = false;
        for &d in dirs {
            if force || !m.is_fresh(d, now_secs()) {
                self.fetch_dir(&mut m, d)?;
                fetched = true;
            }
        }
        if fetched {
            self.save_maps(&m).ok();
        }
        Ok((m, fetched))
    }

    /// Look something up in one cached directory, refetching only that
    /// directory, and only when the cached copy misses.
    fn lookup<T>(&self, d: Dir, find: impl Fn(&Maps) -> Result<Option<T>>) -> Result<Option<T>> {
        let (m, fetched) = self.maps(&[d], false)?;
        if let Some(hit) = find(&m)? {
            return Ok(Some(hit));
        }
        if fetched {
            return Ok(None);
        }
        find(&self.maps(&[d], true)?.0)
    }

    /// Every item of a cursor-paginated list method.
    fn list_all(&self, method: &str, params: &[(&str, &str)], key: &str) -> Result<Vec<Value>> {
        let mut items = Vec::new();
        let mut cursor = String::new();
        loop {
            let mut p = params.to_vec();
            p.push(("cursor", &cursor));
            let v = self.call(method, &p)?;
            items.extend(v[key].as_array().cloned().unwrap_or_default());
            cursor = next_cursor(&v);
            if cursor.is_empty() {
                return Ok(items);
            }
        }
    }

    fn fetch_dir(&self, m: &mut Maps, d: Dir) -> Result<()> {
        let s = |v: &Value| v.as_str().unwrap_or("").to_string();
        match d {
            Dir::Channels => {
                let list = self.list_all(
                    "conversations.list",
                    &[
                        ("types", "public_channel,private_channel"),
                        ("limit", "1000"),
                        ("exclude_archived", "true"),
                    ],
                    "channels",
                )?;
                m.channels = list
                    .iter()
                    .filter(|c| c["id"].is_string() && c["name"].is_string())
                    .map(|c| Chan {
                        id: s(&c["id"]),
                        name: s(&c["name"]),
                    })
                    .collect();
            }
            Dir::Users => {
                let list = self.list_all("users.list", &[("limit", "200")], "members")?;
                m.users = list
                    .iter()
                    .filter(|u| !u["deleted"].as_bool().unwrap_or(false) && u["id"].is_string())
                    .map(|u| Usr {
                        id: s(&u["id"]),
                        name: s(&u["name"]),
                        real: s(&u["profile"]["real_name"]),
                        display: s(&u["profile"]["display_name"]),
                    })
                    .collect();
            }
            Dir::Ims => {
                let list = self.list_all(
                    "conversations.list",
                    &[("types", "im"), ("limit", "1000")],
                    "channels",
                )?;
                m.ims = list
                    .iter()
                    .filter(|c| c["id"].is_string() && c["user"].is_string())
                    .map(|c| Im {
                        id: s(&c["id"]),
                        user: s(&c["user"]),
                    })
                    .collect();
            }
        }
        m.stamps[d as usize] = now_secs();
        Ok(())
    }

    fn load_maps(&self) -> Option<Maps> {
        let path = cache_path(self.cache_dir.as_ref()?, &self.workspace);
        let v: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
        Some(Maps::from_json(&v))
    }

    fn save_maps(&self, m: &Maps) -> Result<()> {
        let dir = self.cache_dir.as_ref().context("no cache dir")?;
        write_private(
            &cache_path(dir, &self.workspace),
            serde_json::to_string(&m.to_json())?.as_bytes(),
        )
    }

    /// `scli write sync` — force-refresh the cache now.
    fn sync(&self) -> Result<()> {
        let (m, _) = self.maps(&[Dir::Channels, Dir::Users], true)?;
        out!(
            "synced {}: {} channels, {} users",
            self.workspace,
            m.channels.len(),
            m.users.len()
        );
        Ok(())
    }

    /// `scli read ls <substr>` — substring search across cached channels AND users.
    fn ls(&self, query: &str) -> Result<()> {
        let (m, _) = self.maps(&[Dir::Channels, Dir::Users], false)?;
        let mut n = 0;
        for c in &m.channels {
            if contains_ci(&c.name, query) {
                if self.json {
                    emit_json(&serde_json::json!({"kind": "chan", "id": c.id, "name": c.name}))?;
                } else {
                    out!("chan\t{}\t{}", c.id, c.name);
                }
                n += 1;
            }
        }
        for u in &m.users {
            if contains_ci(&u.name, query)
                || contains_ci(&u.real, query)
                || contains_ci(&u.display, query)
            {
                if self.json {
                    emit_json(&serde_json::json!({"kind": "user", "id": u.id, "name": u.name}))?;
                } else {
                    out!("user\t{}\t{}", u.id, u.name);
                }
                n += 1;
            }
        }
        if n == 0 && !self.json {
            eprintln!("no match for '{query}'");
        }
        Ok(())
    }

    // --- resolution helpers ----------------------------------------------

    /// Accept a raw ID, a #name, or a @user (resolved to a DM channel). Only
    /// `open_dm` (the write tier) may call conversations.open; reads use an
    /// existing DM.
    fn resolve_channel(&self, s: &str, open_dm: bool) -> Result<String> {
        if let Some(name) = s.strip_prefix('@') {
            let uid = self.resolve_user(name)?;
            if !open_dm {
                return self.existing_dm(&uid, s);
            }
            let v = self.call("conversations.open", &[("users", &uid)])?;
            return v["channel"]["id"]
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| anyhow!("could not open DM with '{s}'"));
        }
        let name = s.strip_prefix('#').unwrap_or(s);
        if is_channel_id(name) {
            return Ok(name.to_string());
        }
        self.lookup(Dir::Channels, |m| m.find_channel(name))?
            .ok_or_else(|| anyhow!("channel '{s}' not found"))
    }

    /// The id of the existing DM with `uid`, without creating one.
    fn existing_dm(&self, uid: &str, label: &str) -> Result<String> {
        let label = label.strip_prefix('@').unwrap_or(label);
        self.lookup(Dir::Ims, |m| {
            Ok(m.ims.iter().find(|i| i.user == uid).map(|i| i.id.clone()))
        })?
        .ok_or_else(|| anyhow!("no DM with @{label} (read commands never open one)"))
    }

    fn resolve_user(&self, s: &str) -> Result<String> {
        let name = s.strip_prefix('@').unwrap_or(s);
        if is_user_id(name) {
            return Ok(name.to_string());
        }
        self.lookup(Dir::Users, |m| m.find_user(name))?
            .ok_or_else(|| anyhow!("user '{s}' not found"))
    }
}

// ---------------------------------------------------------------------------
// Local id<->name cache: ~/.cache/scli/<workspace>.json (respects XDG_CACHE_HOME).
// ---------------------------------------------------------------------------

/// How long a cached directory is trusted; a lookup miss always refetches.
const CACHE_TTL_SECS: u64 = 3600;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Dir {
    Channels = 0,
    Users = 1,
    Ims = 2,
}

const DIRS: [(Dir, &str); 3] = [
    (Dir::Channels, "channels"),
    (Dir::Users, "users"),
    (Dir::Ims, "ims"),
];

struct Im {
    id: String,
    user: String,
}

struct Chan {
    id: String,
    name: String,
}

struct Usr {
    id: String,
    name: String,
    real: String,
    display: String,
}

/// The cached directories, each with its own fetch time (0 = never fetched).
#[derive(Default)]
struct Maps {
    stamps: [u64; 3],
    channels: Vec<Chan>,
    users: Vec<Usr>,
    ims: Vec<Im>,
}

impl Maps {
    fn is_fresh(&self, d: Dir, now: u64) -> bool {
        let t = self.stamps[d as usize];
        t > 0 && now.saturating_sub(t) < CACHE_TTL_SECS
    }

    /// Case-insensitive name lookup; an exact-case hit wins when several match,
    /// otherwise several matches are an error listing the candidates.
    fn find_channel(&self, name: &str) -> Result<Option<String>> {
        let hits: Vec<&Chan> = self
            .channels
            .iter()
            .filter(|c| c.name.eq_ignore_ascii_case(name))
            .collect();
        let exact: Vec<&Chan> = hits.iter().copied().filter(|c| c.name == name).collect();
        let pick = match (hits.as_slice(), exact.as_slice()) {
            ([], _) => return Ok(None),
            ([one], _) | (_, [one]) => one,
            _ => bail!(
                "ambiguous channel '{name}': {}; pass the id",
                candidates(hits.iter().map(|c| (&c.id, &c.name)))
            ),
        };
        Ok(Some(pick.id.clone()))
    }

    /// Match the handle, display name or real name case-insensitively. A unique
    /// handle match wins; otherwise several distinct users are an error.
    fn find_user(&self, name: &str) -> Result<Option<String>> {
        let mut hits: Vec<&Usr> = Vec::new();
        for u in &self.users {
            let matched = u.name.eq_ignore_ascii_case(name)
                || u.display.eq_ignore_ascii_case(name)
                || u.real.eq_ignore_ascii_case(name);
            if matched && !hits.iter().any(|h| h.id == u.id) {
                hits.push(u);
            }
        }
        let handles: Vec<&Usr> = hits
            .iter()
            .copied()
            .filter(|u| u.name.eq_ignore_ascii_case(name))
            .collect();
        let pick = match (hits.as_slice(), handles.as_slice()) {
            ([], _) => return Ok(None),
            ([one], _) | (_, [one]) => one,
            _ => bail!(
                "ambiguous user '{name}': {}; pass the id",
                candidates(hits.iter().map(|u| (&u.id, &u.name)))
            ),
        };
        Ok(Some(pick.id.clone()))
    }

    fn to_json(&self) -> Value {
        let items = |d: Dir| -> Vec<Value> {
            match d {
                Dir::Channels => self
                    .channels
                    .iter()
                    .map(|c| serde_json::json!({ "id": c.id, "name": c.name }))
                    .collect(),
                Dir::Users => self
                    .users
                    .iter()
                    .map(|u| {
                        serde_json::json!({
                            "id": u.id, "name": u.name, "real": u.real, "display": u.display
                        })
                    })
                    .collect(),
                Dir::Ims => self
                    .ims
                    .iter()
                    .map(|i| serde_json::json!({ "id": i.id, "user": i.user }))
                    .collect(),
            }
        };
        let mut v = serde_json::json!({});
        for (d, key) in DIRS {
            v[key] = serde_json::json!({ "fetched": self.stamps[d as usize], "items": items(d) });
        }
        v
    }

    /// Reads the per-directory layout, and the older single-`fetched` one.
    fn from_json(v: &Value) -> Maps {
        let s = |x: &Value, k: &str| x[k].as_str().unwrap_or("").to_string();
        let mut m = Maps::default();
        for (d, key) in DIRS {
            let (stamp, items) = if v[key].is_array() {
                (v["fetched"].as_u64().unwrap_or(0), &v[key])
            } else {
                (v[key]["fetched"].as_u64().unwrap_or(0), &v[key]["items"])
            };
            let items = items.as_array().into_iter().flatten();
            m.stamps[d as usize] = stamp;
            match d {
                Dir::Channels => {
                    m.channels = items
                        .map(|c| Chan {
                            id: s(c, "id"),
                            name: s(c, "name"),
                        })
                        .collect()
                }
                Dir::Users => {
                    m.users = items
                        .map(|u| Usr {
                            id: s(u, "id"),
                            name: s(u, "name"),
                            real: s(u, "real"),
                            display: s(u, "display"),
                        })
                        .collect()
                }
                Dir::Ims => {
                    m.ims = items
                        .map(|i| Im {
                            id: s(i, "id"),
                            user: s(i, "user"),
                        })
                        .collect()
                }
            }
        }
        m
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// First 8 hex chars of sha256(input) — a short, stable, non-reversible key.
fn short_hash(input: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(input.as_bytes());
    h.finalize()
        .iter()
        .take(4)
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn cache_base() -> Result<PathBuf> {
    std::env::var("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|_| std::env::var("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .context("no HOME/XDG_CACHE_HOME")
}

fn cache_path(base: &std::path::Path, workspace: &str) -> PathBuf {
    base.join("scli").join(format!("{workspace}.json"))
}

/// `ID (name), ID (name)` for an ambiguity error.
fn candidates<'a>(it: impl Iterator<Item = (&'a String, &'a String)>) -> String {
    it.map(|(id, name)| format!("{id} ({name})"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Slack ids: one prefix letter followed by uppercase alphanumerics, 9+ chars total.
fn is_slack_id(s: &str, prefixes: &[char]) -> bool {
    let mut chars = s.chars();
    s.len() >= 9
        && chars.next().is_some_and(|c| prefixes.contains(&c))
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

fn is_channel_id(s: &str) -> bool {
    is_slack_id(s, &['C', 'G', 'D'])
}

/// `dm:@name` when the user is in the cache, else the raw id.
fn dm_label(user_id: &str, users: &[Usr]) -> String {
    match users.iter().find(|u| u.id == user_id) {
        Some(u) => format!("dm:@{}", u.name),
        None => format!("dm:{user_id}"),
    }
}

fn is_user_id(s: &str) -> bool {
    is_slack_id(s, &['U', 'W'])
}

fn emit_json(v: &Value) -> Result<()> {
    write_stdout(&serde_json::to_string(v)?);
    Ok(())
}

fn emit_json_all<'a>(it: impl Iterator<Item = &'a Value>) -> Result<()> {
    for v in it {
        emit_json(v)?;
    }
    Ok(())
}

fn next_cursor(v: &Value) -> String {
    v["response_metadata"]["next_cursor"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

const PAGE_MAX: u32 = 1000;

/// Page size for the next request: what is still missing, capped at Slack's max.
fn page_limit(have: usize, max: Option<u32>) -> u32 {
    match max {
        Some(m) => m.saturating_sub(have as u32).clamp(1, PAGE_MAX),
        None => PAGE_MAX,
    }
}

/// Append a page's messages to `acc`, skipping ts already seen and stopping at
/// `max`. Returns `false` when nothing more should be fetched.
fn merge_page(acc: &mut Vec<Value>, page: &Value, max: Option<u32>) -> bool {
    let Some(msgs) = page["messages"].as_array() else {
        return false;
    };
    if msgs.is_empty() {
        return false;
    }
    for m in msgs {
        if max.is_some_and(|m| acc.len() >= m as usize) {
            return false;
        }
        let ts = m["ts"].as_str().unwrap_or("");
        if !ts.is_empty() && acc.iter().any(|a| a["ts"].as_str() == Some(ts)) {
            continue;
        }
        acc.push(m.clone());
    }
    !max.is_some_and(|m| acc.len() >= m as usize)
}

/// Page through `search.messages` (1-based `page`, fixed page size) until
/// `limit` hits are collected or Slack runs out. Returns the hits and the total.
fn collect_search(
    limit: u32,
    mut fetch: impl FnMut(u32) -> Result<Value>,
) -> Result<(Vec<Value>, i64)> {
    let mut acc: Vec<Value> = Vec::new();
    let mut total = 0;
    let mut page = 1;
    loop {
        let v = fetch(page)?;
        total = v["messages"]["total"].as_i64().unwrap_or(total);
        let hits = v["messages"]["matches"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let empty = hits.is_empty();
        acc.extend(hits);
        let pages = v["messages"]["paging"]["pages"].as_u64().unwrap_or(1);
        if empty || acc.len() >= limit as usize || u64::from(page) >= pages {
            break;
        }
        page += 1;
    }
    acc.truncate(limit as usize);
    Ok((acc, total))
}

/// Stderr note when more matches exist than were shown; suggests `-l` only
/// while it can still raise the count.
fn search_hint(shown: usize, total: i64, limit: u32) -> Option<String> {
    if total <= shown as i64 {
        return None;
    }
    let advice = if limit < SEARCH_LIMIT_MAX && (shown as u32) >= limit {
        "raise -l, or narrow the query"
    } else {
        "narrow the query"
    };
    Some(format!("showing {shown} of {total} matches ({advice})"))
}

/// The message in a response whose ts is exactly `ts`.
fn message_with_ts(v: &Value, ts: &str) -> Option<Value> {
    find_ts(v["messages"].as_array()?, ts)
}

fn find_ts(msgs: &[Value], ts: &str) -> Option<Value> {
    msgs.iter().find(|m| m["ts"].as_str() == Some(ts)).cloned()
}

/// Messages oldest-first: history is newest-first, replies oldest-first.
fn chronological(msgs: &[Value]) -> Vec<Value> {
    let mut msgs = msgs.to_vec();
    msgs.sort_by_key(|m| ts_key(m["ts"].as_str().unwrap_or("")));
    msgs
}

fn ts_key(ts: &str) -> (u64, u64) {
    let (secs, frac) = ts.split_once('.').unwrap_or((ts, ""));
    (secs.parse().unwrap_or(0), frac.parse().unwrap_or(0))
}

/// `TS<TAB>USER<TAB>TEXT` — the `read messages`/`thread`/`dm` record.
fn message_line(m: &Value) -> String {
    let ts = m["ts"].as_str().unwrap_or("");
    let user = m["user"].as_str().or(m["bot_id"].as_str()).unwrap_or("?");
    format!("{ts}\t{user}\t{}", message_text(m))
}

/// One-line rendering of a message body: `text` (falling back to blocks, or
/// appending them when they differ) plus thread/reaction/file/attachment tags.
fn message_text(m: &Value) -> String {
    let mut text = flatten(m["text"].as_str().unwrap_or(""));
    let blocks = blocks_text(m);
    if text.is_empty() {
        text = blocks;
    } else if !blocks.is_empty() && blocks != text {
        text.push_str(&format!(" [blocks: {blocks}]"));
    }
    if let Some(r) = m["reply_count"].as_i64() {
        text.push_str(&format!(" [thread:{r}]"));
    }
    let reacts = reactions_str(m);
    if !reacts.is_empty() {
        text.push_str(&format!(" [{reacts}]"));
    }
    if let Some(files) = m["files"].as_array() {
        text.push_str(&format!(" [files:{}]", files.len()));
    }
    for a in m["attachments"].as_array().into_iter().flatten() {
        let att = attachment_text(a).replace('\t', " ");
        if !att.is_empty() {
            text.push_str(&format!(" [att: {att}]"));
        }
    }
    text.trim_start().to_string()
}

fn reactions_str(m: &Value) -> String {
    m["reactions"]
        .as_array()
        .map(|rs| {
            rs.iter()
                .map(|r| {
                    format!(
                        "{}:{}",
                        r["name"].as_str().unwrap_or("?"),
                        r["count"].as_i64().unwrap_or(0)
                    )
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default()
}

/// Compact one-line rendering of a link/rich attachment:
/// pretext | title<TAB>link | text | field: value ...
fn attachment_text(a: &Value) -> String {
    let title = flatten(a["title"].as_str().unwrap_or(""));
    let link = flatten(
        a["title_link"]
            .as_str()
            .or(a["from_url"].as_str())
            .unwrap_or(""),
    );
    let pretext = flatten(a["pretext"].as_str().unwrap_or(""));
    let text = flatten(a["text"].as_str().unwrap_or(""));
    let mut parts: Vec<String> = Vec::new();
    if !pretext.is_empty() {
        parts.push(pretext);
    }
    if !title.is_empty() || !link.is_empty() {
        parts.push(format!("{title}\t{link}").trim().to_string());
    }
    if !text.is_empty() {
        parts.push(text);
    }
    for f in a["fields"].as_array().into_iter().flatten() {
        let t = flatten(f["title"].as_str().unwrap_or(""));
        let val = flatten(f["value"].as_str().unwrap_or(""));
        parts.push(format!("{t}: {val}").trim().to_string());
    }
    let blocks = blocks_text(a);
    if !blocks.is_empty() && !parts.contains(&blocks) {
        parts.push(blocks);
    }
    if parts.is_empty() {
        let fallback = flatten(a["fallback"].as_str().unwrap_or(""));
        if !fallback.is_empty() {
            parts.push(fallback);
        }
    }
    parts.join(" | ")
}

enum Markup {
    Keep,
    Broadcast,
    Text,
}

/// What a `<…>` sequence (without the brackets) means to Slack.
fn classify_markup(inner: &str) -> Markup {
    let target = inner.split('|').next().unwrap_or("");
    if target.is_empty() || target.chars().any(char::is_whitespace) {
        return Markup::Text;
    }
    if let Some(cmd) = target.strip_prefix('!') {
        return match cmd {
            "here" | "channel" | "everyone" => Markup::Broadcast,
            c if c.starts_with("subteam^") => Markup::Broadcast,
            c if c.starts_with("date^") => Markup::Keep,
            _ => Markup::Text,
        };
    }
    let live = target.strip_prefix('@').is_some_and(is_user_id)
        || target.strip_prefix('#').is_some_and(is_channel_id)
        || ["https://", "http://", "mailto:"]
            .iter()
            .any(|p| target.starts_with(p) && target.len() > p.len());
    if live {
        Markup::Keep
    } else {
        Markup::Text
    }
}

/// Escape `&`, `<` and `>` for Slack's `text`, keeping existing entities and
/// well-formed mentions/links. Broadcast mentions are escaped (shown literally)
/// unless `allow_broadcast`; those are returned so the caller can say so.
fn escape_mrkdwn(text: &str, allow_broadcast: bool) -> (String, Vec<String>) {
    let mut out = String::with_capacity(text.len());
    let mut neutralized = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find(['<', '>', '&']) {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        if tail.starts_with('&') {
            let ent = ["&amp;", "&lt;", "&gt;"]
                .into_iter()
                .find(|e| tail.starts_with(e));
            out.push_str(ent.unwrap_or("&amp;"));
            rest = &tail[ent.map_or(1, str::len)..];
            continue;
        }
        if let Some(after) = tail.strip_prefix('>') {
            out.push_str("&gt;");
            rest = after;
            continue;
        }
        if let Some(end) = tail.find('>') {
            let inner = &tail[1..end];
            if !inner.contains(['<', '\n']) {
                let keep = match classify_markup(inner) {
                    Markup::Keep => true,
                    Markup::Broadcast if allow_broadcast => true,
                    Markup::Broadcast => {
                        neutralized.push(tail[..=end].to_string());
                        false
                    }
                    Markup::Text => false,
                };
                if keep {
                    out.push_str(&tail[..=end]);
                    rest = &tail[end + 1..];
                    continue;
                }
            }
        }
        out.push_str("&lt;");
        rest = &tail[1..];
    }
    out.push_str(rest);
    (out, neutralized)
}

/// One-line form of a text field: TAB, CR and LF become spaces so a field never
/// splits a TAB-separated record.
fn flatten(s: &str) -> String {
    s.replace(['\t', '\r', '\n'], " ")
}

/// Flatten Block Kit `blocks` to one line; parts joined with " | ".
/// Interactive blocks are skipped (`actions` becomes `[actions:N]`).
fn blocks_text(m: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut push = |s: String| {
        let s = flatten(&s).trim().to_string();
        if !s.is_empty() {
            parts.push(s);
        }
    };
    for b in m["blocks"].as_array().into_iter().flatten() {
        match b["type"].as_str().unwrap_or("") {
            "section" => {
                push(b["text"]["text"].as_str().unwrap_or("").to_string());
                for f in b["fields"].as_array().into_iter().flatten() {
                    push(f["text"].as_str().unwrap_or("").to_string());
                }
            }
            "header" => push(b["text"]["text"].as_str().unwrap_or("").to_string()),
            "context" => {
                for e in b["elements"].as_array().into_iter().flatten() {
                    let s = if e["type"].as_str() == Some("image") {
                        e["alt_text"].as_str()
                    } else {
                        e["text"].as_str()
                    };
                    push(s.unwrap_or("").to_string());
                }
            }
            "rich_text" => {
                let mut out = String::new();
                rich_text_walk(&b["elements"], &mut out);
                push(out);
            }
            "image" => push(
                b["alt_text"]
                    .as_str()
                    .or(b["title"]["text"].as_str())
                    .unwrap_or("")
                    .to_string(),
            ),
            "actions" => {
                let n = b["elements"].as_array().map(|a| a.len()).unwrap_or(0);
                push(format!("[actions:{n}]"));
            }
            _ => {}
        }
    }
    parts.join(" | ")
}

fn rich_text_walk(elements: &Value, out: &mut String) {
    for e in elements.as_array().into_iter().flatten() {
        match e["type"].as_str().unwrap_or("") {
            "text" => out.push_str(e["text"].as_str().unwrap_or("")),
            "link" => out.push_str(e["text"].as_str().or(e["url"].as_str()).unwrap_or("")),
            "user" => out.push_str(&format!("<@{}>", e["user_id"].as_str().unwrap_or(""))),
            "channel" => out.push_str(&format!("<#{}>", e["channel_id"].as_str().unwrap_or(""))),
            "emoji" => out.push_str(&format!(":{}:", e["name"].as_str().unwrap_or(""))),
            "rich_text_section"
            | "rich_text_list"
            | "rich_text_quote"
            | "rich_text_preformatted" => {
                if !out.is_empty() && !out.ends_with(' ') {
                    out.push(' ');
                }
                rich_text_walk(&e["elements"], out);
            }
            _ => {}
        }
    }
}

/// HTTP 429 or `ratelimited`; `main` maps it to exit code 3.
#[derive(Debug)]
struct RateLimited(String);

impl std::fmt::Display for RateLimited {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RateLimited {}

const EXIT_RATE_LIMITED: i32 = 3;

fn exit_code(e: &anyhow::Error) -> i32 {
    if e.chain().any(|c| c.downcast_ref::<RateLimited>().is_some()) {
        EXIT_RATE_LIMITED
    } else {
        1
    }
}

/// HTTP 429 as `RateLimited`, carrying Slack's Retry-After. Rate limits are the
/// caller's problem by design, so nothing here sleeps or retries.
fn rate_limited(what: &str, r: &ureq::Response) -> anyhow::Error {
    let wait = r
        .header("retry-after")
        .map(|s| format!("{s}s"))
        .unwrap_or_else(|| "a bit".into());
    RateLimited(format!(
        "{what}: rate limited (HTTP 429) — retry after {wait}"
    ))
    .into()
}

fn is_timeout(e: &ureq::Error) -> bool {
    let mut src = std::error::Error::source(e);
    while let Some(s) = src {
        if let Some(io) = s.downcast_ref::<std::io::Error>() {
            if matches!(
                io.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ) {
                return true;
            }
        }
        src = s.source();
    }
    false
}

/// Parse a Slack Web API response: enforce `ok: true`.
fn read(
    resp: Result<ureq::Response, ureq::Error>,
    method: &str,
    timeout: std::time::Duration,
) -> Result<Value> {
    let body = match resp {
        Ok(r) => r,
        Err(ureq::Error::Status(429, r)) => return Err(rate_limited(method, &r)),
        Err(ureq::Error::Status(code, r)) => {
            let txt = r.into_string().unwrap_or_default();
            bail!("{method}: HTTP {code}: {txt}");
        }
        Err(e) if is_timeout(&e) => bail!(
            "{method}: timed out after {}s (the request may or may not have taken effect)",
            timeout.as_secs_f32()
        ),
        Err(e) => return Err(e).with_context(|| format!("{method} request failed")),
    };
    let v: Value = body
        .into_json()
        .with_context(|| format!("{method}: invalid JSON"))?;
    if !v["ok"].as_bool().unwrap_or(false) {
        let err = v["error"].as_str().unwrap_or("unknown_error");
        if err == "ratelimited" {
            return Err(RateLimited(format!(
                "{method}: rate limited — wait ~60s before retrying"
            ))
            .into());
        }
        bail!("{method}: {err}");
    }
    Ok(v)
}

// ---------------------------------------------------------------------------
// Config: ~/.config/scli/config.json  {"default": name, "servers": {name: {token}}}
// ---------------------------------------------------------------------------

fn config_path() -> Result<PathBuf> {
    let base = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|_| std::env::var("HOME").map(|h| PathBuf::from(h).join(".config")))
        .context("no HOME/XDG_CONFIG_HOME")?;
    Ok(base.join("scli").join("config.json"))
}

fn load_config() -> Result<Value> {
    let path = config_path()?;
    match std::fs::read_to_string(&path) {
        Ok(s) => serde_json::from_str(&s).context("parsing config.json"),
        Err(_) => Ok(serde_json::json!({ "servers": {} })),
    }
}

fn save_config(v: &Value) -> Result<()> {
    write_private(&config_path()?, serde_json::to_string_pretty(v)?.as_bytes())
}

/// Atomically replace `path` with `bytes`, readable by the owner only: the
/// directory is created 0700, the data goes to a 0600 temp file that is then
/// renamed over `path`.
fn write_private(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent dir", path.display()))?;
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        builder.mode(0o700);
        opts.mode(0o600);
    }
    builder
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = dir.join(format!(".{file_name}.tmp-{}", std::process::id()));
    std::fs::remove_file(&tmp).ok();
    let result = write_and_rename(&opts, &tmp, path, bytes);
    if result.is_err() {
        std::fs::remove_file(&tmp).ok();
    }
    result
}

fn write_and_rename(
    opts: &std::fs::OpenOptions,
    tmp: &std::path::Path,
    path: &std::path::Path,
    bytes: &[u8],
) -> Result<()> {
    use std::io::Write as _;
    let mut f = opts
        .open(tmp)
        .with_context(|| format!("creating {}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("setting mode 0600 on {}", tmp.display()))?;
    }
    f.write_all(bytes)
        .and_then(|_| f.sync_all())
        .with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(tmp, path).with_context(|| format!("replacing {}", path.display()))
}

fn auth(name: &str, token: &str, cookie: Option<&str>) -> Result<()> {
    if token.starts_with("xoxc-") && cookie.is_none() {
        bail!("xoxc- session token needs --cookie xoxd-… or SLACK_COOKIE (copy the `d` cookie from the Slack web client)");
    }
    let mut cfg = load_config()?;
    if !cfg["servers"].is_object() {
        cfg["servers"] = serde_json::json!({});
    }
    let mut entry = serde_json::json!({ "token": token });
    if let Some(c) = cookie {
        entry["cookie"] = Value::String(c.to_string());
    }
    cfg["servers"][name] = entry;
    if !cfg["default"].is_string() {
        cfg["default"] = Value::String(name.to_string());
    }
    save_config(&cfg)?;
    out!("saved workspace '{name}'");
    Ok(())
}

fn workspaces(json: bool) -> Result<()> {
    let cfg = load_config()?;
    let default = cfg["default"].as_str().unwrap_or("");
    match cfg["servers"].as_object() {
        Some(s) if !s.is_empty() => {
            for name in s.keys() {
                if json {
                    emit_json(&serde_json::json!({"name": name, "default": name == default}))?;
                } else {
                    let mark = if name == default { " (default)" } else { "" };
                    out!("{name}{mark}");
                }
            }
        }
        _ if json => {}
        _ => eprintln!("no workspaces"),
    }
    Ok(())
}

fn set_default(name: &str) -> Result<()> {
    let mut cfg = load_config()?;
    if cfg["servers"].get(name).is_none() {
        bail!("unknown workspace '{name}'");
    }
    cfg["default"] = Value::String(name.to_string());
    save_config(&cfg)?;
    out!("default = {name}");
    Ok(())
}

// ---------------------------------------------------------------------------
// Self-update: `scli write update` + a once-a-day "newer version available" notice.
// Releases live at github.com/dorskFR/scli with assets `scli-{os}-{arch}` and a
// `SHA256SUMS` file (see .github/workflows/release.yml).
// ---------------------------------------------------------------------------

const RELEASES_API: &str = "https://api.github.com/repos/dorskFR/scli/releases?per_page=20";
const UA: &str = concat!("scli/", env!("CARGO_PKG_VERSION"));

/// The release-asset name for the host platform, e.g. `scli-linux-amd64`.
fn asset_name() -> Result<String> {
    let os = match std::env::consts::OS {
        "linux" => "linux",
        "macos" => "darwin",
        other => bail!("unsupported OS '{other}' (linux/macos only)"),
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => bail!("unsupported arch '{other}' (x86_64/aarch64 only)"),
    };
    // macOS Intel is not published; only Apple Silicon (arm64) darwin builds exist.
    if os == "darwin" && arch == "amd64" {
        bail!("no macOS Intel (darwin-amd64) build is published; use Apple Silicon");
    }
    Ok(format!("scli-{os}-{arch}"))
}

/// Parse a `vX.Y.Z` (or `X.Y.Z`) tag into a comparable tuple; `None` for tags
/// that don't start with a numeric major (e.g. the rolling `latest`). Missing
/// minor/patch default to 0; pre-release/build suffixes are ignored.
fn parse_ver(s: &str) -> Option<(u64, u64, u64)> {
    let s = s.trim().trim_start_matches('v');
    let mut it = s.split(['.', '-', '+']);
    let major = it.next()?.parse::<u64>().ok()?;
    let mut rest = it.map(|p| p.parse::<u64>().unwrap_or(0));
    Some((major, rest.next().unwrap_or(0), rest.next().unwrap_or(0)))
}

/// Lowercase checksum for `asset` from a `sha256sum`-style listing (two-space,
/// single-space or `*binary` separators).
fn find_sum(sums: &str, asset: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let (sum, file) = l.split_once("  ").or_else(|| l.split_once(' '))?;
        (file.trim().trim_start_matches('*') == asset).then(|| sum.trim().to_lowercase())
    })
}

/// Pick the release with the highest semver tag from a `/releases` listing,
/// skipping non-semver tags such as the rolling `latest`.
fn newest_semver_release(releases: &Value) -> Option<&Value> {
    releases
        .as_array()?
        .iter()
        .filter_map(|r| parse_ver(r["tag_name"].as_str()?).map(|v| (v, r)))
        .max_by_key(|(v, _)| *v)
        .map(|(_, r)| r)
}

/// Fetch the newest semver release JSON from GitHub (short timeout, sends a
/// User-Agent). `/releases/latest` is unusable: the rolling `latest` release
/// shadows it.
fn fetch_latest(timeout: std::time::Duration) -> Result<Value> {
    let resp = ureq::get(RELEASES_API)
        .set("User-Agent", UA)
        .set("Accept", "application/vnd.github+json")
        .timeout(timeout)
        .call();
    let releases: Value = match resp {
        Ok(r) => r.into_json().context("parsing releases JSON")?,
        Err(ureq::Error::Status(code, r)) => {
            let txt = r.into_string().unwrap_or_default();
            bail!("GitHub API HTTP {code}: {txt}")
        }
        Err(e) => return Err(e).context("querying GitHub releases"),
    };
    newest_semver_release(&releases)
        .cloned()
        .ok_or_else(|| anyhow!("no semver release found"))
}

fn self_update(check_only: bool) -> Result<()> {
    let current = env!("CARGO_PKG_VERSION");
    let want = asset_name()?;
    let rel = fetch_latest(std::time::Duration::from_secs(10))?;
    let tag = rel["tag_name"]
        .as_str()
        .ok_or_else(|| anyhow!("release has no tag_name"))?;

    if parse_ver(tag) <= parse_ver(current) {
        out!("scli is up to date (v{current})");
        return Ok(());
    }

    if check_only {
        out!("{tag} available (you have v{current}) — run 'scli write update'");
        return Ok(());
    }

    eprintln!("updating scli v{current} -> {tag} ({want})");

    // Locate the asset and the checksums file in the release.
    let assets = rel["assets"].as_array().cloned().unwrap_or_default();
    let url_of = |name: &str| -> Option<String> {
        assets
            .iter()
            .find(|a| a["name"].as_str() == Some(name))
            .and_then(|a| a["browser_download_url"].as_str())
            .map(str::to_string)
    };
    let bin_url = url_of(&want).ok_or_else(|| anyhow!("release {tag} has no asset '{want}'"))?;
    let sums_url =
        url_of("SHA256SUMS").ok_or_else(|| anyhow!("release {tag} has no SHA256SUMS file"))?;

    // Download the new binary and verify its checksum before touching anything.
    let bytes = download(&bin_url)?;
    let sums = String::from_utf8(download(&sums_url)?).context("SHA256SUMS not UTF-8")?;
    let want_sum =
        find_sum(&sums, &want).ok_or_else(|| anyhow!("no checksum for '{want}' in SHA256SUMS"))?;
    let got_sum = {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(&bytes);
        h.finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    if got_sum != want_sum {
        bail!("checksum mismatch for {want}: expected {want_sum}, got {got_sum} (aborting)");
    }

    // Atomically swap the running binary: write a sibling temp file, then rename.
    let exe = std::env::current_exe().context("locating current executable")?;
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    let dir = exe
        .parent()
        .ok_or_else(|| anyhow!("executable has no parent dir"))?;
    let tmp = dir.join(format!(".scli-update-{}", std::process::id()));
    std::fs::write(&tmp, &bytes).with_context(|| {
        format!(
            "writing {} (need write access to {})",
            tmp.display(),
            dir.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))
            .context("setting executable bit")?;
    }
    if let Err(e) = std::fs::rename(&tmp, &exe) {
        std::fs::remove_file(&tmp).ok();
        return Err(e).with_context(|| {
            format!(
                "replacing {} (different filesystem? install manually)",
                exe.display()
            )
        });
    }
    out!("updated to {tag}");
    Ok(())
}

/// Download a URL to bytes (follows redirects, sends a User-Agent).
fn download(url: &str) -> Result<Vec<u8>> {
    let resp = ureq::get(url)
        .set("User-Agent", UA)
        .timeout(std::time::Duration::from_secs(60))
        .call()
        .with_context(|| format!("downloading {url}"))?;
    let mut buf = Vec::new();
    resp.into_reader()
        .read_to_end(&mut buf)
        .context("reading download body")?;
    Ok(buf)
}

/// Best-effort, non-blocking-feeling notice: at most once/24h, ask GitHub for the
/// latest tag, cache it, and print to stderr if it's newer. Never errors out.
fn update_notice() {
    if std::env::var("SCLI_NO_UPDATE_CHECK")
        .map(|v| v == "1")
        .unwrap_or(false)
    {
        return;
    }
    let current = env!("CARGO_PKG_VERSION");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let cache = update_cache_path();

    // Read cache; if checked within the last day, just use the cached tag.
    let cached: Value = cache
        .as_ref()
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null);
    let last = cached["checked"].as_u64().unwrap_or(0);

    let latest = if now.saturating_sub(last) < 86_400 {
        cached["latest"].as_str().map(str::to_string)
    } else {
        let tag = fetch_latest(UPDATE_NOTICE_TIMEOUT)
            .ok()
            .and_then(|r| r["tag_name"].as_str().map(str::to_string));
        let entry = update_cache_entry(&cached, now, tag);
        if let Ok(p) = &cache {
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent).ok();
            }
            std::fs::write(p, entry.to_string()).ok();
        }
        entry["latest"].as_str().map(str::to_string)
    };

    if let Some(t) = latest {
        if parse_ver(&t) > parse_ver(current) {
            let dim = anstyle::Style::new().dimmed();
            anstream::eprintln!(
                "{dim}scli: {t} available (you have v{current}) — run 'scli write update'{dim:#}"
            );
        }
    }
}

const UPDATE_NOTICE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// The cache record after a check at `now`: a failed check (`fetched` = None)
/// still counts as a check and keeps the previously known latest tag.
fn update_cache_entry(cached: &Value, now: u64, fetched: Option<String>) -> Value {
    let latest = fetched.or_else(|| cached["latest"].as_str().map(str::to_string));
    serde_json::json!({ "checked": now, "latest": latest })
}

fn update_cache_path() -> Result<PathBuf> {
    Ok(config_path()?.parent().unwrap().join("update-check.json"))
}

fn files_payload(ids: &[String]) -> Value {
    Value::Array(
        ids.iter()
            .map(|id| serde_json::json!({ "id": id }))
            .collect(),
    )
}

/// Message ts of a completeUploadExternal response, taken from the first share
/// of the first file (Slack posts one message for the whole batch).
fn shared_ts(v: &Value) -> Option<String> {
    let shares = &v["files"].as_array()?.first()?["shares"];
    ["public", "private"]
        .iter()
        .filter_map(|k| shares[k].as_object())
        .flat_map(|chans| chans.values())
        .filter_map(|posts| posts.as_array())
        .flat_map(|posts| posts.iter())
        .find_map(|p| p["ts"].as_str().map(str::to_string))
}

/// Lowercased `(scheme, host)` of an http(s) URL; `None` for anything else,
/// including URLs with userinfo or unusual host characters.
fn url_origin(url: &str) -> Option<(&'static str, String)> {
    let (scheme, rest) = ["https", "http"]
        .into_iter()
        .find_map(|sch| Some((sch, url.strip_prefix(sch)?.strip_prefix("://")?)))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return None;
    }
    let host = match authority.rsplit_once(':') {
        Some((h, port)) if port.chars().all(|c| c.is_ascii_digit()) => h,
        _ => authority,
    }
    .to_ascii_lowercase();
    let valid = !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
    valid.then_some((scheme, host))
}

/// True for `https://` URLs on `slack.com`, `slack-files.com` or their subdomains.
fn is_slack_file_host(url: &str) -> bool {
    match url_origin(url) {
        Some(("https", host)) => ["slack.com", "slack-files.com"]
            .iter()
            .any(|d| host == *d || host.ends_with(&format!(".{d}"))),
        _ => false,
    }
}

/// The `SCLI_API_URL` override, when set: its host already receives the token.
fn api_override() -> Option<String> {
    std::env::var("SCLI_API_URL").ok().filter(|s| !s.is_empty())
}

/// Whether a file URL may receive the credentials: a Slack file host, or the
/// same scheme and host as the configured API base override.
fn file_auth_allowed(url: &str, api_base: Option<&str>) -> bool {
    is_slack_file_host(url)
        || api_base
            .and_then(url_origin)
            .is_some_and(|base| url_origin(url) == Some(base))
}

/// The URL to download a Slack file from, or why it is skipped: external and
/// remote files point at third-party hosts that must never see the credentials.
fn download_url<'a>(
    f: &'a Value,
    api_base: Option<&str>,
) -> std::result::Result<&'a str, &'static str> {
    if f["is_external"].as_bool().unwrap_or(false) || f["mode"].as_str() == Some("external") {
        return Err("external file");
    }
    let url = f["url_private_download"]
        .as_str()
        .or(f["url_private"].as_str())
        .unwrap_or("");
    if url.is_empty() {
        return Err("no download url");
    }
    if !file_auth_allowed(url, api_base) {
        return Err("not a Slack file url");
    }
    Ok(url)
}

/// GET `url`, sending `auth` (token, optional `d` cookie) on the first request
/// only; ureq drops both headers on any redirect.
fn fetch_file(
    agent: &ureq::Agent,
    url: &str,
    auth: Option<(&str, Option<&str>)>,
) -> Result<Vec<u8>> {
    let mut req = agent.get(url);
    if let Some((token, cookie)) = auth {
        req = req.set("Authorization", &format!("Bearer {token}"));
        if let Some(c) = cookie {
            req = req.set("Cookie", &format!("d={c}"));
        }
    }
    let resp = req
        .call()
        .map_err(|e| transfer_error(&format!("GET {url}"), e))?;
    let mut buf = Vec::new();
    resp.into_reader()
        .read_to_end(&mut buf)
        .context("reading file body")?;
    Ok(buf)
}

/// A file transfer error; HTTP 429 becomes `RateLimited` (exit 3).
fn transfer_error(what: &str, e: ureq::Error) -> anyhow::Error {
    match e {
        ureq::Error::Status(429, r) => rate_limited(what, &r),
        e if is_timeout(&e) => anyhow!("{what}: timed out (stalled transfer)"),
        e => anyhow::Error::new(e).context(what.to_string()),
    }
}

/// `stem-ID.ext` (or `stem-ID-N.ext` for n > 0), the fallback when `name` is taken.
fn suffixed_name(name: &str, id: &str, n: u32) -> String {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, Some(e)),
        _ => (name, None),
    };
    let mut out = match (id.is_empty(), n) {
        (true, n) => format!("{stem}-{}", n + 1),
        (false, 0) => format!("{stem}-{id}"),
        (false, n) => format!("{stem}-{id}-{n}"),
    };
    if let Some(e) = ext {
        out.push('.');
        out.push_str(e);
    }
    out
}

/// Write `bytes` to a file in `dir` that did not exist before, never replacing
/// one: `name`, then `stem-ID.ext`, then `stem-ID-N.ext`.
fn write_new_file(dir: &std::path::Path, name: &str, id: &str, bytes: &[u8]) -> Result<PathBuf> {
    use std::io::Write as _;
    for n in 0..1000 {
        let path = if n == 0 {
            dir.join(name)
        } else {
            dir.join(suffixed_name(name, id, n - 1))
        };
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut f) => {
                f.write_all(bytes)
                    .with_context(|| format!("writing {}", path.display()))?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("creating {}", path.display())),
        }
    }
    bail!("no free file name for '{name}' in {}", dir.display())
}

/// Basename of a Slack-supplied filename, so a payload cannot escape the
/// download dir; falls back to the file id, then "file".
fn safe_file_name(name: &str, id: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("").trim();
    if base.is_empty() || base == "." || base == ".." {
        return if id.is_empty() {
            "file".into()
        } else {
            id.into()
        };
    }
    base.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn api_base_defaults_to_slack_and_honours_override() {
        assert_eq!(api_base(None), "https://slack.com/api");
        assert_eq!(api_base(Some(String::new())), "https://slack.com/api");
        assert_eq!(
            api_base(Some("http://127.0.0.1:18432/api/".into())),
            "http://127.0.0.1:18432/api"
        );
    }

    #[test]
    fn slack_id_predicates() {
        for id in ["U0123ABCD", "W0123ABCD", "U01234567890"] {
            assert!(is_user_id(id), "{id}");
            assert!(!is_channel_id(id), "{id}");
        }
        for id in ["C01ABCDEF", "G01ABCDEF", "D01ABCDEF"] {
            assert!(is_channel_id(id), "{id}");
            assert!(!is_user_id(id), "{id}");
        }
        for s in [
            "Wendy",
            "Ulrich",
            "Will",
            "U0123abcd",
            "U0123ABC",
            "",
            "U",
            "Umbrella-01",
        ] {
            assert!(!is_user_id(s), "{s}");
        }
        for s in [
            "Dev",
            "General",
            "C01abcdef",
            "C01ABCDE",
            "c01ABCDEF",
            "Design_team",
        ] {
            assert!(!is_channel_id(s), "{s}");
        }
    }

    #[test]
    fn name_matching_is_case_insensitive_and_prefers_exact_case() {
        let u = |id: &str, name: &str, real: &str, display: &str| Usr {
            id: id.into(),
            name: name.into(),
            real: real.into(),
            display: display.into(),
        };
        let m = Maps {
            stamps: [0; 3],
            ims: vec![],
            channels: vec![
                Chan {
                    id: "C01ABCDEF".into(),
                    name: "Dev".into(),
                },
                Chan {
                    id: "C02ABCDEF".into(),
                    name: "dev".into(),
                },
            ],
            users: vec![
                u("U01ABCDEF", "alice", "Alice Smith", "Alice"),
                u("U02ABCDEF", "wendy", "Wendy Wu", ""),
            ],
        };
        let ch = |n: &str| m.find_channel(n).unwrap();
        let us = |n: &str| m.find_user(n).unwrap();
        assert_eq!(ch("dev").as_deref(), Some("C02ABCDEF"));
        assert_eq!(ch("Dev").as_deref(), Some("C01ABCDEF"));
        assert_eq!(ch("general"), None);
        assert_eq!(us("Alice").as_deref(), Some("U01ABCDEF"));
        assert_eq!(us("ALICE").as_deref(), Some("U01ABCDEF"));
        assert_eq!(us("alice smith").as_deref(), Some("U01ABCDEF"));
        assert_eq!(us("Wendy").as_deref(), Some("U02ABCDEF"));
        assert_eq!(us("bob"), None);
        let err = m.find_channel("DEV").unwrap_err().to_string();
        assert!(err.contains("C01ABCDEF (Dev)") && err.contains("C02ABCDEF (dev)"));
    }

    #[test]
    fn ambiguous_user_names_are_an_error_unless_a_handle_is_unique() {
        let u = |id: &str, name: &str, real: &str, display: &str| Usr {
            id: id.into(),
            name: name.into(),
            real: real.into(),
            display: display.into(),
        };
        let m = Maps {
            stamps: [0; 3],
            ims: vec![],
            channels: vec![],
            users: vec![
                u("U01ABCDEF", "alex.k", "Alex Kim", "Alex"),
                u("U02ABCDEF", "alex.m", "Alex Moe", "alex"),
                u("U03ABCDEF", "sam", "Sam Lee", "jo"),
                u("U04ABCDEF", "jo", "Jo Park", ""),
                u("U04ABCDEF", "jo", "Jo Park", ""),
            ],
        };
        let err = m.find_user("alex").unwrap_err().to_string();
        assert_eq!(
            err,
            "ambiguous user 'alex': U01ABCDEF (alex.k), U02ABCDEF (alex.m); pass the id"
        );
        assert!(m.find_user("Alex").is_err());
        assert_eq!(m.find_user("jo").unwrap().as_deref(), Some("U04ABCDEF"));
        assert_eq!(m.find_user("alex.m").unwrap().as_deref(), Some("U02ABCDEF"));
        assert_eq!(
            m.find_user("Alex Kim").unwrap().as_deref(),
            Some("U01ABCDEF")
        );
    }

    #[test]
    fn file_auth_only_for_slack_https_hosts() {
        for ok in [
            "https://files.slack.com/files-pri/T1-F1/download/a.png",
            "https://slack.com/x",
            "https://FILES.Slack.com:443/x",
            "https://x.slack-files.com/y",
            "https://files.slack.com?x=1",
        ] {
            assert!(is_slack_file_host(ok), "{ok}");
        }
        for bad in [
            "http://files.slack.com/x",
            "https://files.slack.com.evil.example/x",
            "https://evilslack.com/x",
            "https://drive.google.com/file/d/1",
            "https://files.slack.com@evil.example/x",
            "https://evil.example/?u=https://files.slack.com",
            "https://evil.example\\.slack.com/x",
            "files.slack.com/x",
            "",
        ] {
            assert!(!is_slack_file_host(bad), "{bad}");
        }
    }

    fn download_url_default(f: &Value) -> std::result::Result<&str, &'static str> {
        download_url(f, None)
    }

    #[test]
    fn file_auth_extends_to_the_api_base_host() {
        let https = Some("https://slack.example.test/api");
        assert!(file_auth_allowed(
            "https://slack.example.test/files/a.png",
            https
        ));
        assert!(file_auth_allowed(
            "https://SLACK.example.test:8443/f",
            https
        ));
        assert!(file_auth_allowed("https://files.slack.com/x", https));
        assert!(!file_auth_allowed("http://slack.example.test/f", https));
        assert!(!file_auth_allowed("https://other.example.test/f", https));
        assert!(!file_auth_allowed("https://example.test/f", https));
        assert!(!file_auth_allowed(
            "https://slack.example.test@evil.test/f",
            https
        ));

        let http = Some("http://127.0.0.1:18432/api");
        assert!(file_auth_allowed("http://127.0.0.1:18432/files/a", http));
        assert!(!file_auth_allowed("https://127.0.0.1/files/a", http));
        assert!(!file_auth_allowed("http://127.0.0.2:18432/files/a", http));

        assert!(!file_auth_allowed("http://127.0.0.1:18432/files/a", None));
        assert!(!file_auth_allowed("https://slack.example.test/f", None));
        assert!(!file_auth_allowed("https://x.test/f", Some("not a url")));

        let f = json!({"url_private": "http://127.0.0.1:18432/files/a"});
        assert_eq!(download_url(&f, http), Ok("http://127.0.0.1:18432/files/a"));
        assert_eq!(download_url(&f, None), Err("not a Slack file url"));
        let ext = json!({"is_external": true, "url_private": "http://127.0.0.1:18432/f"});
        assert_eq!(download_url(&ext, http), Err("external file"));
    }

    #[test]
    fn external_and_foreign_files_are_not_downloaded() {
        let slack = "https://files.slack.com/files-pri/T1-F1/download/a.png";
        assert_eq!(
            download_url_default(&json!({"url_private_download": slack})),
            Ok(slack)
        );
        assert_eq!(
            download_url_default(&json!({"url_private": slack})),
            Ok(slack)
        );
        assert_eq!(
            download_url_default(&json!({"is_external": true, "url_private": slack})),
            Err("external file")
        );
        assert_eq!(
            download_url_default(
                &json!({"mode": "external", "url_private": "https://docs.example/1"})
            ),
            Err("external file")
        );
        assert_eq!(
            download_url_default(&json!({"url_private": "https://attacker.example/f"})),
            Err("not a Slack file url")
        );
        assert_eq!(download_url_default(&json!({})), Err("no download url"));
    }

    /// One-shot HTTP server on 127.0.0.1: answers each connection with the next
    /// canned response and sends the raw request head back over the channel.
    fn http_server(
        responses: Vec<String>,
    ) -> (
        String,
        std::sync::mpsc::Receiver<String>,
        std::thread::JoinHandle<()>,
    ) {
        use std::io::{BufRead as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            for resp in responses {
                let (mut sock, _) = listener.accept().unwrap();
                let mut reader = std::io::BufReader::new(sock.try_clone().unwrap());
                let mut head = String::new();
                let mut len = 0;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap();
                    }
                    head.push_str(&line);
                }
                let mut body = vec![0; len];
                std::io::Read::read_exact(&mut reader, &mut body).unwrap();
                tx.send(head + "\r\n" + &String::from_utf8_lossy(&body))
                    .unwrap();
                sock.write_all(resp.as_bytes()).unwrap();
            }
        });
        (base, rx, handle)
    }

    #[test]
    fn non_slack_file_urls_get_no_credentials() {
        let ok = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nhi".to_string();
        let (base, rx, h) = http_server(vec![ok]);
        let c = Client::new("xoxc-secret".into(), Some("xoxd-secret".into()), "w".into()).unwrap();
        assert_eq!(c.get_bytes(&format!("{base}/f")).unwrap(), b"hi");
        let head = rx.recv().unwrap().to_ascii_lowercase();
        h.join().unwrap();
        assert!(!head.contains("authorization"), "{head}");
        assert!(!head.contains("cookie"), "{head}");
        assert!(!head.contains("secret"), "{head}");
    }

    #[test]
    fn file_credentials_do_not_follow_redirects() {
        let ok = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_string();
        let (target, rx2, h2) = http_server(vec![ok]);
        let redirect = format!(
            "HTTP/1.1 302 Found\r\nLocation: {target}/next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let (base, rx1, h1) = http_server(vec![redirect]);
        let got = fetch_file(
            &file_agent(TRANSFER_STALL_TIMEOUT),
            &format!("{base}/f"),
            Some(("xoxc-secret", Some("xoxd-secret"))),
        );
        assert_eq!(got.unwrap(), b"ok");
        let first = rx1.recv().unwrap().to_ascii_lowercase();
        let second = rx2.recv().unwrap().to_ascii_lowercase();
        h1.join().unwrap();
        h2.join().unwrap();
        assert!(
            first.contains("authorization: bearer xoxc-secret"),
            "{first}"
        );
        assert!(first.contains("cookie: d=xoxd-secret"), "{first}");
        assert!(!second.contains("secret"), "{second}");
    }

    fn scratch_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("scli-test-{tag}-{}", std::process::id()));
        std::fs::remove_dir_all(&d).ok();
        d
    }

    #[test]
    fn downloads_never_overwrite_existing_files() {
        let dir = scratch_dir("dl");
        std::fs::create_dir_all(&dir).unwrap();
        let a = write_new_file(&dir, "image.png", "F1", b"one").unwrap();
        let b = write_new_file(&dir, "image.png", "F2", b"two").unwrap();
        let c = write_new_file(&dir, "image.png", "F2", b"three").unwrap();
        let d = write_new_file(&dir, "README", "", b"four").unwrap();
        let e = write_new_file(&dir, "README", "", b"five").unwrap();
        let f = write_new_file(&dir, "README", "", b"six").unwrap();
        let names: Vec<String> = [&a, &b, &c, &d, &e, &f]
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            [
                "image.png",
                "image-F2.png",
                "image-F2-1.png",
                "README",
                "README-1",
                "README-2"
            ]
        );
        assert_eq!(std::fs::read(&a).unwrap(), b"one");
        assert_eq!(std::fs::read(&b).unwrap(), b"two");
        assert_eq!(std::fs::read(&c).unwrap(), b"three");
        assert_eq!(std::fs::read(&f).unwrap(), b"six");
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(suffixed_name(".bashrc", "F1", 0), ".bashrc-F1");
        assert_eq!(suffixed_name("a.tar.gz", "F1", 2), "a.tar-F1-2.gz");
    }

    #[test]
    fn private_config_is_written_0600_atomically() {
        let dir = scratch_dir("cfg");
        let path = dir.join("scli").join("config.json");
        write_private(&path, b"{\"a\":1}").unwrap();
        write_private(&path, b"{\"a\":2}").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"a\":2}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode =
                |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(path.parent().unwrap()), 0o700);
        }
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(leftovers, [std::ffi::OsString::from("config.json")]);
        let blocked = dir.join("file");
        std::fs::write(&blocked, b"x").unwrap();
        assert!(write_private(&blocked.join("config.json"), b"{}").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn auth_token_is_optional_on_argv() {
        let parse = |args: &[&str]| match Cli::try_parse_from(args).unwrap().cmd {
            Cmd::Write(WriteCmd::Auth {
                name,
                token,
                cookie,
            }) => (name, token, cookie),
            _ => panic!("expected write auth"),
        };
        assert_eq!(
            parse(&["scli", "write", "auth", "t"]),
            ("t".into(), None, None)
        );
        assert_eq!(
            parse(&["scli", "write", "auth", "t", "-"]).1.as_deref(),
            Some("-")
        );
        assert_eq!(
            parse(&["scli", "write", "auth", "t", "xoxc-1", "--cookie", "xoxd-1"]),
            ("t".into(), Some("xoxc-1".into()), Some("xoxd-1".into()))
        );
        assert_eq!(read_secret(Some(" xoxp-1\n".into())).unwrap(), "xoxp-1");
        assert!(read_secret(Some("  ".into())).is_err());
    }

    #[test]
    fn failed_update_checks_are_cached_too() {
        let prev = json!({"checked": 1, "latest": "v0.6.8"});
        assert_eq!(
            update_cache_entry(&prev, 100, None),
            json!({"checked": 100, "latest": "v0.6.8"})
        );
        assert_eq!(
            update_cache_entry(&prev, 100, Some("v0.7.0".into())),
            json!({"checked": 100, "latest": "v0.7.0"})
        );
        assert_eq!(
            update_cache_entry(&Value::Null, 100, None),
            json!({"checked": 100, "latest": null})
        );
        assert!(UPDATE_NOTICE_TIMEOUT <= std::time::Duration::from_secs(2));
    }

    #[test]
    fn search_pages_up_to_the_limit() {
        let page = |n: usize, total: i64, pages: u64| {
            json!({"messages": {
                "total": total,
                "paging": {"pages": pages},
                "matches": (0..n).map(|i| json!({"ts": i.to_string()})).collect::<Vec<_>>()
            }})
        };
        let mut asked = Vec::new();
        let (hits, total) = collect_search(250, |p| {
            asked.push(p);
            Ok(page(100, 900, 9))
        })
        .unwrap();
        assert_eq!((hits.len(), total), (250, 900));
        assert_eq!(asked, [1, 2, 3]);

        let mut asked = Vec::new();
        let (hits, _) = collect_search(500, |p| {
            asked.push(p);
            Ok(if p < 2 {
                page(100, 130, 2)
            } else {
                page(30, 130, 2)
            })
        })
        .unwrap();
        assert_eq!((hits.len(), asked.len()), (130, 2));

        let (hits, _) = collect_search(20, |_| Ok(page(20, 20, 1))).unwrap();
        assert_eq!(hits.len(), 20);
        let (hits, _) = collect_search(300, |_| Ok(page(0, 0, 0))).unwrap();
        assert!(hits.is_empty());

        assert_eq!(search_limit("500"), Ok(500));
        assert_eq!(search_limit("5000"), Ok(1000));
        assert!(search_limit("0").is_err());
        let cli = Cli::try_parse_from(["scli", "read", "search", "q", "-l", "250"]).unwrap();
        assert!(matches!(
            cli.cmd,
            Cmd::Read(ReadCmd::Search { limit: 250, .. })
        ));
    }

    #[test]
    fn search_hint_only_suggests_raising_l_when_it_helps() {
        assert_eq!(search_hint(20, 20, 20), None);
        assert_eq!(
            search_hint(20, 500, 20).as_deref(),
            Some("showing 20 of 500 matches (raise -l, or narrow the query)")
        );
        assert_eq!(
            search_hint(1000, 5000, 1000).as_deref(),
            Some("showing 1000 of 5000 matches (narrow the query)")
        );
        assert_eq!(
            search_hint(130, 140, 500).as_deref(),
            Some("showing 130 of 140 matches (narrow the query)")
        );
    }

    #[test]
    fn parse_ver_semver_and_rejects_rolling_tag() {
        assert_eq!(parse_ver("v0.6.0"), Some((0, 6, 0)));
        assert_eq!(parse_ver("1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_ver(" v2 "), Some((2, 0, 0)));
        assert_eq!(parse_ver("v1.2.3-rc1+build"), Some((1, 2, 3)));
        assert_eq!(parse_ver("latest"), None);
        assert_eq!(parse_ver(""), None);
        assert!(parse_ver("v0.10.0") > parse_ver("v0.9.9"));
    }

    #[test]
    fn newest_semver_release_skips_rolling_latest() {
        let releases = json!([
            {"tag_name": "latest", "assets": []},
            {"tag_name": "v0.13.0"},
            {"tag_name": "v0.14.0", "assets": [{"name": "SHA256SUMS"}]},
            {"tag_name": "v0.9.0"},
            {"no_tag": true},
        ]);
        let picked = newest_semver_release(&releases).unwrap();
        assert_eq!(picked["tag_name"], "v0.14.0");
        assert_eq!(picked["assets"][0]["name"], "SHA256SUMS");
        assert!(newest_semver_release(&json!([{"tag_name": "latest"}])).is_none());
        assert!(newest_semver_release(&json!([])).is_none());
        assert!(newest_semver_release(&Value::Null).is_none());
    }

    #[test]
    fn blocks_rich_text_user_link_emoji() {
        let m = json!({"blocks": [{"type": "rich_text", "elements": [
            {"type": "rich_text_section", "elements": [
                {"type": "text", "text": "hi "},
                {"type": "user", "user_id": "U1"},
                {"type": "text", "text": " see "},
                {"type": "link", "url": "https://x.y"},
                {"type": "text", "text": " "},
                {"type": "emoji", "name": "tada"},
                {"type": "channel", "channel_id": "C9"}
            ]},
            {"type": "rich_text_list", "elements": [
                {"type": "rich_text_section", "elements": [{"type": "text", "text": "a\nb"}]}
            ]}
        ]}]});
        assert_eq!(blocks_text(&m), "hi <@U1> see https://x.y :tada:<#C9> a b");
    }

    #[test]
    fn blocks_section_header_context_image_skip() {
        let m = json!({"blocks": [
            {"type": "header", "text": {"type": "plain_text", "text": "Deploy"}},
            {"type": "section", "text": {"type": "mrkdwn", "text": "*ok*\nline2"},
             "fields": [{"type": "mrkdwn", "text": "env: prod"}, {"type": "mrkdwn", "text": "v: 1.2"}]},
            {"type": "divider"},
            {"type": "context", "elements": [
                {"type": "image", "alt_text": "avatar"},
                {"type": "mrkdwn", "text": "by bot"}
            ]},
            {"type": "image", "alt_text": "chart"},
            {"type": "actions", "elements": [{"type": "button"}, {"type": "button"}]},
            {"type": "input"},
            {"type": "whatever"}
        ]});
        assert_eq!(
            blocks_text(&m),
            "Deploy | *ok* line2 | env: prod | v: 1.2 | avatar | by bot | chart | [actions:2]"
        );
    }

    #[test]
    fn blocks_empty_when_absent() {
        assert_eq!(blocks_text(&json!({"text": "x"})), "");
        assert_eq!(blocks_text(&json!({"blocks": [{"type": "divider"}]})), "");
    }

    #[test]
    fn message_text_falls_back_to_blocks_and_skips_duplicates() {
        let section = json!([{"type": "section", "text": {"type": "mrkdwn", "text": "hello"}}]);
        assert_eq!(
            message_text(&json!({"text": "", "blocks": section})),
            "hello"
        );
        assert_eq!(
            message_text(&json!({"text": "hello", "blocks": section})),
            "hello"
        );
        assert_eq!(
            message_text(&json!({"text": "stub", "blocks": section})),
            "stub [blocks: hello]"
        );
        assert_eq!(message_text(&json!({"text": "plain\nb"})), "plain b");
    }

    #[test]
    fn message_text_appends_tags_in_order() {
        let m = json!({
            "text": "hi",
            "reply_count": 3,
            "reactions": [{"name": "eyes", "count": 2}, {"name": "+1"}],
            "files": [{"id": "F1"}, {"id": "F2"}],
            "attachments": [{"title": "T"}, {}]
        });
        assert_eq!(
            message_text(&m),
            "hi [thread:3] [eyes:2 +1:0] [files:2] [att: T]"
        );
        assert_eq!(message_text(&json!({})), "");
    }

    #[test]
    fn attachment_blocks_and_fallback_are_rendered() {
        let m = json!({
            "ts": "1.2",
            "user": "U1",
            "text": "",
            "attachments": [{
                "color": "#E01E5A",
                "fallback": "fb",
                "blocks": [
                    {"type": "section", "text": {"type": "mrkdwn", "text": "*failed* · <https://x/1|PR 1>"}},
                    {"type": "context", "elements": [{"type": "mrkdwn", "text": "run #3"}]}
                ]
            }]
        });
        assert_eq!(
            message_line(&m),
            "1.2\tU1\t[att: *failed* · <https://x/1|PR 1> | run #3]"
        );
        assert_eq!(attachment_text(&json!({"fallback": "only fb"})), "only fb");
        assert_eq!(
            attachment_text(&json!({"title": "T", "fallback": "fb"})),
            "T"
        );
    }

    #[test]
    fn reactions_and_cursor_helpers() {
        assert_eq!(
            reactions_str(&json!({"reactions": [{"name": "x", "count": 1}]})),
            "x:1"
        );
        assert_eq!(reactions_str(&json!({})), "");
        assert_eq!(
            next_cursor(&json!({"response_metadata": {"next_cursor": "abc"}})),
            "abc"
        );
        assert_eq!(next_cursor(&json!({})), "");
    }

    #[test]
    fn contains_ci_and_short_hash() {
        assert!(contains_ci("Hello World", "WORLD"));
        assert!(contains_ci("abc", ""));
        assert!(!contains_ci("abc", "d"));
        assert_eq!(short_hash("abc"), "ba7816bf");
        assert_eq!(short_hash("abc").len(), 8);
        assert_ne!(short_hash("abc"), short_hash("abd"));
    }

    #[test]
    fn find_sum_separators_and_case() {
        let sums = "AABB  scli-linux-amd64\nccdd scli-linux-arm64\neeff *scli-darwin-arm64\n";
        assert_eq!(find_sum(sums, "scli-linux-amd64").as_deref(), Some("aabb"));
        assert_eq!(find_sum(sums, "scli-linux-arm64").as_deref(), Some("ccdd"));
        assert_eq!(find_sum(sums, "scli-darwin-arm64").as_deref(), Some("eeff"));
        assert_eq!(find_sum(sums, "scli-linux"), None);
        assert_eq!(find_sum("", "scli-linux-amd64"), None);
    }

    #[test]
    fn message_line_is_tab_separated_and_inline_attachment_has_no_tab() {
        let m = json!({
            "ts": "1700000000.000100",
            "user": "U1",
            "text": "a  b",
            "attachments": [{"title": "Build", "title_link": "https://ci/1"}]
        });
        let line = message_line(&m);
        assert_eq!(
            line,
            "1700000000.000100\tU1\ta  b [att: Build https://ci/1]"
        );
        assert_eq!(line.matches('\t').count(), 2);
        assert_eq!(
            message_line(&json!({"ts": "1.2", "bot_id": "B1", "text": "x"})),
            "1.2\tB1\tx"
        );
    }

    #[test]
    fn dm_label_resolves_cached_users() {
        let users = vec![Usr {
            id: "U1".into(),
            name: "alice".into(),
            real: String::new(),
            display: String::new(),
        }];
        assert_eq!(dm_label("U1", &users), "dm:@alice");
        assert_eq!(dm_label("U9", &users), "dm:U9");
    }

    #[test]
    fn rate_limited_maps_to_exit_code_3() {
        let e: anyhow::Error = RateLimited("x: rate limited".into()).into();
        assert_eq!(exit_code(&e), 3);
        assert_eq!(exit_code(&e.context("outer")), 3);
        assert_eq!(exit_code(&anyhow!("boom")), 1);
    }

    #[test]
    fn delete_command_parses() {
        let cli = Cli::try_parse_from(["scli", "write", "delete", "#general", "1700000000.000100"])
            .unwrap();
        match cli.cmd {
            Cmd::Write(WriteCmd::Delete { channel, ts }) => {
                assert_eq!(channel, "#general");
                assert_eq!(ts, "1700000000.000100");
            }
            _ => panic!("expected write delete"),
        }
        assert!(Cli::try_parse_from(["scli", "write", "delete", "#general"]).is_err());
    }

    #[test]
    fn edit_command_parses() {
        let cli = Cli::try_parse_from([
            "scli",
            "write",
            "edit",
            "#general",
            "1700000000.000100",
            "- fixed",
            "--raw",
        ])
        .unwrap();
        match cli.cmd {
            Cmd::Write(WriteCmd::Edit {
                channel,
                ts,
                text,
                raw,
                allow_broadcast,
            }) => {
                assert_eq!(channel, "#general");
                assert_eq!(ts, "1700000000.000100");
                assert_eq!(text.as_deref(), Some("- fixed"));
                assert!(raw);
                assert!(!allow_broadcast);
            }
            _ => panic!("expected write edit"),
        }
        let cli = Cli::try_parse_from(["scli", "write", "edit", "#general", "1700000000.000100"])
            .unwrap();
        assert!(matches!(
            cli.cmd,
            Cmd::Write(WriteCmd::Edit { text: None, .. })
        ));
        assert!(Cli::try_parse_from(["scli", "write", "edit", "#general"]).is_err());
    }

    #[test]
    fn edit_calls_chat_update_with_the_new_text() {
        let dir = scratch_dir("edit");
        let ok = r#"{"ok":true,"channel":"C0123ABCD","ts":"1700000000.000100","text":"new"}"#;
        let (base, rx, h) = http_server(vec![http_ok(ok)]);
        let c = test_client(&base, &dir);
        let text = outgoing_text("a<b & <!here>".into(), false, false);
        c.edit("#C0123ABCD", "1700000000.000100", &text).unwrap();
        h.join().unwrap();
        let reqs: Vec<String> = rx.try_iter().collect();
        assert_eq!(reqs.len(), 1);
        assert!(reqs[0].starts_with("POST /api/chat.update "), "{}", reqs[0]);
        assert!(reqs[0].contains("channel=C0123ABCD"), "{}", reqs[0]);
        assert!(reqs[0].contains("ts=1700000000.000100"), "{}", reqs[0]);
        assert!(
            reqs[0].contains("text=a%26lt%3Bb+%26amp%3B+%26lt%3B%21here%26gt%3B"),
            "{}",
            reqs[0]
        );

        let (base, rx, h) = http_server(vec![]);
        let c = test_client(&base, &dir);
        let err = c.edit("C0123ABCD", "1700000000.000100", "").unwrap_err();
        h.join().unwrap();
        assert!(err.to_string().contains("write delete"), "{err}");
        assert_eq!(rx.try_iter().count(), 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn maps_json_round_trip() {
        let m = Maps {
            stamps: [42, 7, 0],
            channels: vec![Chan {
                id: "C01ABCDEF".into(),
                name: "dev".into(),
            }],
            users: vec![Usr {
                id: "U01ABCDEF".into(),
                name: "alice".into(),
                real: "Alice Smith".into(),
                display: "Alice".into(),
            }],
            ims: vec![Im {
                id: "D01ABCDEF".into(),
                user: "U01ABCDEF".into(),
            }],
        };
        let back = Maps::from_json(&m.to_json());
        assert_eq!(back.stamps, [42, 7, 0]);
        assert_eq!(back.channels.len(), 1);
        assert_eq!(back.channels[0].id, "C01ABCDEF");
        assert_eq!(back.channels[0].name, "dev");
        assert_eq!(back.users.len(), 1);
        assert_eq!(back.users[0].id, "U01ABCDEF");
        assert_eq!(back.users[0].name, "alice");
        assert_eq!(back.users[0].real, "Alice Smith");
        assert_eq!(back.users[0].display, "Alice");
        assert_eq!(back.ims[0].id, "D01ABCDEF");
        assert_eq!(back.ims[0].user, "U01ABCDEF");
        let empty = Maps::from_json(&json!({}));
        assert_eq!(empty.stamps, [0; 3]);
        assert!(empty.channels.is_empty() && empty.users.is_empty() && empty.ims.is_empty());
    }

    #[test]
    fn cache_freshness_is_per_directory_and_reads_the_old_layout() {
        let old = json!({
            "fetched": 1000,
            "channels": [{"id": "C01ABCDEF", "name": "dev"}],
            "users": [{"id": "U01ABCDEF", "name": "alice"}]
        });
        let m = Maps::from_json(&old);
        assert_eq!(m.stamps, [1000, 1000, 0]);
        assert_eq!(m.channels[0].name, "dev");
        assert_eq!(m.users[0].name, "alice");
        let now = 1000 + CACHE_TTL_SECS - 1;
        assert!(m.is_fresh(Dir::Channels, now));
        assert!(m.is_fresh(Dir::Users, now));
        assert!(!m.is_fresh(Dir::Ims, now));
        assert!(!m.is_fresh(Dir::Channels, 1000 + CACHE_TTL_SECS));
        assert_eq!(CACHE_TTL_SECS, 3600);
    }

    #[test]
    fn attachment_compact() {
        let a = json!({
            "pretext": "pre\ntext",
            "title": "T",
            "title_link": "https://l",
            "text": "body\nmore",
            "fields": [{"title": "K", "value": "v\n2"}, {"value": "only"}]
        });
        assert_eq!(
            attachment_text(&a),
            "pre text | T\thttps://l | body more | K: v 2 | : only"
        );
        assert_eq!(
            attachment_text(&json!({"from_url": "https://u"})),
            "https://u"
        );
        assert_eq!(attachment_text(&json!({})), "");
    }

    #[test]
    fn files_payload_one_entry_per_id() {
        let ids = vec!["F1".to_string(), "F2".to_string()];
        assert_eq!(files_payload(&ids), json!([{ "id": "F1" }, { "id": "F2" }]));
        assert_eq!(files_payload(&[]), json!([]));
    }

    #[test]
    fn shared_ts_reads_public_or_private_share() {
        let pub_ = json!({ "files": [{ "shares": { "public": { "C1": [{ "ts": "1.1" }] } } }] });
        assert_eq!(shared_ts(&pub_).as_deref(), Some("1.1"));
        let priv_ = json!({ "files": [{ "shares": { "private": { "D1": [{ "ts": "2.2" }] } } }] });
        assert_eq!(shared_ts(&priv_).as_deref(), Some("2.2"));
        assert_eq!(shared_ts(&json!({ "files": [{ "id": "F1" }] })), None);
        assert_eq!(shared_ts(&json!({ "ok": true })), None);
    }

    #[test]
    fn safe_file_name_strips_paths_and_falls_back() {
        assert_eq!(safe_file_name("report.pdf", "F1"), "report.pdf");
        assert_eq!(safe_file_name("../../etc/passwd", "F1"), "passwd");
        assert_eq!(safe_file_name("a\\b\\c.txt", "F1"), "c.txt");
        assert_eq!(safe_file_name("..", "F1"), "F1");
        assert_eq!(safe_file_name("/", "F1"), "F1");
        assert_eq!(safe_file_name("", ""), "file");
        assert_eq!(safe_file_name("  ", "F9"), "F9");
    }

    fn subcommand_paths(cmd: &clap::Command, prefix: &[String], out: &mut Vec<Vec<String>>) {
        for sub in cmd.get_subcommands() {
            let mut path = prefix.to_vec();
            path.push(sub.get_name().to_string());
            out.push(path.clone());
            subcommand_paths(sub, &path, out);
        }
    }

    fn help_strings(cmd: &clap::Command, out: &mut Vec<String>) {
        for s in [
            cmd.get_about(),
            cmd.get_long_about(),
            cmd.get_before_help(),
            cmd.get_after_help(),
        ]
        .into_iter()
        .flatten()
        {
            out.push(s.to_string());
        }
        for arg in cmd.get_arguments() {
            for s in [arg.get_help(), arg.get_long_help()].into_iter().flatten() {
                out.push(s.to_string());
            }
        }
        for sub in cmd.get_subcommands() {
            help_strings(sub, out);
        }
    }

    fn is_command_word(tok: &str) -> bool {
        !tok.is_empty() && tok.chars().all(|c| c.is_ascii_lowercase() || c == '-')
    }

    fn stale_scli_references(text: &str, paths: &[Vec<String>]) -> Vec<String> {
        let mut stale = Vec::new();
        for (idx, _) in text.match_indices("scli ") {
            let before = &text[..idx];
            if before
                .chars()
                .last()
                .is_some_and(|c| c.is_alphanumeric() || c == '/' || c == '-')
            {
                continue;
            }
            let strict = matches!(before.trim_end_matches(' ').chars().last(), Some('`' | ':'));
            let rest = &text[idx + 5..];
            let mut tokens: Vec<&str> = Vec::new();
            let mut skip_value = false;
            for seg in rest.split(' ') {
                if skip_value {
                    skip_value = false;
                    continue;
                }
                if seg.starts_with("--") {
                    skip_value = !seg.contains('=');
                    continue;
                }
                let word = seg.trim_end_matches(|c: char| !c.is_ascii_lowercase() && c != '-');
                if !is_command_word(word) {
                    break;
                }
                tokens.push(word);
                if word.len() != seg.len() {
                    break;
                }
            }
            let is_top_level = tokens
                .first()
                .is_some_and(|t| paths.iter().any(|p| p.len() == 1 && p[0] == *t));
            if !strict && !is_top_level {
                continue;
            }
            let mut walked: Vec<String> = Vec::new();
            for tok in tokens {
                let candidate: Vec<String> = walked
                    .iter()
                    .cloned()
                    .chain(std::iter::once(tok.to_string()))
                    .collect();
                if paths.contains(&candidate) {
                    walked = candidate;
                } else if walked.is_empty()
                    || paths
                        .iter()
                        .any(|p| p.starts_with(&walked) && p.len() > walked.len())
                {
                    stale.push(format!(
                        "scli {}",
                        rest.split(['\n', '"', '`']).next().unwrap_or("").trim()
                    ));
                    break;
                } else {
                    break;
                }
            }
        }
        stale
    }

    #[test]
    fn stale_reference_detector_flags_only_bad_paths() {
        let paths = vec![
            vec!["read".to_string()],
            vec!["read".to_string(), "thread".to_string()],
            vec!["write".to_string()],
            vec!["write".to_string(), "send".to_string()],
        ];
        let ok = [
            "use `scli read thread <c> <ts>`",
            "scli never sleeps or retries",
            "ghcr.io/dorskfr/scli channels",
            "scli --workspace w read thread",
            "\"scli is up to date\"",
        ];
        for text in ok {
            assert!(stale_scli_references(text, &paths).is_empty(), "{text}");
        }
        let bad = [
            (format!("pipe it into `{} send`", "scli"), "send"),
            (format!("post: {} write post x", "scli"), "write post x"),
            (format!("{} write post", "scli"), "write post"),
        ];
        for (text, want) in bad {
            assert_eq!(
                stale_scli_references(&text, &paths),
                vec![format!("scli {want}")],
                "{text}"
            );
        }
    }

    #[test]
    fn scli_command_references_resolve_to_real_subcommands() {
        let cmd = Cli::command();
        let mut paths = Vec::new();
        subcommand_paths(&cmd, &[], &mut paths);
        assert!(paths.iter().any(|p| p == &["read", "thread"]));
        assert!(paths.iter().any(|p| p == &["write", "remind", "add"]));

        let mut texts = Vec::new();
        help_strings(&cmd, &mut texts);
        texts.push(include_str!("main.rs").to_string());
        texts.push(include_str!("../README.md").to_string());

        let stale: Vec<String> = texts
            .iter()
            .flat_map(|t| stale_scli_references(t, &paths))
            .collect();
        assert!(stale.is_empty(), "stale command references: {stale:?}");
    }

    fn undocumented_args(cmd: &clap::Command, prefix: &str, out: &mut Vec<String>) {
        for arg in cmd.get_arguments() {
            if matches!(arg.get_id().as_str(), "help" | "version") {
                continue;
            }
            let documented = arg
                .get_help()
                .or(arg.get_long_help())
                .is_some_and(|h| !h.to_string().trim().is_empty());
            if !documented {
                out.push(format!("{prefix} <{}>", arg.get_id()));
            }
        }
        for sub in cmd.get_subcommands() {
            let documented = sub
                .get_about()
                .or(sub.get_long_about())
                .is_some_and(|h| !h.to_string().trim().is_empty());
            if !documented {
                out.push(format!("{prefix} {}", sub.get_name()));
            }
            undocumented_args(sub, &format!("{prefix} {}", sub.get_name()), out);
        }
    }

    #[test]
    fn every_arg_and_subcommand_has_help() {
        let mut missing = Vec::new();
        undocumented_args(&Cli::command(), "scli", &mut missing);
        assert!(missing.is_empty(), "undocumented: {missing:?}");
    }

    #[test]
    fn value_enums_keep_legacy_string_values() {
        let cli = Cli::try_parse_from(["scli", "read", "channels", "--type", "dm"]).unwrap();
        assert!(matches!(
            cli.cmd,
            Cmd::Read(ReadCmd::Channels {
                r#type: ChannelType::Dm,
                ..
            })
        ));
        for t in ["public", "private", "dm", "mpim", "all"] {
            Cli::try_parse_from(["scli", "read", "channels", "--type", t]).unwrap();
        }
        for s in ["score", "timestamp"] {
            Cli::try_parse_from(["scli", "read", "search", "q", "--sort", s]).unwrap();
        }
        let err = Cli::try_parse_from([
            "scli",
            "--workspace",
            "nope",
            "read",
            "channels",
            "--type",
            "foo",
        ])
        .map(|_| ())
        .unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::InvalidValue);
        let err = Cli::try_parse_from(["scli", "read", "search", "q", "--sort", "Score"])
            .map(|_| ())
            .unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::InvalidValue);
        assert_eq!(
            ChannelType::All.api_types(),
            "public_channel,private_channel,mpim,im"
        );
        assert_eq!(SearchSort::Timestamp.as_str(), "timestamp");
    }

    #[test]
    fn json_flag_is_global_and_defaults_off() {
        let cli = Cli::try_parse_from(["scli", "read", "messages", "#g"]).unwrap();
        assert!(!cli.json);
        for args in [
            vec!["scli", "--json", "read", "messages", "#g"],
            vec!["scli", "read", "--json", "messages", "#g"],
            vec!["scli", "read", "messages", "#g", "--json"],
            vec!["scli", "read", "channels", "--type", "dm", "--json"],
            vec!["scli", "read", "search", "q", "--json", "--sort", "score"],
            vec!["scli", "read", "workspaces", "--json"],
            vec!["scli", "--workspace", "w", "--json", "read", "ls", "x"],
        ] {
            let cli = Cli::try_parse_from(&args).unwrap_or_else(|e| panic!("{args:?}: {e}"));
            assert!(cli.json, "{args:?}");
        }
    }

    #[test]
    fn emit_json_is_compact_single_line_per_record() {
        let v = serde_json::json!({"ts": "1.2", "text": "a\nb", "nested": {"k": [1, 2]}});
        let line = serde_json::to_string(&v).unwrap();
        assert!(!line.contains('\n'));
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), v);
        emit_json(&v).unwrap();
        emit_json_all([v.clone(), v].iter()).unwrap();
    }

    #[test]
    fn chronological_orders_history_and_replies_oldest_first() {
        let ts = |v: &Value| -> Vec<String> {
            chronological(v["messages"].as_array().unwrap())
                .iter()
                .map(|m| m["ts"].as_str().unwrap().to_string())
                .collect()
        };
        let want = [
            "1700000000.000100",
            "1700000000.000200",
            "1700000100.000001",
        ];
        let history = json!({"messages": [{"ts": want[2]}, {"ts": want[1]}, {"ts": want[0]}]});
        let replies = json!({"messages": [{"ts": want[0]}, {"ts": want[1]}, {"ts": want[2]}]});
        assert_eq!(ts(&history), want);
        assert_eq!(ts(&replies), want);
        assert!(chronological(&[]).is_empty());
        assert!(ts_key("1700000000.000100") < ts_key("1700000000.000200"));
        assert!(ts_key("999999999.999999") < ts_key("1000000000.000000"));
        assert_eq!(ts_key(""), (0, 0));
    }

    #[test]
    fn session_token_requires_cookie() {
        assert!(Client::new("xoxc-1".into(), None, "w".into()).is_err());
        assert!(Client::new("xoxc-1".into(), Some("xoxd-1".into()), "w".into()).is_ok());
        assert!(Client::new("xoxp-1".into(), None, "w".into()).is_ok());
    }

    #[test]
    fn history_limit_is_clamped_to_slack_max() {
        assert_eq!(history_limit("20"), Ok(20));
        assert_eq!(history_limit("1000"), Ok(1000));
        assert_eq!(history_limit("5000"), Ok(1000));
        assert!(history_limit("0").is_err());
        assert!(history_limit("x").is_err());
        let cli = Cli::try_parse_from(["scli", "read", "messages", "#g", "-l", "9999"]).unwrap();
        assert!(matches!(
            cli.cmd,
            Cmd::Read(ReadCmd::Messages { limit: 1000, .. })
        ));
        let cli = Cli::try_parse_from(["scli", "read", "dm", "@a", "-l", "50"]).unwrap();
        assert!(matches!(cli.cmd, Cmd::Read(ReadCmd::Dm { limit: 50, .. })));
    }

    #[test]
    fn page_limit_requests_only_what_is_missing() {
        assert_eq!(page_limit(0, None), 1000);
        assert_eq!(page_limit(999, None), 1000);
        assert_eq!(page_limit(0, Some(20)), 20);
        assert_eq!(page_limit(15, Some(20)), 5);
        assert_eq!(page_limit(20, Some(20)), 1);
        assert_eq!(page_limit(0, Some(5000)), 1000);
    }

    #[test]
    fn merge_page_dedupes_parent_and_stops_at_limit() {
        let m = |ts: &str| json!({"ts": ts});
        let parent = "1700000000.000100";
        let mut acc = Vec::new();
        let p1 = json!({"messages": [m(parent), m("1700000001.000000"), m("1700000002.000000")]});
        let p2 = json!({"messages": [m(parent), m("1700000003.000000")]});
        assert!(merge_page(&mut acc, &p1, None));
        assert!(merge_page(&mut acc, &p2, None));
        let got: Vec<&str> = acc.iter().map(|v| v["ts"].as_str().unwrap()).collect();
        assert_eq!(
            got,
            [
                parent,
                "1700000001.000000",
                "1700000002.000000",
                "1700000003.000000"
            ]
        );
        assert!(!merge_page(&mut acc, &json!({"messages": []}), None));
        assert!(!merge_page(&mut acc, &json!({}), None));
        assert_eq!(acc.len(), 4);

        let mut acc = Vec::new();
        assert!(merge_page(&mut acc, &p1, Some(5)));
        assert!(!merge_page(&mut acc, &p2, Some(4)));
        assert_eq!(acc.len(), 4);
        let mut acc = Vec::new();
        assert!(!merge_page(&mut acc, &p1, Some(2)));
        assert_eq!(acc.len(), 2);
        assert!(!merge_page(&mut acc, &p2, Some(2)));
        assert_eq!(acc.len(), 2);
    }

    #[test]
    fn message_with_ts_never_falls_back_to_another_message() {
        let v = json!({"messages": [
            {"ts": "1700000000.000100", "files": [{"id": "F1"}]},
            {"ts": "1700000000.000200", "files": [{"id": "F2"}]}
        ]});
        assert_eq!(
            message_with_ts(&v, "1700000000.000200").unwrap()["files"][0]["id"],
            "F2"
        );
        let parent_only =
            json!({"messages": [{"ts": "1700000000.000100", "files": [{"id": "F1"}]}]});
        assert!(message_with_ts(&parent_only, "1700000050.000200").is_none());
        assert!(message_with_ts(&json!({"messages": []}), "x").is_none());
        assert!(message_with_ts(&json!({}), "x").is_none());
    }

    fn http_ok(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn test_client(base: &str, cache: &std::path::Path) -> Client {
        let mut c = Client::new("xoxp-t".into(), None, "w".into()).unwrap();
        c.api_override = Some(format!("{base}/api"));
        c.cache_dir = Some(cache.to_path_buf());
        c
    }

    #[test]
    fn sanitize_display_escapes_terminal_controls() {
        assert!(matches!(
            sanitize_display("plain\ttext\nnext"),
            std::borrow::Cow::Borrowed(_)
        ));
        assert_eq!(sanitize_display("a\u{1b}[2Kb"), "a\\x1b[2Kb");
        assert_eq!(
            sanitize_display("\u{1b}]52;c;aGk=\u{7}"),
            "\\x1b]52;c;aGk=\\x07"
        );
        assert_eq!(sanitize_display("x\u{9b}31m\u{7f}"), "x\\x9b31m\\x7f");
        assert_eq!(
            sanitize_display("ab\u{202e}cd\u{2066}"),
            "ab\\u{202e}cd\\u{2066}"
        );
        assert_eq!(
            sanitize_display("line\r\nnext\rover"),
            "line\nnext\\x0dover"
        );
        let m = json!({"ts": "1.2", "user": "U1", "text": "hi\u{1b}]8;;https://evil\u{7}x"});
        assert_eq!(
            sanitize_display(&message_line(&m)),
            "1.2\tU1\thi\\x1b]8;;https://evil\\x07x"
        );
    }

    #[test]
    fn tabs_and_carriage_returns_never_split_a_record() {
        let m = json!({"ts": "1.2", "user": "U1", "text": "a\tb\r\nc"});
        let line = message_line(&m);
        assert_eq!(line, "1.2\tU1\ta b  c");
        assert_eq!(line.matches('\t').count(), 2);
        assert_eq!(flatten("x\ty\rz\n"), "x y z ");
        let a = json!({"title": "T\tx", "title_link": "https://l", "text": "p\tq", "fields": [{"title": "k\t", "value": "v\r"}]});
        assert_eq!(attachment_text(&a), "T x\thttps://l | p q | k : v");
        let b = json!({"blocks": [{"type": "section", "text": {"text": "c\td"}}]});
        assert_eq!(blocks_text(&b), "c d");
    }

    #[test]
    fn api_calls_time_out_instead_of_hanging() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let held = listener.accept();
            std::thread::sleep(std::time::Duration::from_secs(3));
            drop(held);
        });
        let dir = scratch_dir("timeout");
        let mut c = test_client(&base, &dir);
        c.api_timeout = std::time::Duration::from_millis(300);
        c.api = api_agent(c.api_timeout);
        let started = std::time::Instant::now();
        let err = c.call("chat.postMessage", &[]).unwrap_err().to_string();
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert!(
            err.starts_with("chat.postMessage: timed out after 0.3s"),
            "{err}"
        );
        assert_eq!(API_TIMEOUT, std::time::Duration::from_secs(60));
    }

    #[test]
    fn rate_limited_file_transfers_exit_3_with_retry_after() {
        let resp = "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 7\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string();
        let (base, _rx, h) = http_server(vec![resp]);
        let err = fetch_file(
            &file_agent(TRANSFER_STALL_TIMEOUT),
            &format!("{base}/f"),
            None,
        )
        .unwrap_err();
        h.join().unwrap();
        assert_eq!(exit_code(&err), EXIT_RATE_LIMITED);
        assert!(err.to_string().contains("retry after 7s"), "{err}");
    }

    #[test]
    fn read_tier_finds_existing_dm_without_opening_one() {
        let dir = scratch_dir("ims");
        let ims = r#"{"ok":true,"channels":[{"id":"D0123ABCD","user":"U0123ABCD"}]}"#;
        let (base, rx, h) = http_server(vec![http_ok(ims)]);
        let c = test_client(&base, &dir);
        assert_eq!(c.resolve_channel("@U0123ABCD", false).unwrap(), "D0123ABCD");
        h.join().unwrap();
        let reqs: Vec<String> = rx.try_iter().collect();
        assert_eq!(reqs.len(), 1);
        assert!(
            reqs[0].starts_with("POST /api/conversations.list "),
            "{}",
            reqs[0]
        );
        assert!(reqs[0].contains("types=im"), "{}", reqs[0]);

        let (base, rx, h) = http_server(vec![]);
        let c = test_client(&base, &dir);
        assert_eq!(c.existing_dm("U0123ABCD", "@alice").unwrap(), "D0123ABCD");
        let err = c.existing_dm("U0999ZZZZ", "@bob");
        h.join().unwrap();
        assert!(err.is_err());
        assert_eq!(rx.try_iter().count(), 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn missing_dm_refetches_once_then_errors() {
        let dir = scratch_dir("noim");
        let (base, rx, h) = http_server(vec![http_ok(r#"{"ok":true,"channels":[]}"#)]);
        let c = test_client(&base, &dir);
        let err = c
            .existing_dm("U0123ABCD", "@alice")
            .unwrap_err()
            .to_string();
        h.join().unwrap();
        assert_eq!(err, "no DM with @alice (read commands never open one)");
        assert_eq!(rx.try_iter().count(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn lookups_refresh_only_the_needed_directory_on_a_miss() {
        let dir = scratch_dir("lookup");
        let seed = Maps {
            stamps: [now_secs(), now_secs(), 0],
            channels: vec![Chan {
                id: "C01ABCDEF".into(),
                name: "dev".into(),
            }],
            users: vec![],
            ims: vec![],
        };
        let (base, rx, h) = http_server(vec![http_ok(
            r#"{"ok":true,"channels":[{"id":"C02ABCDEF","name":"ops"}]}"#,
        )]);
        let c = test_client(&base, &dir);
        c.save_maps(&seed).unwrap();
        assert_eq!(c.resolve_channel("#dev", false).unwrap(), "C01ABCDEF");
        assert_eq!(rx.try_iter().count(), 0);
        assert_eq!(c.resolve_channel("#ops", false).unwrap(), "C02ABCDEF");
        h.join().unwrap();
        let reqs: Vec<String> = rx.try_iter().collect();
        assert_eq!(reqs.len(), 1);
        assert!(
            reqs[0].contains("types=public_channel%2Cprivate_channel"),
            "{}",
            reqs[0]
        );
        assert!(reqs[0].contains("limit=1000"), "{}", reqs[0]);
        let cached = c.load_maps().unwrap();
        assert_eq!(cached.channels.len(), 1);
        assert!(cached.is_fresh(Dir::Users, now_secs()));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn files_on_a_thread_reply_use_the_reply_not_the_parent() {
        let dir = scratch_dir("reply");
        let parent = r#"{"ts":"1700000000.000100","files":[{"id":"F1"}]}"#;
        let reply = r#"{"ts":"1700000050.000200","files":[{"id":"F2"}]}"#;
        let (base, rx, h) = http_server(vec![
            http_ok(&format!(r#"{{"ok":true,"messages":[{parent}]}}"#)),
            http_ok(&format!(r#"{{"ok":true,"messages":[{parent},{reply}]}}"#)),
            http_ok(&format!(r#"{{"ok":true,"messages":[{parent}]}}"#)),
            http_ok(&format!(r#"{{"ok":true,"messages":[{parent}]}}"#)),
        ]);
        let c = test_client(&base, &dir);
        let m = c.message("C0123ABCD", "1700000050.000200").unwrap();
        assert_eq!(m["files"][0]["id"], "F2");
        let err = c.message("C0123ABCD", "1700000050.000300").unwrap_err();
        h.join().unwrap();
        assert_eq!(err.to_string(), "message 1700000050.000300 not found");
        let reqs: Vec<String> = rx.try_iter().collect();
        assert!(reqs[0].contains("conversations.history") && reqs[0].contains("inclusive=true"));
        assert!(reqs[1].contains("conversations.replies") && !reqs[1].contains("limit=1&"));
    }

    #[test]
    fn send_text_is_escaped_but_mentions_and_links_stay_live() {
        let esc = |t: &str| escape_mrkdwn(t, false);
        assert_eq!(esc("if a<b and c>d").0, "if a&lt;b and c&gt;d");
        assert_eq!(esc("Vec<String> & co").0, "Vec&lt;String&gt; &amp; co");
        assert_eq!(esc("AT&amp;T &lt;x&gt;").0, "AT&amp;T &lt;x&gt;");
        assert_eq!(
            esc("hi <@U0123ABCD> in <#C0123ABCD|dev> see <https://x.y/a?b=1|docs> <mailto:a@b.c>")
                .0,
            "hi <@U0123ABCD> in <#C0123ABCD|dev> see <https://x.y/a?b=1|docs> <mailto:a@b.c>"
        );
        assert_eq!(
            esc("<@alice> <#general> <foo bar>").0,
            "&lt;@alice&gt; &lt;#general&gt; &lt;foo bar&gt;"
        );
        let (t, n) = esc("FYI: <!here> db is down <!channel|channel> <!subteam^S1> <!everyone>");
        assert_eq!(
            t,
            "FYI: &lt;!here&gt; db is down &lt;!channel|channel&gt; &lt;!subteam^S1&gt; &lt;!everyone&gt;"
        );
        assert_eq!(
            n,
            [
                "<!here>",
                "<!channel|channel>",
                "<!subteam^S1>",
                "<!everyone>"
            ]
        );
        let (t, n) = escape_mrkdwn("<!here> go", true);
        assert_eq!((t.as_str(), n.len()), ("<!here> go", 0));
        assert_eq!(
            esc("<!date^1392734382^{date}|Feb 18>").0,
            "<!date^1392734382^{date}|Feb 18>"
        );
        assert_eq!(esc("a < <@U0123ABCD> >").0, "a &lt; <@U0123ABCD> &gt;");
        assert_eq!(esc("<<https://x.y>>").0, "&lt;<https://x.y>&gt;");
        assert_eq!(esc("plain").0, "plain");

        let cli = Cli::try_parse_from(["scli", "write", "send", "#c", "<!here>", "--raw"]).unwrap();
        assert!(matches!(
            cli.cmd,
            Cmd::Write(WriteCmd::Send {
                raw: true,
                allow_broadcast: false,
                ..
            })
        ));
        let cli =
            Cli::try_parse_from(["scli", "write", "send", "#c", "x", "--allow-broadcast"]).unwrap();
        assert!(matches!(
            cli.cmd,
            Cmd::Write(WriteCmd::Send {
                raw: false,
                allow_broadcast: true,
                ..
            })
        ));
    }

    #[test]
    fn text_arguments_may_start_with_a_hyphen() {
        let send = |args: &[&str]| match Cli::try_parse_from(args).unwrap().cmd {
            Cmd::Write(WriteCmd::Send {
                text, thread, file, ..
            }) => (text, thread, file),
            _ => panic!("expected write send"),
        };
        assert_eq!(
            send(&["scli", "write", "send", "#c", "- item"])
                .0
                .as_deref(),
            Some("- item")
        );
        assert_eq!(
            send(&["scli", "write", "send", "#c", "-1 on this"])
                .0
                .as_deref(),
            Some("-1 on this")
        );
        assert_eq!(
            send(&["scli", "write", "send", "#c", "-"]).0.as_deref(),
            Some("-")
        );
        let (text, thread, file) = send(&[
            "scli", "write", "send", "#c", "--thread", "1.2", "-f", "a.txt", "- x",
        ]);
        assert_eq!(
            (text.as_deref(), thread.as_deref()),
            (Some("- x"), Some("1.2"))
        );
        assert_eq!(file, [PathBuf::from("a.txt")]);
        let (text, thread, _) = send(&["scli", "write", "send", "#c", "--thread", "1.2"]);
        assert_eq!((text, thread.as_deref()), (None, Some("1.2")));
        let (text, thread, _) = send(&["scli", "write", "send", "#c", "hi", "--thread", "1.2"]);
        assert_eq!(
            (text.as_deref(), thread.as_deref()),
            (Some("hi"), Some("1.2"))
        );
        let cli = Cli::try_parse_from(["scli", "write", "send", "#c", "--json", "-x"]).unwrap();
        assert!(cli.json);
        match Cli::try_parse_from(["scli", "read", "draft", "#c", "-1"])
            .unwrap()
            .cmd
        {
            Cmd::Read(ReadCmd::Draft { text, .. }) => assert_eq!(text.as_deref(), Some("-1")),
            _ => panic!("expected read draft"),
        }
        match Cli::try_parse_from([
            "scli",
            "write",
            "remind",
            "add",
            "- stretch",
            "--at",
            "in 5 minutes",
        ])
        .unwrap()
        .cmd
        {
            Cmd::Write(WriteCmd::Remind(Remind::Add { text, at })) => {
                assert_eq!((text.as_str(), at.as_str()), ("- stretch", "in 5 minutes"))
            }
            _ => panic!("expected remind add"),
        }
    }
}
