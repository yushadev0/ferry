<script lang="ts">
  // The video part of the Add dialog: reads the page with yt-dlp, then lets
  // you pick video or audio, a quality and, for a playlist, which videos.
  import { onMount } from "svelte";
  import * as api from "./api";
  import { formatBytes, formatPercent } from "./format";
  import Icon from "./Icon.svelte";
  import { t } from "./i18n.svelte";
  import { installTools, overallProgress, refreshTools, toolsError, toolsProgress, toolsStatus } from "./mediaTools.svelte";

  let {
    url,
    ready = $bindable(false),
  }: {
    url: string;
    /** Something can be downloaded (for the dialog's buttons). */
    ready?: boolean;
  } = $props();

  const KIND_KEY = "ferry.media.kind";
  const QUALITY_KEY = "ferry.media.quality";
  const AUDIO_KEY = "ferry.media.audio";
  /** Offered for playlists, where the qualities of each video aren't known. */
  const STANDARD_HEIGHTS = [2160, 1440, 1080, 720, 480, 360];

  let kind = $state<api.MediaKind>(localStorage.getItem(KIND_KEY) === "audio" ? "audio" : "video");
  let quality = $state<string>(localStorage.getItem(QUALITY_KEY) ?? "best");
  let audioFormat = $state<api.AudioFormat>(localStorage.getItem(AUDIO_KEY) === "m4a" ? "m4a" : "mp3");

  let info = $state<api.MediaInfo | null>(null);
  let inspecting = $state(false);
  let inspectError = $state<string | null>(null);
  let title = $state("");
  let selected = $state(new Set<string>());

  const tools = $derived(toolsStatus());
  const progress = $derived(toolsProgress());
  const installError = $derived(toolsError());
  const toolsReady = $derived(tools?.installed ?? false);
  const installing = $derived(tools?.installing ?? false);
  const validUrl = $derived(/^https?:\/\/\S+$/i.test(url.trim()));
  const entries = $derived(info?.entries ?? null);

  const heights = $derived(
    entries ? STANDARD_HEIGHTS : (info?.qualities ?? []).map((q) => q.height).filter((h) => h >= 144),
  );
  // A remembered quality the video doesn't have falls back to the best.
  const height = $derived(quality !== "best" && heights.includes(Number(quality)) ? Number(quality) : null);

  const estimate = $derived.by(() => {
    if (!info || entries) return null;
    if (kind === "audio") return info.audio_size;
    const q = height == null ? info.qualities[0] : info.qualities.find((q) => q.height === height);
    return q?.size ?? null;
  });

  $effect(() => {
    ready = toolsReady && !!info && !inspecting && (!entries || selected.size > 0);
  });
  $effect(() => localStorage.setItem(KIND_KEY, kind));
  $effect(() => localStorage.setItem(QUALITY_KEY, quality));
  $effect(() => localStorage.setItem(AUDIO_KEY, audioFormat));

  let seq = 0;
  let timer: ReturnType<typeof setTimeout> | undefined;

  function scheduleInspect() {
    clearTimeout(timer);
    seq++;
    info = null;
    inspectError = null;
    inspecting = false;
    if (!validUrl || !toolsReady) return;
    inspecting = true;
    timer = setTimeout(inspect, 400);
  }

  async function inspect() {
    const mine = ++seq;
    inspecting = true;
    try {
      const result = await api.inspectMedia(url.trim());
      if (mine !== seq) return;
      info = result;
      title = "";
      selected = new Set(result.entries?.map((e) => e.url) ?? []);
    } catch (e) {
      if (mine === seq) inspectError = api.message(e);
    } finally {
      if (mine === seq) inspecting = false;
    }
  }

  // Read the page again whenever the address changes or the tools arrive.
  $effect(() => {
    void url;
    void toolsReady;
    scheduleInspect();
    return () => clearTimeout(timer);
  });

  onMount(() => {
    refreshTools();
  });

  function toggle(entryUrl: string) {
    const next = new Set(selected);
    if (next.has(entryUrl)) next.delete(entryUrl);
    else next.add(entryUrl);
    selected = next;
  }

  function toggleAll() {
    selected = selected.size === entries?.length ? new Set() : new Set(entries?.map((e) => e.url));
  }

  function duration(seconds: number | null | undefined): string {
    if (seconds == null) return "";
    const s = Math.round(seconds);
    const two = (n: number) => String(n).padStart(2, "0");
    const h = Math.floor(s / 3600);
    const m = Math.floor((s % 3600) / 60);
    return h ? `${h}:${two(m)}:${two(s % 60)}` : `${m}:${two(s % 60)}`;
  }

  function heightLabel(h: number): string {
    const tag = h >= 2160 ? " 4K" : h >= 1440 ? " 2K" : "";
    return `${h}p${tag}`;
  }

  /** Adds the chosen video(s). Called by the dialog's buttons. */
  export async function submit(dir: string, start: boolean): Promise<void> {
    if (!info) return;
    const items: api.MediaItem[] = entries
      ? entries.filter((e) => selected.has(e.url)).map((e) => ({ url: e.url, title: e.title }))
      : [{ url: info.url || url.trim(), title: title.trim() || info.title, size: estimate }];
    await api.addMedia({
      items,
      dir,
      start,
      options: { kind, maxHeight: kind === "video" ? height : null, audioFormat },
    });
  }
