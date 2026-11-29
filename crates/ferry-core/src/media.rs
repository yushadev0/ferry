//! Videos and audio from pages such as YouTube, Instagram or X, downloaded on
//! this computer with [yt-dlp](https://github.com/yt-dlp/yt-dlp).
//!
//! yt-dlp finds the streams behind a page, downloads them and, with ffmpeg,
//! joins video and audio or turns the audio into MP3. Ferry runs it as a child
//! process, reads its progress lines and treats the result like any other
//! download: it waits in the queue, pauses (yt-dlp continues its `.part`
//! files), resumes and shows up in the list.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, BufReader},
    process::{Child, Command},
    sync::mpsc,
};
use tokio_util::sync::CancellationToken;

use crate::{
    engine::{Event, Inner},
    store::DownloadId,
    Error, Result,
};

/// Where the helper programs are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaTools {
    /// The yt-dlp executable.
    pub yt_dlp: PathBuf,
    /// The ffmpeg executable or the folder that holds it; `None` uses the PATH.
    pub ffmpeg: Option<PathBuf>,
    /// A JavaScript runtime yt-dlp needs for YouTube, as yt-dlp's
    /// `--js-runtimes` value (e.g. `quickjs:C:\...\qjs.exe`); `None` lets
    /// yt-dlp look for one (Deno).
    pub js_runtime: Option<String>,
}

/// Video (with sound) or sound only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum MediaKind {
    #[default]
    Video,
    Audio,
}

/// File type of an audio download.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AudioFormat {
    /// Plays everywhere; converted, so a little lossy.
    #[default]
    Mp3,
    /// The site's own AAC audio where it has it (YouTube), without converting.
    M4a,
}

impl AudioFormat {
    fn ext(self) -> &'static str {
        match self {
            AudioFormat::Mp3 => "mp3",
            AudioFormat::M4a => "m4a",
        }
    }
}

/// What to take from the page, stored with the download.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MediaOptions {
    pub kind: MediaKind,
    /// Highest video height (1080 for 1080p); `None` takes the best there is.
    #[serde(default)]
    pub max_height: Option<u32>,
    #[serde(default)]
    pub audio_format: AudioFormat,
}

impl MediaOptions {
    /// Extension of the finished file.
    pub fn ext(&self) -> &'static str {
        match self.kind {
            MediaKind::Video => "mp4",
            MediaKind::Audio => self.audio_format.ext(),
        }
    }
}

/// A new video or audio download.
#[derive(Debug, Clone, Default)]
pub struct MediaRequest {
    /// The page's address (a video, post or tweet).
    pub url: String,
    pub dir: PathBuf,
    /// Name without extension; usually the video's title.
    pub title: Option<String>,
    pub options: MediaOptions,
    /// Expected size in bytes, if known from [`MediaInfo`].
    pub size: Option<u64>,
}

/// One video height on offer and roughly how big the download is.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MediaQuality {
    pub height: u32,
    /// Video plus the best audio, in bytes, when the site tells.
    pub size: Option<u64>,
}

/// One video of a playlist or channel.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MediaEntry {
    pub url: String,
    pub title: Option<String>,
    /// Seconds.
    pub duration: Option<f64>,
    pub thumbnail: Option<String>,
}

/// What a page holds, for the Add dialog.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MediaInfo {
    /// The page's own address (canonical).
    pub url: String,
    pub title: Option<String>,
    pub uploader: Option<String>,
    /// Seconds.
    pub duration: Option<f64>,
    pub thumbnail: Option<String>,
    /// Name of the site ("Youtube", "Instagram"...).
    pub site: Option<String>,
    /// Video heights, highest first; empty for audio-only pages.
    pub qualities: Vec<MediaQuality>,
    /// Size of the best audio stream, in bytes.
    pub audio_size: Option<u64>,
    /// Set for a playlist: its videos, in order.
    pub entries: Option<Vec<MediaEntry>>,
}

