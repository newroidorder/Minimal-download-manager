//! The yt-dlp program: finding it, keeping it up to date and starting it safely.

use crate::http::Headers;
use crate::settings::Proxy;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime};
use tokio::io::AsyncWriteExt;
use tokio::process::{Child, Command};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const UPDATE_TIMEOUT: Duration = Duration::from_secs(60);
/// Sites change often and an old yt-dlp stops working with them.
const UPDATE_EVERY: Duration = Duration::from_secs(3 * 24 * 3600);

/// Our own copy of yt-dlp, kept up to date with its verified self-update. It is
/// copied from the one installed on the PC, which is left alone; ffmpeg and the
/// JavaScript runtime YouTube needs come with that installation.
pub async fn tool(home: &Path) -> Result<PathBuf, String> {
    static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = ONE_AT_A_TIME.lock().await;
    let own = home.join("tools").join("yt-dlp.exe");
    if !own.exists() {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let installed = std::env::split_paths(&path).map(|d| d.join("yt-dlp.exe")).find(|p| p.is_file()).ok_or("no-tool")?;
        std::fs::create_dir_all(home.join("tools")).map_err(|e| e.to_string())?;
        let tmp = own.with_extension("tmp");
        std::fs::copy(installed, &tmp).and_then(|_| std::fs::rename(&tmp, &own)).map_err(|e| e.to_string())?;
    }
    let age = std::fs::metadata(&own).and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok());
    if age.is_some_and(|a| a > UPDATE_EVERY) {
        let run = hidden(&own).args(["--ignore-config", "-U"]).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true).status();
        if tokio::time::timeout(UPDATE_TIMEOUT, run).await.is_ok_and(|r| r.is_ok_and(|s| s.success())) {
            // Already the newest version: look again in a few days.
            let _ = std::fs::File::options().write(true).open(&own).and_then(|f| f.set_modified(SystemTime::now()));
        }
    }
    Ok(own)
}

fn hidden(exe: &Path) -> Command {
    let mut c = Command::new(exe);
    #[cfg(windows)]
    c.creation_flags(CREATE_NO_WINDOW);
    c.stdin(Stdio::null());
    c
}

/// Quotes a value for yt-dlp's configuration, which is read with shell rules.
/// Cookies and addresses come from web pages: unquoted, they could add options.
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r#"'"'"'"#))
}

/// Options that may hold secrets (cookies, proxy password). They go through
/// stdin: never on disk, never on a command line other programs can read.
pub(super) fn secret_config(headers: &Headers, proxy: &Proxy) -> String {
    let mut out = String::new();
    for (k, v) in headers.iter().filter(|(k, v)| !k.contains(':') && !v.contains(['\r', '\n', '\0'])) {
        out.push_str(&format!("--add-headers {}\n", quote(&format!("{k}:{v}"))));
    }
    // "system" and "pac": yt-dlp reads the Windows proxy settings by itself.
    // shortcut: a PAC script typed into Options isn't used for videos; resolve it per site if someone needs it.
    match proxy.mode.as_str() {
        "none" => out.push_str("--proxy ''\n"),
        "manual" => {
            if let Some(u) = crate::http::proxy_url(proxy) {
                out.push_str(&format!("--proxy {}\n", quote(u.as_str())));
            }
        }
        _ => {}
    }
    out
}

pub(super) fn spawn(exe: &Path, args: &[String], url: &str, config: String) -> std::io::Result<Child> {
    let mut child = hidden(exe)
        .args(["--ignore-config", "--config-locations", "-", "--encoding", "utf-8", "--no-playlist"])
        .args(args)
        .args(["--", url])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().expect("piped");
    tokio::spawn(async move {
        let _ = stdin.write_all(config.as_bytes()).await;
    });
    Ok(child)
}

/// yt-dlp.exe runs as two processes (plus ffmpeg): end all of them.
pub(super) async fn kill_tree(child: &mut Child) {
    if let Some(pid) = child.id() {
        let _ = hidden(Path::new("taskkill")).args(["/PID", &pid.to_string(), "/T", "/F"]).stdout(Stdio::null()).stderr(Stdio::null()).status().await;
    }
    let _ = child.kill().await;
}

/// The last "ERROR:" line, without the "please report this" advice.
pub(super) fn error_of(stderr: &str) -> String {
    let line = stderr.lines().rev().find_map(|l| l.trim().strip_prefix("ERROR: ")).unwrap_or("yt-dlp failed");
    line.split("; please report").next().and_then(|l| l.split(" (caused by").next()).unwrap_or(line).chars().take(300).collect()
}