</script>

{#if !tools}
  <div class="box empty"><span class="spin"><Icon name="loader" size={16} stroke={2.4} /></span></div>
{:else if !toolsReady}
  <div class="box tools">
    <span class="tools-icon"><Icon name="film" size={22} /></span>
    <div class="tools-text">
      <strong>{t("media.toolsTitle")}</strong>
      {#if tools.canInstall}
        <span class="muted">{t("media.toolsHint")}</span>
        {#if installing}
          {@const p = overallProgress(progress)}
          <div class="meter" role="progressbar" aria-valuemin="0" aria-valuemax="100" aria-valuenow={p == null ? undefined : Math.round(p * 100)}>
            <span style:width="{(p ?? 0) * 100}%"></span>
          </div>
          <span class="muted small">
            {progress ? t(`media.step.${progress.step}`) : t("media.toolsStarting")}
            {#if p != null}· {formatPercent(p * 100)}{/if}
          </span>
        {:else}
          <button type="button" class="btn primary install" onclick={installTools}>
            <Icon name="down" size={14} stroke={2.2} /> {t("media.toolsInstall")}
          </button>
        {/if}
        {#if installError && !installing}
          <span class="error small" title={installError}><Icon name="alert" size={12} stroke={2.4} /> <span class="clamp">{installError}</span></span>
        {/if}
      {:else}
        <span class="muted">{t("media.toolsManual")}</span>
      {/if}
    </div>
  </div>
{:else if !validUrl}
  <div class="box empty">
    <Icon name="film" size={20} />
    <span>{t("media.pasteHint")}</span>
  </div>
{:else if inspecting}
  <div class="box empty">
    <span class="spin"><Icon name="loader" size={16} stroke={2.4} /></span>
    <span>{t("media.reading")}</span>
  </div>
{:else if inspectError}
  <div class="box failed">
    <Icon name="alert" size={16} stroke={2.2} />
    <span class="clamp" title={inspectError}>{t("media.readFailed", { error: inspectError })}</span>
  </div>
{:else if info}
  <div class="box video">
    {#if info.thumbnail}
      <img class="thumb" src={info.thumbnail} alt="" referrerpolicy="no-referrer" />
    {:else}
      <span class="thumb none"><Icon name={kind === "audio" ? "music" : "film"} size={22} /></span>
    {/if}
    <div class="video-text">
      {#if entries}
        <strong class="list-title">{info.title ?? t("media.playlist")}</strong>
        <span class="muted small">{t("media.videos", { n: entries.length })}{info.uploader ? ` · ${info.uploader}` : ""}</span>
      {:else}
        <input
          class="name"
          type="text"
          bind:value={title}
          placeholder={info.title ?? t("media.untitled")}
          aria-label={t("add.saveAs")}
          title={t("add.rename")}
          spellcheck="false" />
        <span class="muted small">
          {[info.site, info.uploader, duration(info.duration)].filter(Boolean).join(" · ")}
        </span>
      {/if}
    </div>
  </div>

  <div class="options">
    <div class="segmented" role="radiogroup" aria-label={t("media.kind")}>
      <button type="button" role="radio" aria-checked={kind === "video"} class:on={kind === "video"} onclick={() => (kind = "video")}>
        <Icon name="film" size={14} /> {t("media.video")}
      </button>
      <button type="button" role="radio" aria-checked={kind === "audio"} class:on={kind === "audio"} onclick={() => (kind = "audio")}>
        <Icon name="music" size={14} /> {t("media.audio")}
      </button>
    </div>
    {#if kind === "video"}
      <select bind:value={quality} aria-label={t("media.quality")}>
        <option value="best">{t("media.best")}{!entries && heights.length ? ` (${heightLabel(heights[0])})` : ""}</option>
        {#each heights as h (h)}
          <option value={String(h)}>{heightLabel(h)}</option>
        {/each}
      </select>
    {:else}
      <select bind:value={audioFormat} aria-label={t("media.format")}>
        <option value="mp3">{t("media.mp3")}</option>
        <option value="m4a">{t("media.m4a")}</option>
      </select>
    {/if}
    {#if estimate}
      <span class="muted size">≈ {formatBytes(estimate)}</span>
    {/if}
  </div>

  {#if entries}
    <div class="entries">
      <label class="entry all">
        <input
          type="checkbox"
          checked={selected.size === entries.length && entries.length > 0}
          indeterminate={selected.size > 0 && selected.size < entries.length}
          onchange={toggleAll} />
        <span>{t("media.selectAll", { n: selected.size, total: entries.length })}</span>
      </label>
      <ol>
        {#each entries as e, i (e.url + i)}
          <li>
            <label class="entry">
              <input type="checkbox" checked={selected.has(e.url)} onchange={() => toggle(e.url)} />
              <span class="entry-title" title={e.title ?? e.url}>{e.title ?? e.url}</span>
              <span class="muted small">{duration(e.duration)}</span>
            </label>
          </li>
        {/each}
      </ol>
    </div>
  {/if}
{/if}

<style>
  .box {
    display: flex;
    align-items: center;
    gap: 14px;
    min-height: 72px;
    padding: 12px 14px;
    background: var(--details);
    border: 1px solid var(--border);
    border-radius: 8px;
    min-width: 0;
  }
  .box.empty {
    justify-content: center;
    gap: 8px;
    background: transparent;
    border-style: dashed;
    color: var(--muted);
  }
  .box.failed {
    gap: 10px;
    color: var(--danger, var(--warn));
    font-size: 12px;
  }
  .box.failed :global(svg) {
    flex: none;
  }
  .tools {
    align-items: flex-start;
  }
  .tools-icon,
  .thumb.none {
    flex: none;
    display: grid;
    place-items: center;
    width: 40px;
    height: 40px;
    border-radius: 8px;
    background: var(--accent-soft, var(--hover));
    color: var(--accent);
  }
  .tools-text,
  .video-text {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .install {
    align-self: flex-start;
    margin-top: 6px;
  }
  .meter {
    height: 4px;
    margin-top: 6px;
    border-radius: 2px;
    background: var(--track, var(--border));
    overflow: hidden;
  }
  .meter span {
    display: block;
    height: 100%;
    background: var(--accent);
    transition: width 200ms;
  }
  .thumb {
    flex: none;
    width: 96px;
    height: 54px;
    border-radius: 6px;
    object-fit: cover;
    background: var(--border);
  }
  .thumb.none {
    width: 96px;
    height: 54px;
  }
  .list-title {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  /* Looks like text until hovered or focused, then becomes a field (as in AddDialog). */
  .name {
    margin: -3px -7px;
    padding: 3px 6px;
    border: 1px solid transparent;
    border-radius: 4px;
    background: transparent;
    font-size: 14px;
    font-weight: 600;
    text-overflow: ellipsis;
  }
  .name::placeholder {
    color: var(--text);
    opacity: 1;
  }
  .name:hover {
    border-color: var(--field-border);
    background: var(--field);
  }
  .name:focus {
    border-color: var(--field-border);
    border-bottom: 2px solid var(--accent);
    background: var(--field);
    outline: none;
  }
  .name:focus::placeholder {
    color: var(--muted);
  }
  .options {
    display: flex;
    align-items: center;
    gap: 10px;
    flex-wrap: wrap;
  }
  .options select {
    min-width: 120px;
  }
  .segmented {
    display: inline-flex;
    padding: 2px;
    gap: 2px;
    border: 1px solid var(--field-border);
    border-radius: 6px;
    background: var(--field);
  }
  .segmented button {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-height: 26px;
    padding: 2px 12px;
    border: none;
    border-radius: 4px;
    background: transparent;
    color: var(--text);
    font: inherit;
    cursor: pointer;
  }
  .segmented button:hover {
    background: var(--hover);
  }
  .segmented button.on {
    background: var(--accent);
    color: var(--on-accent, #fff);
  }
  .size {
    margin-left: auto;
    font-variant-numeric: tabular-nums;
  }
  .entries {
    border: 1px solid var(--border);
    border-radius: 8px;
    overflow: hidden;
  }
  .entries ol {
    list-style: none;
    margin: 0;
    padding: 0;
    max-height: 200px;
    overflow-y: auto;
  }
  .entry {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 6px 12px;
    font-size: 13px;
    cursor: pointer;
  }
  .entry:hover {
    background: var(--hover);
  }
  .entry.all {
    border-bottom: 1px solid var(--border);
    background: var(--details);
    font-weight: 600;
  }
  .entry input {
    flex: none;
    width: auto;
    margin: 0;
  }
  .entry-title {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .muted {
    color: var(--muted);
  }
  .small {
    font-size: 12px;
  }
  .error {
    display: inline-flex;
    align-items: flex-start;
    gap: 5px;
    color: var(--danger, var(--warn));
  }
  .clamp {
    display: -webkit-box;
    -webkit-box-orient: vertical;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    overflow: hidden;
    overflow-wrap: anywhere;
  }
</style>