/// Arguments every yt-dlp call gets. Without `js`, yt-dlp doesn't solve
/// YouTube's JavaScript challenges: it reads a page in a quarter of the time
/// and still lists every quality and size, but some stream links wouldn't
/// download, so downloads always get `js`.
fn base_command(tools: &MediaTools, js: bool) -> Command {
    let mut cmd = Command::new(&tools.yt_dlp);
    cmd.args(["--no-colors", "--ignore-config", "--no-playlist"]);
    if let Some(ffmpeg) = &tools.ffmpeg {
        cmd.arg("--ffmpeg-location").arg(ffmpeg);
    }
    match (&tools.js_runtime, js) {
        (_, false) => {
            cmd.arg("--no-js-runtimes");
        }
        (Some(runtime), true) => {
            cmd.arg("--js-runtimes").arg(runtime);
        }
        (None, true) => {}
    }
    // yt-dlp is Python: without this, titles outside the console's code page
    // come out as '?' on Windows.
    cmd.env("PYTHONUTF8", "1").env("PYTHONIOENCODING", "utf-8");
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn spawn(mut cmd: Command, tools: &MediaTools) -> Result<Child> {
    cmd.spawn().map_err(|e| {
        Error::Media(format!(
            "could not start yt-dlp ({}): {e}",
            tools.yt_dlp.display()
        ))
    })
}

/// The useful part of yt-dlp's error output: its `ERROR:` lines, or the last line.
fn error_text(stderr: &str) -> String {
    let errors: Vec<&str> = stderr
        .lines()
        .filter_map(|l| l.trim().strip_prefix("ERROR:"))
        .map(str::trim)
        .collect();
    let text = if errors.is_empty() {
        stderr
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim()
            .to_string()
    } else {
        errors.join(" ")
    };
    if text.is_empty() {
        "yt-dlp stopped without saying why".into()
    } else {
        text
    }
}

/// Asks yt-dlp what the page at `url` holds, without downloading.
pub async fn inspect(tools: &MediaTools, url: &str) -> Result<MediaInfo> {
    Ok(inspect_raw(tools, url, true).await?.0)
}

/// Like [`inspect`], also returning yt-dlp's full answer for a single video
/// (not a playlist). Handed back with `--load-info-json`, it lets the download
/// start without reading the page again, which takes seconds on YouTube.
pub(crate) async fn inspect_raw(
    tools: &MediaTools,
    url: &str,
    js: bool,
) -> Result<(MediaInfo, Option<Vec<u8>>)> {
    let mut cmd = base_command(tools, js);
    cmd.args(["-J", "--flat-playlist", "--no-warnings", "--"])
        .arg(url);
    let out = spawn(cmd, tools)?
        .wait_with_output()
        .await
        .map_err(Error::Io)?;
    if !out.status.success() {
        return Err(Error::Media(error_text(&String::from_utf8_lossy(
            &out.stderr,
        ))));
    }
    let json: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| Error::Media(format!("yt-dlp gave an answer Ferry can't read: {e}")))?;
    let info = parse_info(&json);
    let raw = info.entries.is_none().then_some(out.stdout);
    Ok((info, raw))
}

fn str_of(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
}

fn size_of(format: &Value) -> Option<u64> {
    ["filesize", "filesize_approx"]
        .iter()
        .find_map(|k| format.get(*k).and_then(Value::as_f64))
        .filter(|s| *s > 0.0)
        .map(|s| s as u64)
}

/// The last (largest) thumbnail of a flat playlist entry.
fn thumbnail_of(v: &Value) -> Option<String> {
    str_of(v, "thumbnail").or_else(|| {
        v.get("thumbnails")?
            .as_array()?
            .iter()
            .rev()
            .find_map(|t| str_of(t, "url"))
    })
}

fn has_codec(format: &Value, key: &str) -> bool {
    format
        .get(key)
        .and_then(Value::as_str)
        .is_some_and(|c| c != "none")
}

