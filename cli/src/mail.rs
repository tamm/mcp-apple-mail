//! Read-only access to Mail's Envelope Index and .emlx files. No writes, no Mail calls.
use rusqlite::{params_from_iter, types::Value, Connection, OpenFlags, OptionalExtension};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const USAGE: &str = "usage:
  amail list   [--mailbox M|*] [--account UUID] [--unread] [--since D] [--until D] [--oldest] [--limit N]
  amail search TEXT [same flags]
  amail read ID
  amail attach ID [--name FILE] [--to DIR]
  amail mailboxes [--counts]
  amail ids [--count]
  amail meta ID...
  amail bodies ID...
  amail locate ID
D is YYYY-MM-DD (local). Default mailbox INBOX, newest first, limit 10.";

pub struct Paths {
    pub mail_dir: PathBuf, // ~/Library/Mail/V10
    pub index_db: PathBuf, // .../MailData/Envelope Index
}

impl Paths {
    pub fn real(home: &Path) -> Paths {
        Self::under(home.join("Library/Mail/V10"))
    }
    fn under(mail_dir: PathBuf) -> Paths {
        Paths { index_db: mail_dir.join("MailData/Envelope Index"), mail_dir }
    }
    /// Test overrides. Never used inside the app bundle.
    pub fn from_env(home: &Path) -> Paths {
        let mut p = match std::env::var_os("AMAIL_MAIL_DIR") {
            Some(d) => Self::under(d.into()),
            None => Self::real(home),
        };
        if let Some(f) = std::env::var_os("AMAIL_INDEX_DB") {
            p.index_db = f.into();
        }
        p
    }
}

/// (exit code, stdout, stderr)
pub fn run(cmd: &str, args: &[String], p: &Paths) -> (i32, String, String) {
    let r = match cmd {
        "list" | "search" => parse_query(cmd, args).and_then(|q| search(p, &q)),
        "read" => match args {
            [id] => id.parse::<i64>().map_err(|_| format!("bad id: {id}")).and_then(|id| read(p, id)),
            _ => Err("read takes one ID".into()),
        },
        "mailboxes" => mailboxes(p, args),
        "ids" => ids(p, args),
        "meta" => id_args(args).and_then(|i| meta(p, &i)),
        "bodies" => id_args(args).and_then(|i| bodies(p, &i)),
        "locate" => id_args(args).and_then(|i| if let [id] = i[..] { locate(p, id) } else { Err("locate takes one ID".into()) }),
        _ => Err(format!("bad command: {cmd}")),
    };
    match r {
        Ok(out) => (0, out, String::new()),
        Err(e) => (code_of(&e), String::new(), format!("amail: {e}\n")),
    }
}

fn code_of(e: &str) -> i32 {
    if e.starts_with("usage") || e.contains("takes") || e.starts_with("bad ") { 2 } else { 1 }
}

// ---------- query ----------

pub struct Q {
    text: Option<String>,
    mailbox: String,
    account: Option<String>,
    unread: bool,
    since: Option<i64>,
    until: Option<i64>,
    limit: usize,
    oldest: bool,
}

pub fn parse_query(cmd: &str, args: &[String]) -> Result<Q, String> {
    let mut q = Q { text: None, mailbox: "INBOX".into(), account: None, unread: false, since: None, until: None, limit: 10, oldest: false };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = |f: &str| it.next().cloned().ok_or(format!("bad flag: {f} needs a value"));
        match a.as_str() {
            "--mailbox" => q.mailbox = val(a)?,
            "--account" => q.account = Some(val(a)?),
            "--unread" => q.unread = true,
            "--oldest" => q.oldest = true,
            "--since" => q.since = Some(day(&val(a)?, false)?),
            "--until" => q.until = Some(day(&val(a)?, true)?),
            "--limit" => q.limit = val(a)?.parse().map_err(|_| "bad limit".to_string())?,
            "--body" => return Err("bad flag: --body needs the FTS index (not built yet)".into()),
            f if f.starts_with("--") => return Err(format!("bad flag: {f}")),
            t if cmd == "search" && q.text.is_none() => q.text = Some(t.to_string()),
            t => return Err(format!("bad argument: {t}")),
        }
    }
    if cmd == "search" && q.text.is_none() {
        return Err("usage: search needs TEXT".into());
    }
    Ok(q)
}

struct Msg {
    id: i64,
    subject: String,
    from: String,
    ts: i64,
    mailbox: String,
}

