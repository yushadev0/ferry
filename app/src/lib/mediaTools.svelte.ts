// State of the video tools (yt-dlp, ffmpeg, QuickJS), shared by the Add
// dialog and Settings so an install started in one shows in the other.
import * as api from "./api";

let status = $state<api.ToolsStatus | null>(null);
let progress = $state<api.ToolsProgress | null>(null);
let error = $state<string | null>(null);
let listening = false;

export function toolsStatus() {
  return status;
}

export function toolsProgress() {
  return progress;
}

export function toolsError() {
  return error;
}

function listen() {
  if (listening) return;
  listening = true;
  api.onToolsProgress((p) => (progress = p));
}

/** Reads the current state from Ferry. */
export async function refreshTools() {
  listen();
  try {
    status = await api.mediaToolsStatus();
  } catch (e) {
    error = api.message(e);
  }
  return status;
}

/** Downloads the tools; resolves true when they are ready. */
export async function installTools(): Promise<boolean> {
  listen();
  error = null;
  progress = null;
  if (status) status = { ...status, installing: true };
  try {
    status = await api.installMediaTools();
    return status.installed;
  } catch (e) {
    error = api.message(e);
    await refreshTools();
    return false;
  } finally {
    progress = null;
  }
}

/** Installs a newer yt-dlp if there is one. */
export async function updateTools(): Promise<boolean> {
  error = null;
  const before = status?.ytDlpVersion;
  if (status) status = { ...status, installing: true };
  try {
    status = await api.updateMediaTools();
    return status.ytDlpVersion !== before;
  } catch (e) {
    error = api.message(e);
    await refreshTools();
    return false;
  }
}

/** Overall install progress 0..1 across the three downloads, weighted by size. */
export function overallProgress(p: api.ToolsProgress | null): number | null {
  if (!p) return null;
  // Rough sizes in MB: yt-dlp 22, ffmpeg 88, QuickJS 2.
  const steps: [api.ToolsProgress["step"], number][] = [
    ["ytDlp", 22],
    ["ffmpeg", 88],
    ["js", 2],
  ];
  const all = steps.reduce((sum, [, mb]) => sum + mb, 0);
  let done = 0;
  for (const [step, mb] of steps) {
    if (step === p.step) {
      const share = p.total ? Math.min(1, p.downloaded / p.total) : 0;
      return (done + share * mb) / all;
    }
    done += mb;
  }
  return null;
}