pub(crate) fn parse_info(json: &Value) -> MediaInfo {
    let is_playlist = json.get("_type").and_then(Value::as_str) == Some("playlist");
    let entries = is_playlist.then(|| {
        json.get("entries")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|e| {
                        let url = str_of(e, "webpage_url")
                            .or_else(|| str_of(e, "url"))
                            .or_else(|| str_of(e, "original_url"))?;
                        Some(MediaEntry {
                            url,
                            title: str_of(e, "title"),
                            duration: e.get("duration").and_then(Value::as_f64),
                            thumbnail: thumbnail_of(e),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    });

    let formats = json
        .get("formats")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let audio_size = formats
        .iter()
        .filter(|f| has_codec(f, "acodec") && !has_codec(f, "vcodec"))
        .filter_map(size_of)
        .max();
    let mut qualities: Vec<MediaQuality> = Vec::new();
    for f in &formats {
        let Some(height) = f.get("height").and_then(Value::as_u64).map(|h| h as u32) else {
            continue;
        };
        if height == 0 || !has_codec(f, "vcodec") {
            continue;
        }
        let size = size_of(f).map(|s| {
            if has_codec(f, "acodec") {
                s
            } else {
                s + audio_size.unwrap_or(0)
            }
        });
        match qualities.iter_mut().find(|q| q.height == height) {
            // The size of the biggest stream at that height, which is the one
            // yt-dlp tends to pick.
            Some(q) => q.size = q.size.max(size),
            None => qualities.push(MediaQuality { height, size }),
        }
    }
    qualities.sort_by_key(|q| std::cmp::Reverse(q.height));

    MediaInfo {
        url: str_of(json, "webpage_url")
            .or_else(|| str_of(json, "original_url"))
            .unwrap_or_default(),
        title: str_of(json, "title"),
        uploader: str_of(json, "uploader").or_else(|| str_of(json, "channel")),
        duration: json.get("duration").and_then(Value::as_f64),
        thumbnail: thumbnail_of(json),
        site: str_of(json, "extractor_key"),
        qualities,
        audio_size,
        entries,
    }
}

/// yt-dlp arguments that pick and convert the streams for `opts`.
pub(crate) fn format_args(opts: &MediaOptions) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    match opts.kind {
        MediaKind::Video => {
            // Best video and audio up to the chosen height, preferring MP4 and
            // M4A so the result plays everywhere without converting.
            let res = match opts.max_height {
                Some(h) => format!("res:{h}"),
                None => "res".into(),
            };
            args.extend(
                [
                    "-f",
                    "bv*+ba/b",
                    "-S",
                    &format!("{res},ext:mp4:m4a"),
                    "--merge-output-format",
                    "mp4",
                    "--remux-video",
                    "mp4",
                ]
                .map(String::from),
            );
        }
        MediaKind::Audio => {
            let (format, quality) = match opts.audio_format {
                AudioFormat::Mp3 => ("ba/b", "0"),
                AudioFormat::M4a => ("ba[ext=m4a]/ba/b", "0"),
            };
            args.extend(
                [
                    "-f",
                    format,
                    "-x",
                    "--audio-format",
                    opts.audio_format.ext(),
                    "--audio-quality",
                    quality,
                    "--embed-metadata",
                ]
                .map(String::from),
            );
        }
    }
    args
}

/// Prefix of the progress lines Ferry asks yt-dlp for.
const PROGRESS: &str = "FERRY-PROGRESS|";
/// Prefix of the line with the finished file's path.
const DONE: &str = "FERRY-FILE|";

/// One progress line: bytes so far and expected total of the current stream.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ProgressLine {
    pub file: String,
    pub downloaded: u64,
    pub total: Option<u64>,
    pub speed: Option<u64>,
}

fn number(s: &str) -> Option<f64> {
    s.trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
}

pub(crate) fn parse_progress(line: &str) -> Option<ProgressLine> {
    let rest = line.trim().strip_prefix(PROGRESS)?;
    let mut fields = rest.split('|');
    let downloaded = number(fields.next()?)? as u64;
    let total = number(fields.next()?).map(|v| v as u64);
    let estimate = number(fields.next()?).map(|v| v as u64);
    let speed = number(fields.next()?).map(|v| v as u64);
    let file = fields.collect::<Vec<_>>().join("|");
    Some(ProgressLine {
        file,
        downloaded,
        total: total.or(estimate).filter(|t| *t > 0),
        speed,
    })
}

/// Adds up the progress of the streams of one download (a video and an audio
/// stream are downloaded one after the other, each counting from zero).
#[derive(Debug, Default)]
pub(crate) struct Tally {
    /// Finished streams: bytes and file name.
    done: Vec<(String, u64)>,
    current: Option<ProgressLine>,
}

impl Tally {
    pub fn update(&mut self, line: ProgressLine) {
        if let Some(cur) = self.current.take() {
            if cur.file != line.file && !self.done.iter().any(|(f, _)| *f == cur.file) {
                let size = cur.total.unwrap_or(cur.downloaded).max(cur.downloaded);
                self.done.push((cur.file, size));
            }
        }
        self.done.retain(|(f, _)| *f != line.file);
        self.current = Some(line);
    }

    pub fn downloaded(&self) -> u64 {
        self.done.iter().map(|(_, s)| s).sum::<u64>()
            + self.current.as_ref().map_or(0, |c| c.downloaded)
    }

    /// Known bytes of all streams seen so far.
    pub fn total(&self) -> Option<u64> {
        let cur = self.current.as_ref()?;
        Some(self.done.iter().map(|(_, s)| s).sum::<u64>() + cur.total?.max(cur.downloaded))
    }

    pub fn speed(&self) -> u64 {
        self.current.as_ref().and_then(|c| c.speed).unwrap_or(0)
    }
}

/// `name` without its extension, and the extension.
fn split_ext(name: &str) -> (&str, &str) {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, ext),
        _ => (name, ""),
    }
}

