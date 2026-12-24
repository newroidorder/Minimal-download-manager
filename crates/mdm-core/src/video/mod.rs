//! Videos playing on web pages, saved as MP4. yt-dlp knows how each site serves
//! its videos (separate picture and sound, HLS/DASH pieces) and ffmpeg joins
//! them. Protected (DRM) videos can't be downloaded.

use crate::downloader::{Control, DlError, Job, Options, Outcome, Progress, Stop};
use crate::http::{sanitize, Headers};
use crate::settings::Proxy;
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

mod ytdlp;
pub use ytdlp::tool;
use ytdlp::{error_of, kill_tree, secret_config, spawn};

const PROBE_TIMEOUT: Duration = Duration::from_secs(40);

// ---------- finding the qualities ----------

/// Where a video on the page may come from.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Source {
    pub url: String,
    /// "page", or "stream" (an HLS/DASH list the page loaded)
    pub kind: String,
    #[serde(skip)]
    pub headers: Headers,
}

async fn probe(exe: &Path, proxy: &Proxy, url: &str, headers: &Headers, any_site: bool) -> Result<Value, String> {
    let mut args = vec!["-J".to_string(), "--playlist-items".into(), "1".into()];
    if !any_site {
        args.extend(["--ies".into(), "default,-generic".into()]); // unknown sites fail at once
    }
    let mut child = spawn(exe, &args, url, secret_config(headers, proxy)).map_err(|e| e.to_string())?;
    let (mut out, mut err) = (child.stdout.take().expect("piped"), child.stderr.take().expect("piped"));
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let read = async { tokio::join!(out.read_to_end(&mut o), err.read_to_end(&mut e)) };
    if tokio::time::timeout(PROBE_TIMEOUT, read).await.is_err() {
        kill_tree(&mut child).await;
        return Err("timeout".into());
    }
    let ok = child.wait().await.is_ok_and(|s| s.success());
    match serde_json::from_slice::<Value>(&o) {
        Ok(v) if ok && v.is_object() => single(v),
        _ => Err(error_of(&String::from_utf8_lossy(&e))),
    }
}

/// A page with one video may come back as a list of one. Longer lists (a home
/// page, a channel) don't say which video is playing.
fn single(mut v: Value) -> Result<Value, String> {
    if v["_type"] == "playlist" {
        let count = v["playlist_count"].as_u64();
        let first = v["entries"].get_mut(0).map(Value::take).filter(|e| e.is_object());
        v = match first {
            Some(e) if count.is_none_or(|n| n == 1) => e,
            _ => return Err("not-found".into()),
        };
    }
    if v["is_live"] == true {
        return Err("live".into());
    }
    if qualities(&v).is_empty() { Err("not-found".into()) } else { Ok(v) }
}