fn open(p: &Paths) -> Result<Connection, String> {
    let db = Connection::open_with_flags(&p.index_db, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .map_err(|e| format!("cannot open Envelope Index: {e}"))?;
    db.busy_timeout(Duration::from_secs(3)).map_err(|e| e.to_string())?;
    Ok(db)
}

fn like_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

/// One of the two ways Mail files a message: label join (Gmail INBOX) or its own mailbox column.
fn rows(db: &Connection, q: &Q, label: bool) -> rusqlite::Result<Vec<Msg>> {
    let (col, join) = if label {
        ("ml", "JOIN labels l ON l.message_id = m.ROWID JOIN mailboxes ml ON ml.ROWID = l.mailbox_id")
    } else {
        ("mb", "JOIN mailboxes mb ON mb.ROWID = m.mailbox")
    };
    let mut w = vec!["m.deleted = 0".to_string()];
    let mut p: Vec<Value> = vec![];
    if q.mailbox != "*" {
        let enc = q.mailbox.split('/').map(pct_encode).collect::<Vec<_>>().join("/");
        w.push(format!("{col}.url LIKE ? ESCAPE '\\'"));
        p.push(format!("%/{}", like_escape(&enc)).into());
    }
    if let Some(a) = &q.account {
        w.push(format!("{col}.url LIKE ? ESCAPE '\\'"));
        p.push(format!("%{}%", like_escape(a)).into());
    }
    if let Some(t) = &q.text {
        w.push("(s.subject LIKE ? ESCAPE '\\' OR a.address LIKE ? ESCAPE '\\' OR a.comment LIKE ? ESCAPE '\\')".into());
        for _ in 0..3 {
            p.push(format!("%{}%", like_escape(t)).into());
        }
    }
    if q.unread {
        w.push("m.read = 0".into());
    }
    if let Some(t) = q.since {
        w.push("m.date_received >= ?".into());
        p.push(t.into());
    }
    if let Some(t) = q.until {
        w.push("m.date_received <= ?".into());
        p.push(t.into());
    }
    p.push((q.limit as i64).into());
    let sql = format!(
        "SELECT m.ROWID, COALESCE(m.subject_prefix, '') || COALESCE(s.subject, ''), a.address, a.comment, m.date_received, {col}.url
         FROM messages m {join}
         JOIN subjects s ON s.ROWID = m.subject JOIN addresses a ON a.ROWID = m.sender
         WHERE {} GROUP BY m.ROWID ORDER BY m.date_received {} LIMIT ?",
        w.join(" AND "),
        if q.oldest { "ASC" } else { "DESC" }
    );
    let mut st = db.prepare(&sql)?;
    let out = st
        .query_map(params_from_iter(p), |r| {
            let addr: Option<String> = r.get(2)?;
            let name: Option<String> = r.get(3)?;
            let (addr, name) = (addr.unwrap_or_default(), name.unwrap_or_default());
            let from = match (name.is_empty(), addr.is_empty()) {
                (false, false) => format!("{name} <{addr}>"),
                (false, true) => name,
                _ => addr,
            };
            Ok(Msg {
                id: r.get(0)?,
                subject: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                from,
                ts: r.get::<_, Option<f64>>(4)?.unwrap_or(0.0) as i64,
                mailbox: url_mailbox(&r.get::<_, Option<String>>(5)?.unwrap_or_default()),
            })
        })?
        .collect();
    out
}

fn search(p: &Paths, q: &Q) -> Result<String, String> {
    let db = open(p)?;
    let mut all = rows(&db, q, true).map_err(|e| e.to_string())?;
    all.extend(rows(&db, q, false).map_err(|e| e.to_string())?);
    all.sort_by_key(|m| if q.oldest { m.ts } else { -m.ts }); // stable: label rows win a tie
    let mut seen = std::collections::HashSet::new();
    all.retain(|m| seen.insert(m.id));
    all.truncate(q.limit);
    Ok(all
        .iter()
        .map(|m| format!("{} | {} | {} | {} | #{}\n", fmt_local(m.ts), m.mailbox, one_line(&m.from), one_line(&m.subject), m.id))
        .collect())
}

fn one_line(s: &str) -> String {
    let s: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    if s.trim().is_empty() { "(none)".into() } else { s }
}

// ---------- read ----------

fn mailbox_url(db: &Connection, id: i64) -> Result<String, String> {
    db.query_row(
        "SELECT mb.url FROM messages m JOIN mailboxes mb ON mb.ROWID = m.mailbox WHERE m.ROWID = ? AND m.deleted = 0",
        [id],
        |r| r.get(0),
    )
    .optional()
    .map_err(|e| e.to_string())?
    .ok_or(format!("email {id} not found"))
}

fn read(p: &Paths, id: i64) -> Result<String, String> {
    let db = open(p)?;
    let url = mailbox_url(&db, id)?;
    let path = find_emlx(p, &url, id).ok_or(format!("email {id} not found on disk; open it once in Mail"))?;
    let raw = fs::read(&path).map_err(|e| format!("cannot read message file: {e}"))?;
    let (subject, from, to, cc, date, body) = parse_emlx(&raw)?;
    let (read, flagged): (bool, bool) = db
        .query_row("SELECT read, flagged FROM messages WHERE ROWID = ?", [id], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|e| e.to_string())?;
    let mut st = db.prepare("SELECT name FROM attachments WHERE message = ?").map_err(|e| e.to_string())?;
    let att: Vec<String> = st
        .query_map([id], |r| r.get::<_, Option<String>>(0))
        .and_then(|r| r.collect::<Result<Vec<_>, _>>())
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|n| one_line(&n.unwrap_or_default()))
        .collect();
    let mut o = format!("Subject: {}\nFrom: {from}\nTo: {to}\n", if subject.is_empty() { "(no subject)" } else { &subject });
    if !cc.is_empty() {
        o += &format!("Cc: {cc}\n");
    }
    o += &format!("Date: {date}\nRead: {read} | Flagged: {flagged}\n");
    if !att.is_empty() {
        o += &format!("Attachments ({}):\n", att.len());
        for n in att {
            o += &format!("  - {n}\n");
        }
    }
    Ok(format!("{o}\n{}\n", body.trim()))
}

