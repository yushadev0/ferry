import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export type Status = "queued" | "scheduled" | "downloading" | "paused" | "completed" | "failed";

/** A byte range of the file; `end` is inclusive, `null` means until the end. */
export interface Segment {
  start: number;
  end: number | null;
  pos: number;
}

export interface Download {
  id: number;
  url: string;
  dir: string;
  file_name: string;
  size: number | null;
  downloaded: number;
  resumable: boolean;
  status: Status;
  error: string | null;
  created_at: number;
  /** Unix seconds when a scheduled download joins the queue. */
  start_at: number | null;
  segments: Segment[];
  /** Set for a video or audio taken from a page with yt-dlp. */
  media: MediaOptions | null;
  /** Bytes per second; only known while downloading (UI-side). */
  speed?: number;
  /** Open connections; only known while downloading (UI-side). */
  connections?: number;
}

export interface ProbeInfo {
  size: number | null;
  resumable: boolean;
  etag: string | null;
  last_modified: string | null;
  filename: string | null;
}

export type MediaKind = "video" | "audio";
export type AudioFormat = "mp3" | "m4a";

export interface MediaOptions {
  kind: MediaKind;
  /** Highest video height (1080 = 1080p); null takes the best. */
  maxHeight: number | null;
  audioFormat: AudioFormat;
}

export interface MediaQuality {
  height: number;
  size: number | null;
}

export interface MediaEntry {
  url: string;
  title: string | null;
  duration: number | null;
  thumbnail: string | null;
}

/** What a video page holds. */
export interface MediaInfo {
  url: string;
  title: string | null;
  uploader: string | null;
  duration: number | null;
  thumbnail: string | null;
  site: string | null;
  /** Highest first; empty for audio-only pages. */
  qualities: MediaQuality[];
  audio_size: number | null;
  /** Set for a playlist. */
  entries: MediaEntry[] | null;
}

export interface MediaItem {
  url: string;
  title?: string | null;
  size?: number | null;
}

export interface AddMediaRequest {
  items: MediaItem[];
  dir?: string;
  options: MediaOptions;
  start?: boolean;
}

export interface ToolsStatus {
  /** Ferry can download the tools itself (Windows). */
  canInstall: boolean;
  installed: boolean;
  installing: boolean;
  ytDlpVersion: string | null;
}

export interface ToolsProgress {
  step: "ytDlp" | "ffmpeg" | "js";
  downloaded: number;
  total: number | null;
}

export type Theme = "system" | "light" | "dark";

export interface Settings {
  downloadDir: string;
  segments: number;
  notifyOnComplete: boolean;
  closeToTray: boolean;
  maxActive: number;
  /** KiB/s; 0 = unlimited. */
  speedLimitKib: number;
  scheduleEnabled: boolean;
  /** "HH:MM" */
  scheduleStart: string;
  /** "HH:MM" */
  scheduleStop: string;
  theme: Theme;
  /** Interface language; "system" follows Windows. */
  language: "system" | "en" | "tr";
  /** Look for a new version shortly after starting and twice a day. */
  autoUpdateCheck: boolean;
}

export interface QueueState {
  running: boolean;
  /** "HH:MM" when the schedule holds the queue. */
  resumesAt: string | null;
}

export type EngineEvent =
  | { type: "added"; id: number }
  | { type: "status"; id: number; status: Status; error: string | null }
  | {
      type: "progress";
      id: number;
      downloaded: number;
      total: number | null;
      speed: number;
      connections: number;
      segments: Segment[];
    }
  | { type: "removed"; id: number };

export interface AddRequest {
  url: string;
  dir?: string;
  fileName?: string;
  /** Headers from the browser, such as Cookie and Referer. */
  headers?: [string, string][];
  start?: boolean;
}

/** A download handed over by the browser extension. */
export interface Capture {
  url: string;
  fileName: string | null;
  fileSize: number | null;
  referrer: string | null;
  cookies: string | null;
  userAgent: string | null;
}

/** HTTP headers that make Ferry's requests look like the browser's. */
export function captureHeaders(c: Capture): [string, string][] {
  const pairs: [string, string | null][] = [
    ["Referer", c.referrer],
    ["Cookie", c.cookies],
    ["User-Agent", c.userAgent],
  ];
  return pairs.filter((p): p is [string, string] => !!p[1]?.trim());
}