/// [{ height, size }], best first. height is the short side, so a vertical
/// 1080x1920 video is "1080p" too; 0 means the site doesn't say.
fn qualities(info: &Value) -> Vec<Value> {
    let formats = info["formats"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let secs = info["duration"].as_f64().unwrap_or(0.0);
    let bytes = |f: &Value| f["filesize"].as_f64().or(f["filesize_approx"].as_f64()).unwrap_or(f["tbr"].as_f64().unwrap_or(0.0) * 125.0 * secs) as u64;
    let has = |f: &Value, k: &str| f[k] != "none";
    let usable = |f: &&Value| f["has_drm"] != true && f["protocol"] != "mhtml" && f["ext"] != "mhtml";
    let sound = formats.iter().filter(usable).filter(|f| !has(f, "vcodec") && f["ext"] == "m4a").map(bytes).max().unwrap_or(0);
    let mut best: Vec<(u64, (bool, bool, u64))> = vec![]; // height, (H.264, exact size, size)
    for f in formats.iter().filter(usable).filter(|f| has(f, "vcodec")) {
        let (w, h) = (f["width"].as_u64(), f["height"].as_u64());
        let height = match (w, h) { (Some(w), Some(h)) => w.min(h), _ => h.unwrap_or(0) };
        let h264 = f["vcodec"].as_str().is_some_and(|c| c.starts_with("avc"));
        let size = bytes(f);
        let rank = (h264, !f["filesize"].is_null(), if size > 0 && !has(f, "acodec") { size + sound } else { size });
        match best.iter_mut().find(|b| b.0 == height) {
            // About what the download itself prefers: H.264, plain files, then the biggest.
            Some(b) => b.1 = b.1.max(rank),
            None => best.push((height, rank)),
        }
    }
    best.sort_by_key(|b| std::cmp::Reverse(b.0));
    if best.len() > 1 {
        best.retain(|b| b.0 > 0);
    }
    best.truncate(8);
    best.iter().map(|b| json!({ "height": b.0, "size": b.1.2 })).collect()
}

/// Finds the video among its possible sources. Sites yt-dlp knows come first
/// (all qualities), then what the player itself loaded, then a look through the
/// page. Cookies are only used when a page needs them.
/// Returns { url, title, known, cookies, options }.
pub async fn info(exe: &Path, proxy: &Proxy, sources: &[Source]) -> Result<Value, String> {
    let answer = |v: &Value, s: &Source, known: bool, cookies: bool| json!({ "url": s.url, "title": v["title"], "known": known, "cookies": cookies, "options": qualities(v) });
    let none = Headers::new();
    let pages: Vec<&Source> = sources.iter().filter(|s| s.kind == "page").take(2).collect();
    let streams: Vec<&Source> = sources.iter().filter(|s| s.kind == "stream").take(3).collect();
    let mut problem = "not-found".to_string();
    let known = async {
        let mut why = None;
        for s in &pages {
            let e = match probe(exe, proxy, &s.url, &none, false).await {
                Ok(v) => return Ok(answer(&v, s, true, false)),
                Err(e) => e,
            };
            if e.contains("No suitable extractor") || e == "not-found" {
                continue;
            }
            if e != "live" && s.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("cookie")) {
                if let Ok(v) = probe(exe, proxy, &s.url, &s.headers, false).await {
                    return Ok(answer(&v, s, true, true));
                }
            }
            why = Some(e);
        }
        Err(why)
    };
    let loaded = futures_util::future::join_all(streams.iter().map(|s| probe(exe, proxy, &s.url, &s.headers, true)));
    tokio::pin!(known, loaded);
    let mut lists = None;
    // Both at once, but a known site doesn't wait for the lists (ads have some too).
    let known = loop {
        tokio::select! {
            k = &mut known => break k,
            l = &mut loaded, if lists.is_none() => lists = Some(l),
        }
    };
    let loaded = match (known.is_ok(), lists) {
        (false, None) => loaded.await,
        (_, l) => l.unwrap_or_default(),
    };
    match known {
        Ok(v) => return Ok(v),
        Err(Some(e)) => problem = e,
        Err(None) => {}
    }
    // The main list has every quality; the lists it points to have one each.
    let best = streams.iter().zip(&loaded).filter_map(|(s, r)| r.as_ref().ok().map(|v| (s, v))).rev().max_by_key(|(_, v)| qualities(v).len());
    if let Some((s, v)) = best {
        return Ok(answer(v, s, false, true));
    }
    if let Some(e) = loaded.into_iter().filter_map(Result::err).next() {
        problem = e;
    }
    if problem == "not-found" {
        for s in &pages {
            if let Ok(v) = probe(exe, proxy, &s.url, &s.headers, true).await {
                return Ok(answer(&v, s, false, true));
            }
        }
    }
    Err(if problem.contains("DRM") { "drm".into() } else { problem })
}

// ---------- downloading ----------

/// "<dest>.part" is a folder here: yt-dlp keeps its pieces in it.
pub fn part_dir(dest: &Path) -> PathBuf {
    PathBuf::from(format!("{}.part", dest.display()))
}