/// Unfinished files yt-dlp leaves next to the result: `name.f137.mp4.part`,
/// `name.mp4.part`, `name.temp.mp4`, `name.f251.webm`, `*.ytdl`...
pub(crate) fn is_leftover(stem: &str, final_name: &str, candidate: &str) -> bool {
    if candidate == final_name {
        return false;
    }
    let Some(rest) = candidate
        .strip_prefix(stem)
        .and_then(|r| r.strip_prefix('.'))
    else {
        return false;
    };
    let format_part = rest
        .strip_prefix('f')
        .map(|r| {
            let digits = r
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                .count();
            digits > 0 && r[digits..].starts_with('.')
        })
        .unwrap_or(false);
    rest.ends_with(".part")
        || rest.ends_with(".ytdl")
        || rest.contains(".part-Frag")
        || rest.starts_with("temp.")
        || format_part
}

/// Deletes what an unfinished media download left behind.
pub(crate) async fn remove_leftovers(dir: &Path, file_name: &str) {
    let (stem, _) = split_ext(file_name);
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_leftover(stem, file_name, &name) {
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
}

/// Ends yt-dlp and the ffmpeg it may have started.
async fn stop(child: &mut Child) {
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .await;
    }
    let _ = child.kill().await;
}

/// Sends the lines of a child's output to `tx`, tagged with `err`.
fn forward_lines(
    stream: impl AsyncRead + Unpin + Send + 'static,
    err: bool,
    tx: mpsc::UnboundedSender<(bool, String)>,
) {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stream);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&buf).trim_end().to_string();
                    if tx.send((err, line)).is_err() {
                        break;
                    }
                }
            }
        }
    });
}

