//! The helper programs behind video downloads: yt-dlp (reads the page and
//! downloads the streams), ffmpeg (joins video and audio, makes MP3s) and
//! QuickJS (a small JavaScript runtime yt-dlp needs for YouTube).
//!
//! They aren't in the installer, which stays small. The first time someone
//! wants a video, Ferry downloads them from their GitHub releases into
//! `<data dir>/tools`. yt-dlp has to keep up with the sites, so Ferry looks
//! for a new version once a day and swaps it in when no video is downloading.

use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use ferry_core::MediaTools;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};
use tokio::io::AsyncWriteExt;

/// Name of the event with install progress ([`Progress`]).
pub const TOOLS_EVENT: &str = "ferry://tools";

const YT_DLP_URL: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_win.zip";
const YT_DLP_LATEST: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest";
const FFMPEG_URL: &str = "https://github.com/yt-dlp/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl-shared.zip";
const QJS_URL: &str =
    "https://github.com/quickjs-ng/quickjs/releases/latest/download/qjs-windows-x86_64.exe";

/// How often to look for a new yt-dlp.
const UPDATE_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Step {
    YtDlp,
    Ffmpeg,
    Js,
}

/// Install progress, for the UI.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub step: Step,
    pub downloaded: u64,
    pub total: Option<u64>,
}

/// Whether video downloads can work, for the UI.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// Ferry can install the tools itself (Windows). Elsewhere yt-dlp and
    /// ffmpeg must be on the PATH.
    pub can_install: bool,
    pub installed: bool,
    pub installing: bool,
    /// yt-dlp's version, such as "2026.11.23".
    pub yt_dlp_version: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Versions {
    yt_dlp: Option<String>,
    /// Unix seconds of the last look for a new yt-dlp.
    checked_at: i64,
}

pub struct Tools {
    dir: PathBuf,
    client: reqwest::Client,
    busy: AtomicBool,
}

/// Clears the busy flag when an install ends, however it ends.
struct BusyGuard<'a>(&'a AtomicBool);

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

impl Tools {
    pub fn new(data_dir: &Path) -> Self {
        let client = reqwest::Client::builder()
            .user_agent(format!("Ferry/{}", ferry_core::VERSION))
            .connect_timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_default();
        Self {
            dir: data_dir.join("tools"),
            client,
            busy: AtomicBool::new(false),
        }
    }

    fn yt_dlp_dir(&self) -> PathBuf {
        self.dir.join("yt-dlp")
    }

    fn ffmpeg_dir(&self) -> PathBuf {
        self.dir.join("ffmpeg")
    }

    fn qjs(&self) -> PathBuf {
        self.dir.join("qjs.exe")
    }

    fn versions_file(&self) -> PathBuf {
        self.dir.join("versions.json")
    }

    fn versions(&self) -> Versions {
        std::fs::read(self.versions_file())
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default()
    }

    fn save_versions(&self, v: &Versions) {
        if let Ok(raw) = serde_json::to_vec_pretty(v) {
            let _ = std::fs::write(self.versions_file(), raw);
        }
    }

    /// The installed tools, if all are there.
    pub fn locate(&self) -> Option<MediaTools> {
        if cfg!(windows) {
            let yt_dlp = self.yt_dlp_dir().join("yt-dlp.exe");
            let ffmpeg = self.ffmpeg_dir();
            let qjs = self.qjs();
            (yt_dlp.is_file() && ffmpeg.join("ffmpeg.exe").is_file() && qjs.is_file()).then(|| {
                MediaTools {
                    yt_dlp,
                    ffmpeg: Some(ffmpeg),
                    js_runtime: Some(format!("quickjs:{}", qjs.display())),
                }
            })
        } else {
            // Linux and macOS: what the package manager installed.
            on_path("yt-dlp").map(|yt_dlp| MediaTools {
                yt_dlp,
                ffmpeg: None,
                js_runtime: None,
            })
        }
    }