/// Claims "<name>.mp4.part", picking "name (1).mp4" when the name is taken.
fn claim(dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let clean = sanitize(name);
    let stem: String = clean.strip_suffix(".mp4").unwrap_or(&clean).chars().take(120).collect();
    let stem = stem.trim_end_matches(['.', ' ']);
    for i in 0.. {
        let dest = dir.join(if i == 0 { format!("{stem}.mp4") } else { format!("{stem} ({i}).mp4") });
        if dest.exists() {
            continue;
        }
        match std::fs::create_dir(part_dir(&dest)) {
            Ok(()) => return Ok(dest),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

/// Bytes of the picture and sound files a paused download had already finished.
fn finished_bytes(dir: &Path) -> u64 {
    std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|f| {
        let n = f.file_name().to_string_lossy().into_owned();
        n.starts_with("video.f") && !n.contains(".part") && !n.ends_with(".ytdl")
    }).filter_map(|f| f.metadata().ok()).map(|m| m.len()).sum()
}

/// Adds up the progress of the files (picture, then sound) that make the video.
#[derive(Default)]
struct Meter {
    total: u64,
    done: u64,
    file: String,
    now: u64,
    file_total: u64,
    speed: u64,
}

impl Meter {
    /// "MDM|<format>|<bytes>|<total>|<estimate>|<speed>" or "MDMSIZE|<total>".
    fn line(&mut self, l: &str) -> bool {
        let n = |s: Option<&str>| s.and_then(|s| s.parse::<f64>().ok()).map(|f| f as u64);
        let mut p = l.trim().split('|');
        match p.next() {
            Some("MDMSIZE") => self.total = n(p.next()).unwrap_or(0),
            Some("MDM") => {
                let file = p.next().unwrap_or("").to_string();
                let Some(now) = n(p.next()) else { return false };
                if file != self.file {
                    self.done += self.now;
                    self.file = file;
                }
                self.now = now;
                self.file_total = n(p.next()).or(n(p.next())).unwrap_or(0);
                self.speed = n(l.rsplit('|').next()).unwrap_or(0);
            }
            _ => return false,
        }
        true
    }
    fn received(&self) -> u64 {
        self.done + self.now
    }
    fn size(&self) -> u64 {
        self.total.max(self.done + self.file_total).max(self.received())
    }
}

static HTTP_STATUS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"HTTP Error (\d{3})").unwrap());
static NETWORK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)timed out|timeout|connection|getaddrinfo|resolve|network|incomplete|fragment").unwrap());

/// The status decides whether the manager tries again: a private or removed
/// video (0) never comes back by itself, a dropped connection (None) does.
fn status_of(message: &str) -> Option<u16> {
    match HTTP_STATUS.captures(message) {
        Some(m) => m[1].parse().ok(),
        None if NETWORK.is_match(message) => None,
        None => Some(0),
    }
}

