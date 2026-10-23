//! amail: read-only Apple Mail reader. One binary, two roles.
//!
//! Shell role: launch Amail.app through LaunchServices and relay its answer. The app, not Terminal,
//! is then the process macOS checks for Full Disk Access.
//! Bundle role (running from inside Amail.app): read in-process. Allowlist: search, list, read, attach, mailboxes, ids, meta, bodies, locate.
//! The app never sends, deletes, moves or writes mail, and never runs another program. `attach` copies
//! files only into the run dir; the shell role then copies them to the caller's --to directory.
mod mail;

use mail::{Paths, USAGE};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const ALLOWED: [&str; 9] = ["search", "list", "read", "attach", "mailboxes", "ids", "meta", "bodies", "locate"];
const APP_WAIT: Duration = Duration::from_secs(30);

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let in_bundle = std::env::current_exe().map(|e| e.to_string_lossy().contains(".app/Contents/MacOS/")).unwrap_or(false);
    let code = match std::env::var_os("HOME").map(PathBuf::from) {
        None => fail("HOME is not set"),
        Some(home) if in_bundle => bundle(&home, &args),
        Some(home) => shell(&home, &args),
    };
    std::process::exit(code);
}

fn fail(m: &str) -> i32 {
    eprintln!("amail: {m}");
    1
}

fn state_dir(home: &Path) -> PathBuf {
    home.join(".mcp-apple-mail")
}

// ---------- bundle role ----------

fn bundle(home: &Path, a: &[String]) -> i32 {
    // Fixed paths: nothing from the environment can redirect what the app reads.
    match serve(&state_dir(home), &Paths::real(home), a) {
        Ok(()) => 0,
        Err(e) => fail(&e),
    }
}

/// a = [run dir, command, args...]. Answer goes to <dir>/out, <dir>/err, then <dir>/code.
fn serve(state: &Path, paths: &Paths, a: &[String]) -> Result<(), String> {
    let dir = check_run_dir(state, a.first().ok_or("no run dir")?)?;
    let (code, out, err) = match a.get(1).map(String::as_str) {
        Some("attach") => mail::attach(paths, &a[2..], &dir.join("files")),
        Some(c) if ALLOWED.contains(&c) => mail::run(c, &a[2..], paths),
        c => (2, String::new(), format!("amail: command not allowed: {}\n", c.unwrap_or(""))),
    };
    for (name, body) in [("out", out), ("err", err), ("code", format!("{code}\n"))] {
        create_new(&dir.join(name)).and_then(|mut f| f.write_all(body.as_bytes())).map_err(|e| format!("cannot write {name}: {e}"))?;
    }
    Ok(())
}

fn create_new(p: &Path) -> std::io::Result<File> {
    OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(p)
}

/// The run dir must be a direct child of <state>/run, a real directory (no symlink), owned by us,
/// with no group or other permission bits. The same holds for <state>/run itself.
fn check_run_dir(state: &Path, dir: &str) -> Result<PathBuf, String> {
    let (run, d) = (state.join("run"), PathBuf::from(dir));
    if d.parent() != Some(run.as_path()) || d.file_name().is_none() {
        return Err("run dir must be a direct child of the state run dir".into());
    }
    let me = unsafe { libc::geteuid() };
    for p in [&run, &d] {
        let m = fs::symlink_metadata(p).map_err(|e| format!("run dir {}: {e}", p.display()))?;
        if !m.is_dir() || m.uid() != me || m.mode() & 0o077 != 0 {
            return Err(format!("run dir {} must be a real directory, owned by you, mode 0700", p.display()));
        }
    }
    Ok(d)
}

// ---------- shell role ----------

fn shell(home: &Path, a: &[String]) -> i32 {
    if !a.first().is_some_and(|c| ALLOWED.contains(&c.as_str())) {
        eprintln!("{USAGE}");
        return 2;
    }
    let mut a = a.to_vec();
    let to = if a[0] == "attach" {
        match take_to(&mut a) {
            Ok(d) => Some(d),
            Err(e) => return fail(&e),
        }
    } else {
        None
    };
    if std::env::var_os("AMAIL_DIRECT").is_none() {
        if let Some(app) = find_app(home) {
            return via_app(&state_dir(home), &app, &a, to.as_deref());
        }
    }
    match to {
        Some(to) => {
            let (code, out, err) = mail::attach(&Paths::from_env(home), &a[1..], &to);
            if code == 0 { deliver(out.as_bytes(), err.as_bytes(), None, &to) } else { emit(out.as_bytes(), err.as_bytes()); code }
        }
        None => {
            let (code, out, err) = mail::run(&a[0], &a[1..], &Paths::from_env(home));
            emit(out.as_bytes(), err.as_bytes());
            code
        }
    }
}