fn id_args(args: &[String]) -> Result<Vec<i64>, String> {
    if args.is_empty() {
        return Err("command takes at least one ID".into());
    }
    args.iter().map(|a| a.parse().map_err(|_| format!("bad id: {a}"))).collect()
}

/// Every live message id, newest first. `--count` prints only how many.
fn ids(p: &Paths, args: &[String]) -> Result<String, String> {
    let count = match args {
        [] => false,
        [f] if f == "--count" => true,
        _ => return Err("ids takes only --count".into()),
    };
    let db = open(p)?;
    let mut st = db.prepare("SELECT ROWID FROM messages WHERE deleted = 0 ORDER BY date_received DESC").map_err(|e| e.to_string())?;
    let all = st.query_map([], |r| r.get::<_, i64>(0)).and_then(|r| r.collect::<Result<Vec<_>, _>>()).map_err(|e| e.to_string())?;
    Ok(if count { format!("{}\n", all.len()) } else { all.iter().map(|i| format!("{i}\n")).collect() })
}

/// `ID<TAB>date_received` per live message. Unknown ids are skipped.
fn meta(p: &Paths, ids: &[i64]) -> Result<String, String> {
    let db = open(p)?;
    let mut st = db.prepare("SELECT date_received FROM messages WHERE ROWID = ? AND deleted = 0").map_err(|e| e.to_string())?;
    let mut o = String::new();
    for &id in ids {
        if let Some(ts) = st.query_row([id], |r| r.get::<_, Option<f64>>(0)).optional().map_err(|e| e.to_string())? {
            o += &format!("{id}\t{}\n", ts.unwrap_or(0.0) as i64);
        }
    }
    Ok(o)
}

/// NUL-terminated fields, four per message: id, subject, from, body. A message whose file is
/// missing or unparsable gets empty fields, so the caller can mark it done instead of retrying.
fn bodies(p: &Paths, ids: &[i64]) -> Result<String, String> {
    let db = open(p)?;
    let mut o = String::new();
    for &id in ids {
        let (subject, from, body) = mailbox_url(&db, id)
            .ok()
            .and_then(|u| find_emlx(p, &u, id))
            .and_then(|f| fs::read(f).ok())
            .and_then(|raw| parse_emlx(&raw).ok())
            .map(|(s, f, _, _, _, b)| (s, f, b))
            .unwrap_or_default();
        for field in [id.to_string(), subject, from, body] {
            o += &field.replace('\0', "");
            o.push('\0');
        }
    }
    Ok(o)
}

/// Mailbox URLs a message sits in: its labels (Gmail INBOX etc.), then its own mailbox.
fn locate(p: &Paths, id: i64) -> Result<String, String> {
    let db = open(p)?;
    let mut st = db
        .prepare(
            "SELECT mb.url FROM labels l JOIN mailboxes mb ON mb.ROWID = l.mailbox_id WHERE l.message_id = ?1
             UNION ALL SELECT mb.url FROM messages m JOIN mailboxes mb ON mb.ROWID = m.mailbox WHERE m.ROWID = ?1",
        )
        .map_err(|e| e.to_string())?;
    let urls = st.query_map([id], |r| r.get::<_, String>(0)).and_then(|r| r.collect::<Result<Vec<_>, _>>()).map_err(|e| e.to_string())?;
    Ok(urls.iter().map(|u| format!("{u}\n")).collect())
}

fn parse_emlx(raw: &[u8]) -> Result<(String, String, String, String, String, String), String> {
    let nl = raw.iter().position(|&b| b == b'\n').ok_or("bad emlx")?;
    let n: usize = std::str::from_utf8(&raw[..nl]).map_err(|_| "bad emlx")?.trim().parse().map_err(|_| "bad emlx")?;
    let msg = &raw[nl + 1..raw.len().min(nl + 1 + n)];
    let m = mailparse::parse_mail(msg).map_err(|e| format!("cannot parse message: {e}"))?;
    use mailparse::MailHeaderMap;
    let h = |k: &str| m.headers.get_first_value(k).unwrap_or_default();
    let body = text_of(&m, "text/plain").or_else(|| text_of(&m, "text/html").map(|h| html_to_text(&h))).unwrap_or_default();
    Ok((h("Subject"), h("From"), h("To"), h("Cc"), h("Date"), body))
}

/// First non-attachment part of this MIME type, decoded.
fn text_of(m: &mailparse::ParsedMail, mime: &str) -> Option<String> {
    if m.subparts.is_empty() {
        let attached = m.get_content_disposition().disposition == mailparse::DispositionType::Attachment;
        return (m.ctype.mimetype.eq_ignore_ascii_case(mime) && !attached).then(|| m.get_body().ok()).flatten();
    }
    m.subparts.iter().find_map(|s| text_of(s, mime))
}