export const listDownloads = () => invoke<Download[]>("list_downloads");
export const getDownload = (id: number) => invoke<Download>("get_download", { id });
export const inspectUrl = (url: string, headers?: [string, string][]) =>
  invoke<ProbeInfo>("inspect_url", { url, headers });
export const addDownload = (req: AddRequest) => invoke<number>("add_download", { req });
export const startDownloads = (ids: number[]) => invoke<void>("start_downloads", { ids });
export const startNow = (ids: number[]) => invoke<void>("start_now", { ids });
/** `at` is Unix seconds. */
export const scheduleDownloads = (ids: number[], at: number) =>
  invoke<void>("schedule_downloads", { ids, at });
export const queueState = () => invoke<QueueState>("queue_state");
export const pauseDownloads = (ids: number[]) => invoke<void>("pause_downloads", { ids });
export const removeDownloads = (ids: number[], deleteFiles: boolean) =>
  invoke<void>("remove_downloads", { ids, deleteFiles });
export const openFile = (id: number) => invoke<void>("open_file", { id });
export const showInFolder = (id: number) => invoke<void>("show_in_folder", { id });
export const fileIcon = (ext: string) => invoke<string | null>("file_icon", { ext });
export const getSettings = () => invoke<Settings>("get_settings");
export const takeCaptures = () => invoke<Capture[]>("take_captures");
/** Pauses running downloads before an update; the updated app resumes them. */
export const prepareUpdate = () => invoke<void>("prepare_update");
export const updateFailed = () => invoke<void>("update_failed");
export const notify = (title: string, body: string) => invoke<void>("notify", { title, body });
export const openLogs = () => invoke<void>("open_logs");
export const mediaToolsStatus = () => invoke<ToolsStatus>("media_tools_status");
export const installMediaTools = () => invoke<ToolsStatus>("install_media_tools");
export const updateMediaTools = () => invoke<ToolsStatus>("update_media_tools");
export const inspectMedia = (url: string) => invoke<MediaInfo>("inspect_media", { url });
export const addMedia = (req: AddMediaRequest) => invoke<number[]>("add_media", { req });

export function onToolsProgress(handler: (p: ToolsProgress) => void): Promise<UnlistenFn> {
  return listen<ToolsProgress>("ferry://tools", (e) => handler(e.payload));
}

/** Sites whose pages hold videos rather than files; links to them open the video view. */
const MEDIA_HOSTS = [
  "youtube.com",
  "youtu.be",
  "instagram.com",
  "x.com",
  "twitter.com",
  "tiktok.com",
  "vimeo.com",
  "facebook.com",
  "fb.watch",
  "twitch.tv",
  "dailymotion.com",
  "reddit.com",
  "soundcloud.com",
  "threads.net",
  "threads.com",
  "bilibili.com",
  "bsky.app",
];

/** Whether `url` is a page on a video site (not a direct file link). */
export function isMediaUrl(url: string): boolean {
  try {
    const u = new URL(url.trim());
    if (!/^https?:$/.test(u.protocol)) return false;
    const host = u.hostname.toLowerCase().replace(/^www\./, "");
    return MEDIA_HOSTS.some((h) => host === h || host.endsWith("." + h));
  } catch {
    return false;
  }
}

export const saveSettings = (settings: Settings) => invoke<Settings>("save_settings", { settings });

export function onEngineEvent(handler: (event: EngineEvent) => void): Promise<UnlistenFn> {
  return listen<EngineEvent>("ferry://event", (e) => handler(e.payload));
}

/** Fires when downloads from the browser are waiting; fetch them with `takeCaptures`. */
export function onCapture(handler: () => void): Promise<UnlistenFn> {
  return listen("ferry://capture", () => handler());
}

export function onQueueState(handler: (state: QueueState) => void): Promise<UnlistenFn> {
  return listen<QueueState>("ferry://queue", (e) => handler(e.payload));
}

/** Points the page's colors at a theme; "system" follows Windows. */
export function applyTheme(theme: Theme) {
  document.documentElement.dataset.theme = theme;
}

/** Turns an invoke rejection into a readable message. */
export function message(err: unknown): string {
  return typeof err === "string" ? err : err instanceof Error ? err.message : String(err);
}