    pub fn status(&self) -> Status {
        Status {
            can_install: cfg!(windows),
            installed: self.locate().is_some(),
            installing: self.busy.load(Ordering::SeqCst),
            yt_dlp_version: self.versions().yt_dlp,
        }
    }

    /// Downloads whatever is missing. Progress goes out as [`TOOLS_EVENT`].
    pub async fn install(&self, app: &AppHandle) -> Result<MediaTools, String> {
        if !cfg!(windows) {
            return Err("Install yt-dlp and ffmpeg with your package manager.".into());
        }
        if self.busy.swap(true, Ordering::SeqCst) {
            return Err("The video tools are being installed already.".into());
        }
        let _guard = BusyGuard(&self.busy);
        tokio::fs::create_dir_all(&self.dir)
            .await
            .map_err(|e| e.to_string())?;

        if !self.yt_dlp_dir().join("yt-dlp.exe").is_file() {
            self.fetch_yt_dlp(app).await?;
        }
        if !self.ffmpeg_dir().join("ffmpeg.exe").is_file() {
            let zip = self
                .download(app, Step::Ffmpeg, FFMPEG_URL, "ffmpeg.zip")
                .await?;
            let target = self.ffmpeg_dir();
            unpack(zip, target, |path| {
                // Only the programs yt-dlp uses and their DLLs, flat.
                let mut parts = path.split('/').rev();
                let name = parts.next()?;
                let in_bin = parts.next() == Some("bin");
                let wanted =
                    name.ends_with(".dll") || name == "ffmpeg.exe" || name == "ffprobe.exe";
                (in_bin && wanted).then(|| name.to_string())
            })
            .await?;
        }
        if !self.qjs().is_file() {
            let file = self
                .download(app, Step::Js, QJS_URL, "qjs.download")
                .await?;
            tokio::fs::rename(&file, self.qjs())
                .await
                .map_err(|e| e.to_string())?;
        }

        let tools = self
            .locate()
            .ok_or("The video tools were downloaded but are incomplete.")?;
        let mut versions = self.versions();
        versions.yt_dlp = ferry_core::media::yt_dlp_version(&tools).await.ok();
        versions.checked_at = now();
        self.save_versions(&versions);
        Ok(tools)
    }

    async fn fetch_yt_dlp(&self, app: &AppHandle) -> Result<(), String> {
        let zip = self
            .download(app, Step::YtDlp, YT_DLP_URL, "yt-dlp.zip")
            .await?;
        unpack(zip, self.yt_dlp_dir(), |path| Some(path.to_string())).await
    }

    /// Looks for a new yt-dlp (at most once a day unless `force`) and installs
    /// it. Returns whether it changed. Don't call while a video downloads: the
    /// running yt-dlp can't be replaced.
    pub async fn update_yt_dlp(&self, app: &AppHandle, force: bool) -> Result<bool, String> {
        if !cfg!(windows) || self.locate().is_none() {
            return Ok(false);
        }
        let mut versions = self.versions();
        if !force && now() - versions.checked_at < UPDATE_EVERY.as_secs() as i64 {
            return Ok(false);
        }
        if self.busy.swap(true, Ordering::SeqCst) {
            return Ok(false);
        }
        let _guard = BusyGuard(&self.busy);

        // GitHub redirects ".../releases/latest" to ".../releases/tag/<version>".
        let res = self
            .client
            .head(YT_DLP_LATEST)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let latest = res
            .url()
            .path_segments()
            .and_then(|mut s| s.next_back())
            .map(str::to_string)
            .filter(|tag| tag.chars().next().is_some_and(|c| c.is_ascii_digit()));
        versions.checked_at = now();
        self.save_versions(&versions);
        let Some(latest) = latest else {
            return Err("Could not tell which yt-dlp version is the latest.".into());
        };
        if versions.yt_dlp.as_deref() == Some(latest.as_str()) {
            return Ok(false);
        }
        tracing::info!(from = ?versions.yt_dlp, to = %latest, "updating yt-dlp");
        self.fetch_yt_dlp(app).await?;
        if let Some(tools) = self.locate() {
            versions.yt_dlp = ferry_core::media::yt_dlp_version(&tools).await.ok();
        }
        self.save_versions(&versions);
        Ok(true)
    }