pub fn html_to_text(h: &str) -> String {
    let low = h.to_ascii_lowercase();
    let (mut out, mut i) = (String::new(), 0);
    while i < h.len() {
        let Some(lt) = h[i..].find('<') else { break };
        out.push_str(&h[i..i + lt]);
        i += lt;
        let Some(gt) = h[i..].find('>') else { break };
        let tag = low[i + 1..i + gt].trim();
        let closing = tag.starts_with('/');
        let name = tag.trim_start_matches('/').split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or("");
        i += gt + 1;
        match (name, closing) {
            ("style" | "script", false) => match low[i..].find(&format!("</{name}")) {
                Some(e) => i += e,
                None => break,
            },
            ("br", _) => out.push('\n'),
            ("p", true) => out.push_str("\n\n"),
            ("div" | "tr" | "li", true) => out.push('\n'),
            _ => {}
        }
    }
    let rest = &h[i.min(h.len())..];
    if !rest.contains('<') {
        out.push_str(rest);
    }
    let mut t = out;
    for (a, b) in [("&nbsp;", " "), ("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&#39;", "'"), ("&amp;", "&")] {
        t = t.replace(a, b);
    }
    while t.contains("\n\n\n") {
        t = t.replace("\n\n\n", "\n\n");
    }
    t.trim().to_string()
}

// ---------- mailboxes ----------

/// One line per mailbox: ACCOUNT-UUID/Mailbox, with "(N unread)" when --counts is given.
fn mailboxes(p: &Paths, args: &[String]) -> Result<String, String> {
    let counts = match args {
        [] => false,
        [f] if f == "--counts" => true,
        _ => return Err("mailboxes takes [--counts]".into()),
    };
    let db = open(p)?;
    let mut unread = std::collections::HashMap::new();
    if counts {
        let mut st = db
            .prepare(
                "SELECT mb_id, COUNT(*) FROM (
                   SELECT l.mailbox_id AS mb_id FROM labels l JOIN messages m ON m.ROWID = l.message_id WHERE m.read = 0 AND m.deleted = 0
                   UNION ALL SELECT m.mailbox FROM messages m WHERE m.read = 0 AND m.deleted = 0) GROUP BY mb_id",
            )
            .map_err(|e| e.to_string())?;
        for r in st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))).map_err(|e| e.to_string())? {
            let (id, n) = r.map_err(|e| e.to_string())?;
            unread.insert(id, n);
        }
    }
    let mut st = db.prepare("SELECT ROWID, url FROM mailboxes ORDER BY url").map_err(|e| e.to_string())?;
    let rows = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))).map_err(|e| e.to_string())?;
    let mut o = String::new();
    for r in rows {
        let (id, url) = r.map_err(|e| e.to_string())?;
        let url = url.unwrap_or_default();
        o += &format!("{}/{}", split_url(&url).map(|(a, _)| a).unwrap_or_else(|| "Local".into()), url_mailbox(&url));
        if counts {
            o += &format!(" ({} unread)", unread.get(&id).unwrap_or(&0));
        }
        o += "\n";
    }
    Ok(o)
}

// ---------- attach ----------

/// attach ID [--name FILE]: copy the message's attachment files into `dest`.
/// out = the saved file names, one per line (bare names inside `dest`); err = notes on skipped ones.
pub fn attach(p: &Paths, args: &[String], dest: &Path) -> (i32, String, String) {
    match attach_files(p, args, dest) {
        Ok((out, err)) => (0, out, err),
        Err(e) => (code_of(&e), String::new(), format!("amail: {e}\n")),
    }
}

fn attach_files(p: &Paths, args: &[String], dest: &Path) -> Result<(String, String), String> {
    let (id, name) = match args {
        [id] => (id, None),
        [id, f, n] if f == "--name" => (id, Some(n.as_str())),
        _ => return Err("attach takes ID [--name FILE]".into()),
    };
    let id: i64 = id.parse().map_err(|_| format!("bad id: {id}"))?;
    let db = open(p)?;
    let url = mailbox_url(&db, id)?;
    let text = |v: Value| match v {
        Value::Text(s) => s,
        Value::Integer(i) => i.to_string(),
        _ => String::new(),
    };
    let mut st = db.prepare("SELECT attachment_id, name FROM attachments WHERE message = ? ORDER BY ROWID").map_err(|e| e.to_string())?;
    let all: Vec<(String, String)> = st
        .query_map([id], |r| Ok((text(r.get(0)?), text(r.get(1)?))))
        .and_then(|r| r.collect::<Result<Vec<_>, _>>())
        .map_err(|e| e.to_string())?;
    if all.is_empty() {
        return Err(format!("email {id} has no attachments"));
    }
    let want: Vec<&(String, String)> = all.iter().filter(|(_, n)| name.is_none_or(|w| w == n)).collect();
    if want.is_empty() {
        let have: Vec<&str> = all.iter().map(|(_, n)| n.as_str()).collect();
        return Err(format!("attachment {:?} not found; available: {}", name.unwrap_or(""), have.join(", ")));
    }
    let dir = data_dir(p, &url)
        .and_then(|d| shard_dirs(&d, 0).into_iter().map(|s| s.join("Attachments").join(id.to_string())).find(|a| a.is_dir()))
        .ok_or(format!("attachment files for email {id} not on disk; open it once in Mail"))?;
    fs::create_dir_all(dest).map_err(|e| format!("cannot create {}: {e}", dest.display()))?;
    let (mut saved, mut skipped) = (Vec::new(), String::new());
    for (aid, n) in want {
        // attachment_id comes from the database; it must name one directory under Attachments/<id>.
        let src = (!aid.is_empty() && aid != "." && aid != ".." && !aid.contains('/')).then(|| first_file(&dir.join(aid))).flatten();
        let Some(src) = src else {
            skipped += &format!("amail: skipped {} (not on disk)\n", one_line(n));
            continue;
        };
        let fname = src.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
        let (to, _) = copy_new(&src, dest, &format!("{id}_{fname}")).map_err(|e| format!("cannot save {fname}: {e}"))?;
        saved.push(to.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default());
    }
    if saved.is_empty() {
        return Err(format!("no attachment files on disk for email {id}; open it once in Mail"));
    }
    Ok((saved.join("\n"), skipped))
}