/// Removes `--to DIR` from an attach command line. Default: <tmp>/mail-attachments.
fn take_to(a: &mut Vec<String>) -> Result<PathBuf, String> {
    match a.iter().position(|x| x == "--to") {
        Some(i) if i + 1 < a.len() => {
            let d = a.remove(i + 1);
            a.remove(i);
            Ok(PathBuf::from(d))
        }
        Some(_) => Err("bad flag: --to needs a value".into()),
        None => Ok(std::env::temp_dir().join("mail-attachments")),
    }
}

/// Print the app's notes, then each saved file. `from` is where the app left the files (its run dir);
/// None means they are already in `to`. Names come from the app's answer, so each must be a bare name.
fn deliver(out: &[u8], err: &[u8], from: Option<&Path>, to: &Path) -> i32 {
    let _ = std::io::stderr().write_all(err);
    let mut code = 0;
    for n in String::from_utf8_lossy(out).lines() {
        if Path::new(n).file_name().is_none_or(|f| f != n) {
            code = fail(&format!("bad file name in answer: {n}"));
            continue;
        }
        let saved = match from {
            Some(f) => mail::copy_new(&f.join(n), to, n),
            None => fs::metadata(to.join(n)).map(|m| (to.join(n), m.len())),
        };
        match saved {
            Ok((p, len)) => println!("Saved: {} ({len} bytes)", p.display()),
            Err(e) => code = fail(&format!("cannot save {n}: {e}")),
        }
    }
    code
}

/// ~/Applications first, then beside this binary.
fn find_app(home: &Path) -> Option<PathBuf> {
    let beside = std::env::current_exe().ok()?.parent()?.join("Amail.app");
    [home.join("Applications/Amail.app"), beside].into_iter().find(|p| p.join("Contents/MacOS/amail").is_file())
}

fn emit(out: &[u8], err: &[u8]) {
    let _ = std::io::stdout().write_all(out);
    let _ = std::io::stderr().write_all(err);
    let _ = std::io::stdout().flush();
}

fn via_app(state: &Path, app: &Path, a: &[String], to: Option<&Path>) -> i32 {
    let dir = match new_run_dir(state) {
        Ok(d) => d,
        Err(e) => return fail(&e),
    };
    let (code, out, err) = ask_app(&dir, app, a);
    let code = match to {
        Some(to) if code == 0 => match fs::create_dir_all(to) {
            Ok(()) => deliver(&out, &err, Some(&dir.join("files")), to),
            Err(e) => fail(&format!("cannot create {}: {e}", to.display())),
        },
        _ => {
            emit(&out, &err);
            code
        }
    };
    let _ = fs::remove_dir_all(&dir);
    code
}

fn new_run_dir(state: &Path) -> Result<PathBuf, String> {
    let mut id = [0u8; 16];
    File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut id)).map_err(|e| format!("no random: {e}"))?;
    let run = state.join("run");
    let mk = |p: &Path| DirBuilder::new().recursive(true).mode(0o700).create(p).map_err(|e| format!("cannot create {}: {e}", p.display()));
    mk(&run)?;
    let d = run.join(id.iter().map(|b| format!("{b:02x}")).collect::<String>());
    DirBuilder::new().mode(0o700).create(&d).map_err(|e| format!("cannot create {}: {e}", d.display()))?;
    check_run_dir(state, d.to_str().ok_or("run dir is not UTF-8")?)
}