    /// Downloads `url` into the tools folder as `name`, reporting progress.
    async fn download(
        &self,
        app: &AppHandle,
        step: Step,
        url: &str,
        name: &str,
    ) -> Result<PathBuf, String> {
        let fail = |e: &dyn std::fmt::Display| format!("Could not download {url}: {e}");
        let res = self
            .client
            .get(url)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| fail(&e))?;
        let total = res.content_length();
        let path = self.dir.join(name);
        let mut file = tokio::fs::File::create(&path).await.map_err(|e| fail(&e))?;
        let mut stream = res.bytes_stream();
        let mut downloaded = 0u64;
        let mut last = std::time::Instant::now();
        let _ = app.emit(
            TOOLS_EVENT,
            Progress {
                step,
                downloaded,
                total,
            },
        );
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| fail(&e))?;
            file.write_all(&chunk).await.map_err(|e| fail(&e))?;
            downloaded += chunk.len() as u64;
            if last.elapsed() >= Duration::from_millis(200) {
                last = std::time::Instant::now();
                let _ = app.emit(
                    TOOLS_EVENT,
                    Progress {
                        step,
                        downloaded,
                        total,
                    },
                );
            }
        }
        file.flush().await.map_err(|e| fail(&e))?;
        let _ = app.emit(
            TOOLS_EVENT,
            Progress {
                step,
                downloaded,
                total: Some(downloaded),
            },
        );
        Ok(path)
    }
}

/// Unpacks the entries of `zip` that `pick` names (mapping each path inside
/// the archive to a path under `target`), replacing `target`, then deletes
/// the archive.
async fn unpack(
    zip: PathBuf,
    target: PathBuf,
    pick: impl Fn(&str) -> Option<String> + Send + 'static,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        let result = unpack_blocking(&zip, &target, pick);
        let _ = std::fs::remove_file(&zip);
        result
    })
    .await
    .map_err(|e| e.to_string())?
}

fn unpack_blocking(
    zip: &Path,
    target: &Path,
    pick: impl Fn(&str) -> Option<String>,
) -> Result<(), String> {
    let err = |e: &dyn std::fmt::Display| format!("Could not unpack {}: {e}", zip.display());
    let fresh = target.with_extension("new");
    let _ = std::fs::remove_dir_all(&fresh);
    std::fs::create_dir_all(&fresh).map_err(|e| err(&e))?;

    let file = std::fs::File::open(zip).map_err(|e| err(&e))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| err(&e))?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| err(&e))?;
        if entry.is_dir() {
            continue;
        }
        // `enclosed_name` refuses paths that would leave the folder.
        let Some(inner) = entry.enclosed_name() else {
            continue;
        };
        let inner = inner.to_string_lossy().replace('\\', "/");
        let Some(rel) = pick(&inner) else { continue };
        let out = fresh.join(rel);
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent).map_err(|e| err(&e))?;
        }
        let mut dest = std::fs::File::create(&out).map_err(|e| err(&e))?;
        std::io::copy(&mut entry, &mut dest).map_err(|e| err(&e))?;
    }

    // Swap the new folder in; the old one may be in use, so move it aside first.
    let old = target.with_extension("old");
    let _ = std::fs::remove_dir_all(&old);
    if target.exists() {
        std::fs::rename(target, &old).map_err(|e| {
            let _ = std::fs::remove_dir_all(&fresh);
            err(&e)
        })?;
    }
    std::fs::rename(&fresh, target).map_err(|e| err(&e))?;
    let _ = std::fs::remove_dir_all(&old);
    Ok(())
}

/// Full path of `program` if it is on the PATH.
fn on_path(program: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|dir| dir.join(program))
        .find(|p| p.is_file())
}