/// First regular file (not a symlink, not hidden) in `d`, by name.
fn first_file(d: &Path) -> Option<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(d)
        .ok()?
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.') && e.path().symlink_metadata().is_ok_and(|m| m.is_file()))
        .map(|e| e.path())
        .collect();
    v.sort();
    v.into_iter().next()
}

/// Copy `src` into `dir` as `name`, or `stem_N.ext` when taken. Mode 0600. Never overwrites and
/// never follows a symlink, at either end.
pub fn copy_new(src: &Path, dir: &Path, name: &str) -> std::io::Result<(PathBuf, u64)> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut from = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(src)?;
    if !from.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    };
    let mut n = 0u32;
    loop {
        let to = if n == 0 { dir.join(name) } else { dir.join(format!("{stem}_{n}{ext}")) };
        match fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&to) {
            Ok(mut f) => return Ok((to, std::io::copy(&mut from, &mut f)?)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e),
        }
    }
}

// ---------- on-disk locations ----------

fn data_dir(p: &Paths, url: &str) -> Option<PathBuf> {
    let (acct, segs) = split_url(url)?;
    let mut d = p.mail_dir.join(acct);
    for s in segs {
        d.push(format!("{}.mbox", pct_decode(&s)));
    }
    Some(d.join(internal_uuid(&p.mail_dir)?).join("Data"))
}

fn find_emlx(p: &Paths, url: &str, id: i64) -> Option<PathBuf> {
    shard_dirs(&data_dir(p, url)?, 0).into_iter().find_map(|s| {
        [format!("{id}.emlx"), format!("{id}.partial.emlx")].iter().map(|n| s.join("Messages").join(n)).find(|f| f.is_file())
    })
}

/// "imap://ACCT-UUID/a/b" -> ("ACCT-UUID", ["a", "b"])
fn split_url(url: &str) -> Option<(String, Vec<String>)> {
    let rest = url.split_once("://")?.1;
    let (acct, path) = rest.split_once('/')?;
    (!acct.is_empty() && acct.chars().all(|c| c.is_ascii_hexdigit() || c == '-') && !path.is_empty())
        .then(|| (acct.to_string(), path.split('/').map(String::from).collect()))
}

fn url_mailbox(url: &str) -> String {
    pct_decode(url.rsplit('/').next().unwrap_or(""))
}

fn is_uuid(s: &str) -> bool {
    s.len() >= 9 && s.as_bytes()[8] == b'-' && s[..8].chars().all(|c| c.is_ascii_hexdigit())
}

fn subdirs(d: &Path) -> Vec<(String, PathBuf)> {
    let mut v: Vec<_> = fs::read_dir(d)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect();
    v.sort();
    v
}

/// The store UUID directory that sits under every account's .mbox.
fn internal_uuid(mail_dir: &Path) -> Option<String> {
    for (_, ad) in subdirs(mail_dir).into_iter().filter(|(n, _)| is_uuid(n)) {
        for (_, md) in subdirs(&ad).into_iter().filter(|(n, _)| n.ends_with(".mbox")) {
            if let Some((u, _)) = subdirs(&md).into_iter().find(|(n, _)| is_uuid(n)) {
                return Some(u);
            }
        }
    }
    None
}

/// Data/, Data/X/, Data/X/Y/ ... (numeric dirs only, no fixed ranges).
fn shard_dirs(d: &Path, depth: usize) -> Vec<PathBuf> {
    let mut out = vec![d.to_path_buf()];
    if depth < 4 {
        for (n, p) in subdirs(d) {
            if n.chars().all(|c| c.is_ascii_digit()) {
                out.extend(shard_dirs(&p, depth + 1));
            }
        }
    }
    out
}

// ---------- small helpers ----------