/// Downloads job.url in the best quality up to `height` (0: the best there is).
/// Pausing ends yt-dlp and keeps its pieces; it goes on from them next time.
pub async fn download(exe: &Path, proxy: &Proxy, height: u32, limit: Option<u64>, job: Job, o: Options, control: &Control) -> Result<Outcome, DlError> {
    let fail = |message: String, dest: Option<PathBuf>| DlError { status: status_of(&message), message, dest };
    let dest = match &job.dest {
        Some(d) => std::fs::create_dir_all(part_dir(d)).map(|_| d.clone()),
        None => {
            let name = job.filename.as_deref().unwrap_or("video.mp4");
            let dir = job.dir.clone().or_else(|| o.resolve_dir.as_ref().and_then(|f| f(name, "video/mp4"))).unwrap_or_else(|| o.save_dir.clone());
            claim(&dir, name)
        }
    }
    .map_err(|e| fail(e.to_string(), None))?;
    let dir = part_dir(&dest);
    let mut meter = Meter { done: finished_bytes(&dir), ..Default::default() };
    let report = |m: &Meter, progress: Option<u8>| {
        let (size, received) = (m.size(), m.received());
        (o.on_progress)(Progress {
            dest: dest.display().to_string(),
            filename: dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            size,
            received,
            speed: if progress.is_some() { 0 } else { m.speed },
            connections: usize::from(progress.is_none()),
            resumable: true,
            progress: progress.unwrap_or(if size > 0 { (received * 100 / size).min(99) as u8 } else { 0 }),
            segments: vec![],
        });
    };
    report(&meter, None);

    let sort = if height > 0 { format!("res:{height},vcodec:h264,acodec:aac") } else { "res,vcodec:h264,acodec:aac".into() };
    let output = format!("{}/video.%(ext)s", dir.display().to_string().replace('%', "%%"));
    let mut args: Vec<String> = [
        "--quiet", "--progress", "--newline", "-f", "bv*+ba/b", "-S", &sort, "--merge-output-format", "mp4", "--remux-video", "mp4", "--no-mtime", "-o", &output,
        "--print", "before_dl:MDMSIZE|%(filesize,filesize_approx)s",
        "--progress-template", "download:MDM|%(info.format_id)s|%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s|%(progress.speed)s",
    ].map(String::from).into();
    // The limit counts per connection in yt-dlp, so a limited download uses one.
    // shortcut: it is set when the video starts; changing the limiter applies on the next resume.
    match limit {
        Some(bytes) => args.extend(["-r".into(), bytes.to_string()]),
        None => args.extend(["-N".into(), o.max_connections.to_string()]),
    }

    let mut child = spawn(exe, &args, &job.url, secret_config(&job.headers, proxy)).map_err(|e| fail(e.to_string(), Some(dest.clone())))?;
    let mut lines = BufReader::new(child.stdout.take().expect("piped")).lines();
    let mut stderr = child.stderr.take().expect("piped");
    let errors = tokio::spawn(async move {
        let mut b = Vec::new();
        let _ = stderr.read_to_end(&mut b).await;
        String::from_utf8_lossy(&b).into_owned()
    });
    let (mut shown, mut counted) = (Instant::now(), meter.received());
    loop {
        let line = tokio::select! {
            biased;
            _ = control.token.cancelled() => break,
            l = lines.next_line() => match l { Ok(Some(l)) => l, _ => break },
        };
        if !meter.line(&line) {
            continue;
        }
        if let Some(f) = &o.on_bytes {
            f(meter.received().saturating_sub(counted));
        }
        counted = counted.max(meter.received());
        if shown.elapsed() >= o.progress_interval {
            shown = Instant::now();
            report(&meter, None);
        }
    }
    if let Some(why) = control.reason() {
        kill_tree(&mut child).await;
        return match why {
            Stop::Paused => Ok(Outcome::Paused { dest: Some(dest), size: meter.size() }),
            Stop::Cancelled => {
                let _ = std::fs::remove_dir_all(&dir);
                Ok(Outcome::Cancelled)
            }
            Stop::Failed(m) => Err(fail(m, Some(dest))),
        };
    }
    let ok = child.wait().await.is_ok_and(|s| s.success());
    let errors = errors.await.unwrap_or_default();
    let made = dir.join("video.mp4");
    if !ok || !made.exists() {
        let message = if ok { "ffmpeg is needed to make the MP4".to_string() } else { error_of(&errors) };
        return Err(fail(message, Some(dest)));
    }
    std::fs::rename(&made, &dest).map_err(|e| fail(e.to_string(), Some(dest.clone())))?;
    let _ = std::fs::remove_dir_all(&dir);
    let size = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(meter.received());
    report(&Meter { done: size, ..Default::default() }, Some(100));
    Ok(Outcome::Done { dest, size, last_modified: None })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::defaults;

    #[test]
    fn page_values_cannot_add_options() {
        let p = defaults(Path::new("C:\\d")).proxy;
        let h = vec![("Cookie".to_string(), "a=' --exec calc '".to_string()), ("Referer".into(), "x\n--exec calc".into())];
        // One quoted word; the value with a line break is dropped.
        assert_eq!(secret_config(&h, &p), "--add-headers 'Cookie:a='\"'\"' --exec calc '\"'\"''\n--proxy ''\n");
    }

    #[test]
    fn qualities_best_first_with_sizes() {
        let v = json!({ "duration": 10, "formats": [
            { "ext": "mhtml", "vcodec": "none", "acodec": "none", "height": 27 },
            { "ext": "m4a", "vcodec": "none", "acodec": "mp4a", "filesize": 100 },
            { "ext": "webm", "vcodec": "vp9", "acodec": "none", "width": 1920, "height": 1080, "filesize": 9000 },
            { "ext": "mp4", "vcodec": "avc1", "acodec": "none", "width": 1920, "height": 1080, "filesize": 5000 },
            { "ext": "mp4", "vcodec": "avc1", "acodec": "none", "width": 1920, "height": 1080, "tbr": 800 },
            { "ext": "mp4", "vcodec": "avc1", "acodec": "mp4a", "width": 720, "height": 1280, "tbr": 8 },
            { "ext": "mp4", "vcodec": "avc1", "acodec": "mp4a", "width": 3840, "height": 2160, "has_drm": true }
        ] });
        assert_eq!(qualities(&v), [json!({ "height": 1080, "size": 5100 }), json!({ "height": 720, "size": 10000 })]);
        let unknown = json!({ "formats": [{ "ext": "mp4", "url": "x" }] });
        assert_eq!(qualities(&unknown), [json!({ "height": 0, "size": 0 })]);
    }

    #[test]
    fn only_single_videos_that_are_not_live() {
        let f = json!([{ "ext": "mp4", "height": 360 }]);
        assert!(single(json!({ "formats": f })).is_ok());
        assert!(single(json!({ "_type": "playlist", "playlist_count": 1, "entries": [{ "formats": f }] })).is_ok());
        assert_eq!(single(json!({ "_type": "playlist", "playlist_count": 30, "entries": [{ "formats": f }] })).unwrap_err(), "not-found");
        assert_eq!(single(json!({ "is_live": true, "formats": f })).unwrap_err(), "live");
    }

    #[test]
    fn progress_adds_picture_and_sound() {
        let mut m = Meter::default();
        assert!(m.line("MDMSIZE|1100") && m.line("MDM|137|500|1000|NA|250.5"));
        assert_eq!((m.received(), m.size(), m.speed), (500, 1100, 250));
        m.line("MDM|137|1000|1000|NA|NA");
        m.line("MDM|140|50|100|NA|10");
        assert_eq!((m.received(), m.size()), (1050, 1100));
        assert!(!m.line("[Merger] joining") && !m.line("MDM|140|NA|NA|NA|NA"));
        let mut hls = Meter::default(); // size unknown at first, then estimated
        hls.line("MDMSIZE|NA");
        hls.line("MDM|720|10|NA|200.7|5");
        assert_eq!(hls.size(), 200);
    }

    #[test]
    fn errors_say_whether_to_retry() {
        let e = error_of("WARNING: x\nERROR: [youtube] abc: Private video. Sign in; please report this issue on ...\n");
        assert_eq!((e.as_str(), status_of(&e)), ("[youtube] abc: Private video. Sign in", Some(0)));
        assert_eq!(status_of("unable to download video data: HTTP Error 403: Forbidden"), Some(403));
        assert_eq!(status_of("The read operation timed out"), None);
    }

    #[test]
    fn names_are_never_reused() {
        let d = std::env::temp_dir().join(format!("mdm-video-{}", std::process::id()));
        assert_eq!(claim(&d, "A: b?.mp4").unwrap(), d.join("A_ b_.mp4"));
        assert_eq!(claim(&d, "A: b?.mp4").unwrap(), d.join("A_ b_ (1).mp4"));
        std::fs::remove_dir_all(d).unwrap();
    }
}