/// Runs a media download. `Ok(true)` when finished, `Ok(false)` when paused.
pub(crate) async fn execute(
    inner: &Arc<Inner>,
    id: DownloadId,
    token: &CancellationToken,
) -> Result<bool> {
    let url = inner.store.get(id)?.url;
    // The full read the Add dialog started may still be running; wait for it
    // rather than reading the page a second time.
    let json = match inner.saved_media_info(&url) {
        None => None,
        Some(mut rx) => tokio::select! {
            _ = token.cancelled() => return Ok(false),
            answer = rx.wait_for(Option::is_some) => {
                answer.ok().and_then(|a| (*a).clone().flatten())
            }
        },
    };
    let Some(json) = json else {
        return attempt(inner, id, token, None).await;
    };
    let file =
        std::env::temp_dir().join(format!("ferry-media-{}-{id}.info.json", std::process::id()));
    tokio::fs::write(&file, &*json).await?;
    let result = attempt(inner, id, token, Some(&file)).await;
    let _ = tokio::fs::remove_file(&file).await;
    match result {
        // The stream links in the saved answer may have expired or been
        // refused; read the page afresh.
        Err(Error::Media(e)) => {
            tracing::info!(id, error = %e, "saved video info failed; reading the page again");
            inner.forget_media_info(&url);
            attempt(inner, id, token, None).await
        }
        result => result,
    }
}

/// One run of yt-dlp, from the page or from a saved answer (`info_file`).
async fn attempt(
    inner: &Arc<Inner>,
    id: DownloadId,
    token: &CancellationToken,
    info_file: Option<&Path>,
) -> Result<bool> {
    let rec = inner.store.get(id)?;
    let opts = rec.media.clone().unwrap_or_default();
    let tools = inner
        .media_tools()
        .ok_or_else(|| Error::Media("the video tools (yt-dlp) are not installed".into()))?;
    let cfg = inner.config();
    tokio::fs::create_dir_all(&rec.dir).await?;

    let (stem, _) = split_ext(&rec.file_name);
    // `%` starts a field in yt-dlp's output template.
    let template = rec.dir.join(format!("{}.%(ext)s", stem.replace('%', "%%")));

    let mut cmd = base_command(&tools, true);
    cmd.args([
        "--newline",
        "--progress",
        "--continue",
        "--no-mtime",
        "--no-simulate",
        "--progress-delta",
        "0.5",
        "--progress-template",
        &format!(
            "download:{PROGRESS}%(progress.downloaded_bytes)s|%(progress.total_bytes)s|\
             %(progress.total_bytes_estimate)s|%(progress.speed)s|%(progress.filename)s"
        ),
        "--print",
        &format!("after_move:{DONE}%(filepath)s"),
        "--concurrent-fragments",
        &cfg.segments.clamp(1, 16).to_string(),
        "--retries",
        "10",
        "--fragment-retries",
        "10",
    ]);
    if cfg.speed_limit > 0 {
        cmd.arg("--limit-rate").arg(cfg.speed_limit.to_string());
    }
    for (k, v) in &rec.headers {
        cmd.arg("--add-headers").arg(format!("{k}:{v}"));
    }
    cmd.args(format_args(&opts));
    cmd.arg("-o").arg(&template);
    match info_file {
        Some(file) => cmd.arg("--load-info-json").arg(file),
        None => cmd.arg("--").arg(&rec.url),
    };

    tracing::info!(id, url = %rec.url, saved_info = info_file.is_some(), "starting yt-dlp");
    let mut child = spawn(cmd, &tools)?;
    let (tx, mut rx) = mpsc::unbounded_channel();
    if let Some(out) = child.stdout.take() {
        forward_lines(out, false, tx.clone());
    }
    if let Some(err) = child.stderr.take() {
        forward_lines(err, true, tx.clone());
    }
    drop(tx);

    let mut tally = Tally::default();
    let mut stderr_tail: Vec<String> = Vec::new();
    let mut final_path: Option<PathBuf> = None;
    let mut last_emit = Instant::now() - cfg.progress_interval;
    let mut last_save = Instant::now();
    let expected = rec.size;

    let emit = |tally: &Tally, phase_speed: u64| {
        let downloaded = tally.downloaded();
        let total = match (tally.total(), expected) {
            (Some(t), Some(e)) => Some(t.max(e)),
            (t, e) => t.or(e),
        };
        inner.emit(Event::Progress {
            id,
            downloaded,
            total,
            speed: phase_speed,
            connections: 1,
            segments: Vec::new(),
        });
    };

    loop {
        tokio::select! {
            _ = token.cancelled() => {
                stop(&mut child).await;
                let _ = inner.store.save_segments(id, &[], tally.downloaded());
                return Ok(false);
            }
            line = rx.recv() => {
                let Some((is_err, line)) = line else { break };
                if let Some(p) = parse_progress(&line) {
                    tally.update(p);
                    if last_emit.elapsed() >= cfg.progress_interval {
                        last_emit = Instant::now();
                        emit(&tally, tally.speed());
                    }
                    if last_save.elapsed() >= cfg.save_interval {
                        last_save = Instant::now();
                        let _ = inner.store.save_segments(id, &[], tally.downloaded());
                    }
                } else if let Some(path) = line.trim().strip_prefix(DONE) {
                    final_path = Some(PathBuf::from(path.trim()));
                } else if is_err {
                    tracing::debug!(id, "yt-dlp: {line}");
                    stderr_tail.push(line);
                    if stderr_tail.len() > 40 {
                        stderr_tail.remove(0);
                    }
                } else if line.starts_with('[') {
                    // "[Merger] Merging formats...", "[ExtractAudio] Destination..."
                    tracing::debug!(id, "yt-dlp: {line}");
                }
            }
        }
    }

    let status = tokio::select! {
        _ = token.cancelled() => {
            stop(&mut child).await;
            return Ok(false);
        }
        status = child.wait() => status?,
    };
    if !status.success() {
        let text = error_text(&stderr_tail.join("\n"));
        tracing::warn!(id, "yt-dlp failed: {text}");
        return Err(Error::Media(text));
    }

    // yt-dlp names the file itself; keep the list in step with it.
    let path = match final_path {
        Some(p) if tokio::fs::try_exists(&p).await.unwrap_or(false) => p,
        _ => rec.dir.join(&rec.file_name),
    };
    let size = tokio::fs::metadata(&path)
        .await
        .map_err(|_| Error::Media("yt-dlp finished, but the file is missing".into()))?
        .len();
    if let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) {
        if name != rec.file_name {
            inner.store.set_file_name(id, &name)?;
        }
    }
    remove_leftovers(&rec.dir, &rec.file_name).await;
    inner.store.finish(id, size)?;
    inner.emit(Event::Progress {
        id,
        downloaded: size,
        total: Some(size),
        speed: 0,
        connections: 0,
        segments: Vec::new(),
    });
    Ok(true)
}