/// (exit code, stdout, stderr) as the app wrote them.
fn ask_app(dir: &Path, app: &Path, a: &[String]) -> (i32, Vec<u8>, Vec<u8>) {
    let mut child = match Command::new("/usr/bin/open")
        .args(["-W", "-n", "-a"])
        .arg(app)
        .arg("--args")
        .arg(dir)
        .args(a)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return (fail(&format!("cannot run open: {e}")), vec![], vec![]),
    };
    let start = Instant::now();
    let code = loop {
        // `code` is written last; an empty file means the app is mid-write.
        if let Some(c) = fs::read_to_string(dir.join("code")).ok().and_then(|s| s.trim().parse::<i32>().ok()) {
            break c;
        }
        if start.elapsed() > APP_WAIT || matches!(child.try_wait(), Ok(Some(_)) if !dir.join("code").exists()) {
            let _ = child.kill();
            return (fail(&format!("{} gave no answer (not signed, blocked, or crashed)", app.display())), vec![], vec![]);
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    (code, fs::read(dir.join("out")).unwrap_or_default(), fs::read(dir.join("err")).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    struct Env {
        _t: tempfile::TempDir,
        state: PathBuf,
        dir: PathBuf,
        paths: Paths,
    }

    fn env() -> Env {
        let t = tempfile::tempdir().unwrap();
        let state = t.path().join("state");
        let dir = new_run_dir(&state).unwrap();
        let paths = Paths { mail_dir: t.path().join("none"), index_db: t.path().join("none/Envelope Index") };
        Env { state, dir, paths, _t: t }
    }
    fn args(e: &Env, rest: &[&str]) -> Vec<String> {
        std::iter::once(e.dir.to_str().unwrap().to_string()).chain(rest.iter().map(|s| s.to_string())).collect()
    }
    fn file(e: &Env, n: &str) -> String {
        fs::read_to_string(e.dir.join(n)).unwrap()
    }

    #[test]
    fn serves_allowed_command_and_writes_code_last() {
        let e = env();
        serve(&e.state, &e.paths, &args(&e, &["list"])).unwrap();
        assert_eq!(file(&e, "code"), "1\n"); // no database: error, not a crash
        assert!(file(&e, "err").contains("cannot open Envelope Index"));
        assert_eq!(file(&e, "out"), "");
        assert_eq!(fs::metadata(e.dir.join("out")).unwrap().mode() & 0o777, 0o600);
    }

    #[test]
    fn refuses_other_commands() {
        for c in ["send", "compose", "move", "delete", "archive", "sh", ""] {
            let e = env();
            serve(&e.state, &e.paths, &args(&e, &[c, "x"])).unwrap();
            assert_eq!(file(&e, "code"), "2\n", "{c}");
            assert!(file(&e, "err").contains("not allowed"));
        }
        let e = env();
        serve(&e.state, &e.paths, &args(&e, &[])).unwrap(); // no command at all
        assert_eq!(file(&e, "code"), "2\n");
    }

    #[test]
    fn refuses_bad_run_dirs() {
        let e = env();
        let run = e.state.join("run");
        let s = |p: &Path| p.to_str().unwrap().to_string();
        // parent dir, dot-dot, outside, the run dir itself, relative
        for bad in [s(&e.state), s(&run.join("..")), s(&run.join("../x")), s(&run), s(&e.dir.join("..").join("..")), "run/abc".into(), s(&e.state.join("other/abc"))] {
            assert!(serve(&e.state, &e.paths, &[bad.clone(), "list".into()]).is_err(), "{bad}");
        }
        // symlink to a good directory
        let link = run.join("link");
        symlink(&e.dir, &link).unwrap();
        assert!(serve(&e.state, &e.paths, &[s(&link), "list".into()]).is_err());
        // loose mode
        let loose = run.join("loose");
        DirBuilder::new().mode(0o755).create(&loose).unwrap();
        assert!(serve(&e.state, &e.paths, &[s(&loose), "list".into()]).is_err());
        fs::set_permissions(&loose, fs::Permissions::from_mode(0o770)).unwrap();
        assert!(check_run_dir(&e.state, &s(&loose)).is_err());
        // missing dir
        assert!(check_run_dir(&e.state, &s(&run.join("nope"))).is_err());
        // loose state/run dir
        fs::set_permissions(&run, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(check_run_dir(&e.state, &s(&e.dir)).is_err());
        assert!(fs::read_dir(&e.dir).unwrap().next().is_none()); // nothing written by any refusal
    }

    #[test]
    fn existing_answer_files_are_never_overwritten() {
        let e = env();
        symlink("/nonexistent/target", e.dir.join("out")).unwrap();
        assert!(serve(&e.state, &e.paths, &args(&e, &["list"])).is_err());
        assert!(!Path::new("/nonexistent/target").exists());
    }

    #[test]
    fn take_to_strips_the_flag_and_deliver_never_overwrites() {
        let mut a: Vec<String> = ["attach", "5", "--to", "/x/y", "--name", "f"].iter().map(|s| s.to_string()).collect();
        assert_eq!(take_to(&mut a).unwrap(), PathBuf::from("/x/y"));
        assert_eq!(a, ["attach", "5", "--name", "f"]);
        assert!(take_to(&mut vec!["attach".into(), "--to".into()]).is_err());
        assert!(take_to(&mut vec!["attach".into(), "5".into()]).unwrap().ends_with("mail-attachments"));

        let t = tempfile::tempdir().unwrap();
        let (from, to) = (t.path().join("from"), t.path().join("to"));
        fs::create_dir_all(&from).unwrap();
        fs::create_dir_all(&to).unwrap();
        fs::write(from.join("5_a.pdf"), b"one").unwrap();
        fs::write(to.join("5_a.pdf"), b"keep").unwrap();
        assert_eq!(deliver(b"5_a.pdf", b"", Some(&from), &to), 0);
        assert_eq!(fs::read(to.join("5_a.pdf")).unwrap(), b"keep");
        assert_eq!(fs::read(to.join("5_a_1.pdf")).unwrap(), b"one");
        // a name that climbs out of the directory is refused
        assert_eq!(deliver(b"../from/5_a.pdf", b"", Some(&from), &to), 1);
        assert!(!to.join("5_a_2.pdf").exists());
    }

    #[test]
    fn shell_rejects_unknown_command_without_launching() {
        assert_eq!(shell(Path::new("/nonexistent"), &["send".into()]), 2);
        assert_eq!(shell(Path::new("/nonexistent"), &[]), 2);
    }
}