fn pct_encode(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let (mut o, mut i) = (Vec::new(), 0);
    while i < b.len() {
        match b.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(v) if b[i] == b'%' => {
                o.push(v);
                i += 3;
            }
            _ => {
                o.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&o).into_owned()
}

/// YYYY-MM-DD in local time: start of day, or its last second.
fn day(s: &str, end: bool) -> Result<i64, String> {
    let bad = || format!("bad date: {s} (want YYYY-MM-DD)");
    let n: Vec<i32> = s.split('-').map(|p| p.parse().map_err(|_| bad())).collect::<Result<_, _>>()?;
    let [y, m, d] = n[..] else { return Err(bad()) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    (tm.tm_year, tm.tm_mon, tm.tm_mday, tm.tm_isdst) = (y - 1900, m - 1, d, -1);
    if end {
        (tm.tm_hour, tm.tm_min, tm.tm_sec) = (23, 59, 59);
    }
    let t = unsafe { libc::mktime(&mut tm) };
    if t == -1 || tm.tm_mday != d || tm.tm_mon != m - 1 { Err(bad()) } else { Ok(t as i64) }
}

fn fmt_local(ts: i64) -> String {
    if ts == 0 {
        return "-".into();
    }
    let t = ts as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    format!("{:04}-{:02}-{:02} {:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACCT_G: &str = "AAAAAAAA-0000-0000-0000-000000000001"; // Gmail-style: labels
    const ACCT_I: &str = "BBBBBBBB-0000-0000-0000-000000000002"; // direct mailboxes
    const STORE: &str = "CCCCCCCC-0000-0000-0000-000000000003";

    fn t(date: &str) -> i64 {
        day(date, false).unwrap() + 3600
    }

    /// Made-up data only. Layout mirrors the real Envelope Index tables the reader touches.
    fn fixture() -> (tempfile::TempDir, Paths) {
        let dir = tempfile::tempdir().unwrap();
        let mail = dir.path().join("V10");
        fs::create_dir_all(mail.join("MailData")).unwrap();
        let p = Paths::under(mail);
        let db = Connection::open(&p.index_db).unwrap();
        db.execute_batch(
            "CREATE TABLE messages (ROWID INTEGER PRIMARY KEY, subject INTEGER, subject_prefix TEXT, sender INTEGER,
               mailbox INTEGER, date_received INTEGER, read INTEGER, flagged INTEGER, deleted INTEGER);
             CREATE TABLE subjects (ROWID INTEGER PRIMARY KEY, subject TEXT);
             CREATE TABLE addresses (ROWID INTEGER PRIMARY KEY, address TEXT, comment TEXT);
             CREATE TABLE mailboxes (ROWID INTEGER PRIMARY KEY, url TEXT);
             CREATE TABLE labels (message_id INTEGER, mailbox_id INTEGER);
             CREATE TABLE attachments (ROWID INTEGER PRIMARY KEY, message INTEGER, attachment_id TEXT, name TEXT);",
        )
        .unwrap();
        for (i, u) in [
            format!("imap://{ACCT_G}/%5BGmail%5D/All%20Mail"),
            format!("imap://{ACCT_G}/INBOX"),
            format!("imap://{ACCT_I}/INBOX"),
            format!("imap://{ACCT_I}/Archive"),
        ]
        .iter()
        .enumerate()
        {
            db.execute("INSERT INTO mailboxes VALUES (?, ?)", (i as i64 + 1, u)).unwrap();
        }
        db.execute_batch(
            "INSERT INTO addresses VALUES (1, 'ann@example.test', 'Ann Example'), (2, 'bob@example.test', NULL);
             INSERT INTO subjects VALUES (1,'Label one'),(2,'Direct two'),(3,'Pipe | in subject'),(4,'Gone four'),(5,'Archive five'),(6,'100% sure'),(7,'Plain six');",
        )
        .unwrap();
        // id, subject, mailbox, date, read, deleted
        let msgs = [
            (1, 1, 1, t("2025-11-10"), 0, 0), // Gmail: All Mail + INBOX label
            (2, 2, 3, t("2025-11-20"), 1, 0), // direct INBOX
            (3, 3, 3, t("2025-12-01"), 0, 0), // pipe in subject
            (4, 4, 3, t("2025-12-02"), 0, 1), // deleted
            (5, 5, 4, t("2025-11-25"), 0, 0), // Archive
            (6, 6, 3, t("2025-11-26"), 0, 0), // literal percent
            (7, 7, 3, t("2025-11-27"), 0, 0), // no .emlx
        ];
        for (id, s, mb, d, rd, del) in msgs {
            db.execute(
                "INSERT INTO messages VALUES (?, ?, NULL, ?, ?, ?, ?, 0, ?)",
                (id, s, if id == 2 { 2 } else { 1 }, mb, d, rd, del),
            )
            .unwrap();
        }
        db.execute("INSERT INTO labels VALUES (1, 2)", ()).unwrap();
        db.execute("INSERT INTO attachments VALUES (1, 2, 'a1', 'plan.pdf')", ()).unwrap();
        (dir, p)
    }

    fn lines(p: &Paths, cmd: &str, a: &[&str]) -> Vec<String> {
        let a: Vec<String> = a.iter().map(|s| s.to_string()).collect();
        let (code, out, err) = run(cmd, &a, p);
        assert_eq!(code, 0, "{err}");
        out.lines().map(String::from).collect()
    }
    fn ids(l: &[String]) -> Vec<&str> {
        l.iter().map(|x| x.rsplit(" | #").next().unwrap()).collect()
    }

    #[test]
    fn label_join_and_direct_mailbox_both_found_deleted_hidden() {
        let (_d, p) = fixture();
        let l = lines(&p, "list", &["--oldest", "--limit", "20"]);
        // 1 via label, 2/3/6/7 direct INBOX; 4 is deleted; 5 is Archive
        assert_eq!(ids(&l), ["1", "2", "6", "7", "3"]);
        assert!(l[0].contains(" | INBOX | Ann Example <ann@example.test> | Label one | #1"));
    }

    #[test]
    fn pipe_in_subject_keeps_id_last() {
        let (_d, p) = fixture();
        let l = lines(&p, "search", &["Pipe"]);
        assert_eq!(l.len(), 1);
        assert!(l[0].ends_with(" | Pipe | in subject | #3"));
    }

    #[test]
    fn filters_unread_since_until_mailbox_limit() {
        let (_d, p) = fixture();
        assert_eq!(ids(&lines(&p, "list", &["--unread", "--oldest", "--limit", "20"])), ["1", "6", "7", "3"]);
        assert_eq!(ids(&lines(&p, "list", &["--since", "2025-11-15", "--until", "2025-11-26", "--oldest"])), ["2", "6"]);
        assert_eq!(ids(&lines(&p, "list", &["--mailbox", "Archive"])), ["5"]);
        assert_eq!(ids(&lines(&p, "list", &["--limit", "2"])), ["3", "7"]);
        assert_eq!(ids(&lines(&p, "list", &["--mailbox", "*", "--account", ACCT_I, "--oldest", "--limit", "20"])), ["2", "5", "6", "7", "3"]);
    }

    #[test]
    fn search_by_sender_and_literal_percent() {
        let (_d, p) = fixture();
        assert_eq!(ids(&lines(&p, "search", &["Ann Example", "--oldest", "--limit", "20"])), ["1", "6", "7", "3"]);
        assert_eq!(ids(&lines(&p, "search", &["bob@"])), ["2"]);
        assert_eq!(ids(&lines(&p, "search", &["100%"])), ["6"]);
        assert!(lines(&p, "search", &["nothing-matches-this"]).is_empty());
    }

    #[test]
    fn bad_arguments_exit_2() {
        let (_d, p) = fixture();
        for a in [&["--body"][..], &["--limit", "x"], &["--since", "2025-02-31"], &["--nope"], &["--limit"]] {
            let a: Vec<String> = a.iter().map(|s| s.to_string()).collect();
            assert_eq!(run("list", &a, &p).0, 2, "{a:?}");
        }
        assert_eq!(run("search", &[], &p).0, 2);
        assert_eq!(run("read", &["x".into()], &p).0, 2);
        assert_eq!(run("send", &[], &p).0, 2);
    }

    #[test]
    fn missing_database_is_an_error_not_a_panic() {
        let p = Paths::under("/nonexistent/V10".into());
        let (code, _, err) = run("list", &[], &p);
        assert_eq!(code, 1);
        assert!(err.contains("cannot open Envelope Index"));
    }

    fn emlx(rfc: &str) -> Vec<u8> {
        format!("{}\n{rfc}\n<?xml version=\"1.0\"?><plist/>", rfc.len()).into_bytes()
    }
    fn put(p: &Paths, shard: &str, name: &str, rfc: &str) {
        let d = p.mail_dir.join(ACCT_I).join("INBOX.mbox").join(STORE).join("Data").join(shard).join("Messages");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join(name), emlx(rfc)).unwrap();
    }

    #[test]
    fn read_plain_html_fallback_partial_and_missing() {
        let (_d, p) = fixture();
        put(&p, "1/2", "2.emlx", "Subject: =?UTF-8?B?Q2Fmw6k=?=\r\nFrom: Ann <ann@example.test>\r\nTo: me@example.test\r\nDate: Mon, 20 Nov 2025 10:00:00 +1030\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\nCaf=C3=A9 body\r\n");
        let (code, out, err) = run("read", &["2".into()], &p);
        assert_eq!(code, 0, "{err}");
        assert!(out.starts_with("Subject: Café\nFrom: Ann <ann@example.test>\nTo: me@example.test\nDate: Mon, 20 Nov 2025 10:00:00 +1030\nRead: true | Flagged: false\nAttachments (1):\n  - plan.pdf\n\nCafé body\n"), "{out}");

        put(&p, "0", "3.partial.emlx", "Subject: H\r\nFrom: a@example.test\r\nContent-Type: multipart/alternative; boundary=\"b1\"\r\n\r\n--b1\r\nContent-Type: text/html\r\n\r\n<style>x{}</style><p>Hello &amp; <b>bye</b></p><div>two</div>\r\n--b1--\r\n");
        let (code, out, _) = run("read", &["3".into()], &p);
        assert_eq!(code, 0);
        assert!(out.ends_with("\nHello & bye\n\ntwo\n"), "{out:?}");

        let (code, _, err) = run("read", &["7".into()], &p);
        assert_eq!((code, err.contains("not found on disk")), (1, true));
        assert!(run("read", &["4".into()], &p).2.contains("not found")); // deleted row
        assert!(run("read", &["99".into()], &p).2.contains("not found"));
    }

    #[test]
    fn attach_copies_files_names_them_by_id_and_never_overwrites() {
        let (_d, p) = fixture();
        let dir = p.mail_dir.join(ACCT_I).join("INBOX.mbox").join(STORE).join("Data/1/2/Attachments/2");
        fs::create_dir_all(dir.join("a1")).unwrap();
        fs::write(dir.join("a1/plan.pdf"), b"pdf-bytes").unwrap();
        fs::write(dir.join("a1/.hidden"), b"no").unwrap();
        let out = tempfile::tempdir().unwrap();
        let a = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (code, saved, err) = attach(&p, &a(&["2"]), out.path());
        assert_eq!((code, saved.as_str(), err.as_str()), (0, "2_plan.pdf", ""));
        assert_eq!(fs::read(out.path().join("2_plan.pdf")).unwrap(), b"pdf-bytes");
        assert_eq!(attach(&p, &a(&["2", "--name", "plan.pdf"]), out.path()).1, "2_plan_1.pdf");

        let (code, _, err) = attach(&p, &a(&["2", "--name", "nope.pdf"]), out.path());
        assert_eq!(code, 1);
        assert!(err.contains("not found; available: plan.pdf"), "{err}");
        assert!(attach(&p, &a(&["5"]), out.path()).2.contains("has no attachments"));
        assert!(attach(&p, &a(&["99"]), out.path()).2.contains("email 99 not found"));
        for bad in [&[][..], &["x"], &["2", "--name"], &["2", "extra"]] {
            assert_eq!(attach(&p, &a(bad), out.path()).0, 2, "{bad:?}");
        }
    }

    #[test]
    fn attach_skips_missing_unsafe_and_symlinked_files() {
        let (_d, p) = fixture();
        let db = Connection::open(&p.index_db).unwrap();
        db.execute_batch("INSERT INTO attachments VALUES (2, 2, 'a2', 'gone.pdf'), (3, 2, '../a1', 'esc.pdf'), (4, 2, 'a4', 'link.pdf');").unwrap();
        let dir = p.mail_dir.join(ACCT_I).join("INBOX.mbox").join(STORE).join("Data/1/2/Attachments/2");
        let out = tempfile::tempdir().unwrap();
        let a = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // nothing on disk at all
        assert!(attach(&p, &a(&["2"]), out.path()).2.contains("not on disk"));
        fs::create_dir_all(dir.join("a1")).unwrap();
        fs::write(dir.join("a1/plan.pdf"), b"ok").unwrap();
        fs::create_dir_all(dir.join("a4")).unwrap();
        std::os::unix::fs::symlink("/etc/hosts", dir.join("a4/link.pdf")).unwrap();
        let (code, saved, err) = attach(&p, &a(&["2"]), out.path());
        assert_eq!((code, saved.as_str()), (0, "2_plan.pdf"));
        for n in ["gone.pdf", "esc.pdf", "link.pdf"] {
            assert!(err.contains(&format!("skipped {n}")), "{err}");
        }
        assert_eq!(fs::read_dir(out.path()).unwrap().count(), 1);
    }

    #[test]
    fn mailboxes_lists_every_mailbox_with_unread_counts() {
        let (_d, p) = fixture();
        let l = lines(&p, "mailboxes", &[]);
        assert_eq!(l, [format!("{ACCT_G}/All Mail"), format!("{ACCT_G}/INBOX"), format!("{ACCT_I}/Archive"), format!("{ACCT_I}/INBOX")]);
        let l = lines(&p, "mailboxes", &["--counts"]);
        assert_eq!(l[1], format!("{ACCT_G}/INBOX (1 unread)")); // Gmail INBOX is a label
        assert_eq!(l[3], format!("{ACCT_I}/INBOX (3 unread)")); // msg 4 is deleted, 2 is read
        assert_eq!(run("mailboxes", &["x".into()], &p).0, 2);
    }

    #[test]
    fn ids_meta_bodies_locate_read_only_live_messages() {
        let (_d, p) = fixture();
        put(&p, "1/2", "2.emlx", "Subject: Two\r\nFrom: Ann <ann@example.test>\r\nContent-Type: text/plain\r\n\r\nbody\0two\r\n");
        assert_eq!(lines(&p, "ids", &[]), ["3", "7", "6", "5", "2", "1"]); // newest first, deleted 4 gone
        assert_eq!(lines(&p, "ids", &["--count"]), ["6"]);
        assert_eq!(run("ids", &["x".into()], &p).0, 2);
        assert_eq!(lines(&p, "meta", &["2", "4", "99"]), [format!("2\t{}", t("2025-11-20"))]);
        let (code, out, _) = run("bodies", &["2".into(), "7".into()], &p);
        let f: Vec<&str> = out.split('\0').collect();
        assert_eq!((code, &f[..4], &f[4..]), (0, &["2", "Two", "Ann <ann@example.test>", "bodytwo\r\n"][..], &["7", "", "", "", ""][..])); // 7 has no file
        assert_eq!(lines(&p, "locate", &["1"]), [format!("imap://{ACCT_G}/INBOX"), format!("imap://{ACCT_G}/%5BGmail%5D/All%20Mail")]);
        assert_eq!(run("locate", &["1".into(), "2".into()], &p).0, 2);
        assert_eq!(run("meta", &[], &p).0, 2);
    }

    #[test]
    fn html_and_helpers() {
        assert_eq!(html_to_text("a<br>b<script>x<1</script>c &lt;d&gt; &amp;lt;"), "a\nbc <d> &lt;");
        assert_eq!(pct_decode(&pct_encode("[Gmail] x/é")), "[Gmail] x/é");
        assert_eq!(url_mailbox("imap://A/%5BGmail%5D/All%20Mail"), "All Mail");
        assert_eq!(fmt_local(day("2025-11-15", false).unwrap()), "2025-11-15 00:00");
        assert_eq!(fmt_local(day("2025-11-15", true).unwrap()), "2025-11-15 23:59");
        assert!(day("2025-13-01", false).is_err());
        assert!(is_uuid(STORE) && !is_uuid("Data"));
    }
}