/// How long to wait for `yt-dlp --version`.
const VERSION_TIMEOUT: Duration = Duration::from_secs(20);

/// The version yt-dlp reports, such as "2026.11.23".
pub async fn yt_dlp_version(tools: &MediaTools) -> Result<String> {
    let mut cmd = base_command(tools, false);
    cmd.arg("--version");
    let out = tokio::time::timeout(VERSION_TIMEOUT, spawn(cmd, tools)?.wait_with_output())
        .await
        .map_err(|_| Error::Media("yt-dlp did not answer".into()))??;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_progress_lines() {
        let p = parse_progress("FERRY-PROGRESS|1024|4096|NA|512.5|C:\\x\\a.f137.mp4.part").unwrap();
        assert_eq!(p.downloaded, 1024);
        assert_eq!(p.total, Some(4096));
        assert_eq!(p.speed, Some(512));
        assert_eq!(p.file, "C:\\x\\a.f137.mp4.part");

        // HLS: only an estimate, speed not known yet.
        let p = parse_progress("FERRY-PROGRESS|10|NA|2000.0|NA|b|c.mp4").unwrap();
        assert_eq!(p.total, Some(2000));
        assert_eq!(p.speed, None);
        assert_eq!(p.file, "b|c.mp4");

        assert!(parse_progress("[download] 5% of 10MiB").is_none());
    }

    #[test]
    fn adds_up_video_and_audio_streams() {
        let line = |file: &str, downloaded, total| ProgressLine {
            file: file.into(),
            downloaded,
            total: Some(total),
            speed: Some(1),
        };
        let mut t = Tally::default();
        t.update(line("v", 50, 100));
        t.update(line("v", 100, 100));
        assert_eq!((t.downloaded(), t.total()), (100, Some(100)));
        t.update(line("a", 5, 20));
        assert_eq!((t.downloaded(), t.total()), (105, Some(120)));
        t.update(line("a", 20, 20));
        assert_eq!((t.downloaded(), t.total()), (120, Some(120)));
    }

    #[test]
    fn finds_leftovers_but_not_the_result_or_other_files() {
        let stem = "Song";
        let fin = "Song.mp4";
        for f in [
            "Song.f137.mp4.part",
            "Song.f251.webm",
            "Song.f251-drc.webm",
            "Song.mp4.part",
            "Song.mp4.ytdl",
            "Song.temp.mp4",
            "Song.f137.mp4.part-Frag3",
        ] {
            assert!(is_leftover(stem, fin, f), "{f}");
        }
        for f in [
            "Song.mp4",
            "Song (1).mp4",
            "Song.txt",
            "Songs.f1.mp4",
            "Other.mp4.part",
        ] {
            assert!(!is_leftover(stem, fin, f), "{f}");
        }
    }

    #[test]
    fn picks_streams_for_the_options() {
        let video = format_args(&MediaOptions {
            kind: MediaKind::Video,
            max_height: Some(720),
            ..Default::default()
        });
        assert!(video.contains(&"res:720,ext:mp4:m4a".to_string()));
        let audio = format_args(&MediaOptions {
            kind: MediaKind::Audio,
            audio_format: AudioFormat::Mp3,
            ..Default::default()
        });
        assert!(audio.windows(2).any(|w| w == ["--audio-format", "mp3"]));
    }

    #[test]
    fn reads_a_video_and_a_playlist() {
        let video = serde_json::json!({
            "title": "Me at the zoo", "uploader": "jawed", "duration": 19.0,
            "webpage_url": "https://www.youtube.com/watch?v=jNQXAC9IVRw",
            "thumbnail": "https://i.ytimg.com/vi/x/maxres.jpg", "extractor_key": "Youtube",
            "formats": [
                {"format_id": "140", "acodec": "mp4a", "vcodec": "none", "filesize": 300},
                {"format_id": "160", "height": 144, "acodec": "none", "vcodec": "avc1", "filesize": 100},
                {"format_id": "134", "height": 360, "acodec": "none", "vcodec": "avc1", "filesize_approx": 700},
                {"format_id": "18", "height": 360, "acodec": "mp4a", "vcodec": "avc1", "filesize": 900},
                {"format_id": "sb0", "height": 45, "acodec": "none", "vcodec": "none"}
            ]
        });
        let info = parse_info(&video);
        assert_eq!(info.title.as_deref(), Some("Me at the zoo"));
        assert_eq!(info.audio_size, Some(300));
        assert_eq!(
            info.qualities,
            vec![
                MediaQuality {
                    height: 360,
                    size: Some(1000)
                },
                MediaQuality {
                    height: 144,
                    size: Some(400)
                },
            ]
        );
        assert!(info.entries.is_none());

        let list = serde_json::json!({
            "_type": "playlist", "title": "Mix",
            "entries": [
                {"url": "https://www.youtube.com/watch?v=a", "title": "A", "duration": 60,
                 "thumbnails": [{"url": "s.jpg"}, {"url": "l.jpg"}]},
                {"title": "no url"}
            ]
        });
        let info = parse_info(&list);
        let entries = info.entries.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].thumbnail.as_deref(), Some("l.jpg"));
    }
}
