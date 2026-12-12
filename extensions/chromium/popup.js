/* Transfer Console browser relay — shared by Brave/Chrome and Firefox. */
(() => {
  "use strict";

  const BRIDGE = "http://127.0.0.1:8765";
  const PRESETS = {
    best: "bv*+ba/b",
    "1080": "bv*[height<=1080]+ba/b",
    "720": "bv*[height<=720]+ba/b",
    audio: "ba/b",
  };
  const api = globalThis.browser ?? globalThis.chrome;
  const params = new URLSearchParams(location.search);
  const DEMO = params.get("demo") || (!api?.tabs?.query ? "ready" : null);

  const $ = (id) => document.getElementById(id);
  const els = {
    console: $("console"),
    status: $("status"),
    statusText: $("status-text"),
    loading: $("loading"),
    loadingUrl: $("loading-url"),
    offline: $("offline"),
    error: $("error"),
    errorText: $("error-text"),
    ready: $("ready"),
    sent: $("sent"),
    thumb: $("thumb"),
    thumbImg: $("thumb-img"),
    title: $("title"),
    sub: $("sub"),
    count: $("format-count"),
    matrix: $("matrix"),
    selector: $("selector"),
    dest: $("dest"),
    download: $("download"),
    jobId: $("job-id"),
    sentTitle: $("sent-title"),
    sentSummary: $("sent-summary"),
    toast: $("toast"),
  };

  const state = {
    url: "",
    info: null,
    health: null,
    pinned: null,
    preset: "best",
    sending: false,
  };

  function show(id) {
    for (const section of ["loading", "offline", "error", "ready", "sent"]) {
      els[section].hidden = section !== id;
    }
  }

  function setStatus(text, tone) {
    els.statusText.textContent = text;
    els.status.className = "status" + (tone ? " " + tone : "");
  }

  function toast(message) {
    els.toast.textContent = message;
    els.toast.classList.add("show");
    clearTimeout(toast.timer);
    toast.timer = setTimeout(() => els.toast.classList.remove("show"), 3200);
  }

  async function activeTabUrl() {
    try {
      const tabs = await api.tabs.query({ active: true, currentWindow: true });
      return tabs && tabs[0] ? tabs[0].url : null;
    } catch {
      return null;
    }
  }

  async function health() {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), 1500);
    try {
      const response = await fetch(BRIDGE + "/health", {
        signal: controller.signal,
        headers: { "X-Ytdlp-Bridge": "1" },
      });
      if (!response.ok) throw new Error("HTTP " + response.status);
      return await response.json();
    } finally {
      clearTimeout(timer);
    }
  }

  async function post(path, body) {
    const response = await fetch(BRIDGE + path, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "X-Ytdlp-Bridge": "1",
      },
      body: JSON.stringify(body),
    });
    let data = null;
    try {
      data = await response.json();
    } catch {
      throw new Error("The bridge returned an unreadable response.");
    }
    if (!response.ok || !data || !data.ok) {
      throw new Error((data && data.error) || "Bridge error " + response.status);
    }
    return data;
  }

  function heightOf(format) {
    if (typeof format.height === "number") return format.height;
    const match = /x(\d+)/.exec(format.resolution || "");
    return match ? Number(match[1]) : 0;
  }

  function formatRank(format) {
    return format.vcodec === "none" ? -1 : heightOf(format);
  }

  function isVideoOnly(format) {
    return format.vcodec !== "none" && format.acodec === "none";
  }

  function isAudioOnly(format) {
    return format.vcodec === "none";
  }

  function pinSelector(format) {
    // A video-only stream needs its own audio; a bare video id would download
    // silently without sound. Audio-only and muxed rows are pinned as-is.
    return isVideoOnly(format) ? format.format_id + "+ba" : format.format_id;
  }

  function renderFormats(info) {
    const formats = Array.isArray(info.formats) ? info.formats.slice() : [];
    formats.sort((a, b) => formatRank(b) - formatRank(a));
    els.matrix.textContent = "";
    els.count.textContent = String(formats.length);
    if (!formats.length) {
      throw new Error("The console returned no downloadable formats.");
    }
    for (const format of formats.slice(0, 40)) {
      const row = document.createElement("button");
      row.type = "button";
      row.className = "row";
      row.setAttribute("role", "radio");
      row.setAttribute("aria-checked", "false");
      row.dataset.id = format.format_id;

      const kind = isAudioOnly(format)
        ? "AUDIO ONLY"
        : isVideoOnly(format)
          ? "VIDEO ONLY"
          : "MUXED";
      const tag = format.resolution || (isAudioOnly(format) ? "AUDIO" : "MEDIA");
      const codecs = (format.codecs || "")
        .replace(/\s*\((?:video|audio)\)\s*$/, "")
        .trim();
      const detailText = [codecs, format.note].filter(Boolean).join(" · ");

      const f = document.createElement("span");
      f.className = "f";
      const name = document.createElement("b");
      name.textContent = tag;
      const detail = document.createElement("span");
      const kindEl = document.createElement("em");
      kindEl.className = "kind";
      kindEl.textContent = kind;
      detail.append(kindEl);
      if (detailText) detail.append(document.createTextNode(" · " + detailText));
      f.append(name, detail);

      const size = document.createElement("span");
      size.className = "s";
      size.textContent = format.filesize_label || "~";

      const ext = document.createElement("span");
      ext.className = "e";
      ext.textContent = (format.ext || "").toUpperCase();

      row.append(f, size, ext);
      row.addEventListener("click", () => {
        state.pinned = format.format_id;
        state.preset = null;
        els.selector.value = pinSelector(format);
        syncSelection();
      });
      els.matrix.append(row);
    }
    syncSelection();
  }

  function syncSelection() {
    for (const chip of document.querySelectorAll(".chip")) {
      chip.classList.toggle("on", chip.dataset.preset === state.preset);
    }
    for (const row of els.matrix.querySelectorAll(".row")) {
      const on = row.dataset.id === state.pinned;
      row.classList.toggle("on", on);
      row.setAttribute("aria-checked", on ? "true" : "false");
    }
  }

  function renderReady(info, healthInfo) {
    state.info = info;
    state.health = healthInfo;
    els.title.textContent = info.title || "Untitled";
    const meta = [info.uploader, info.duration_label, info.extractor]
      .filter(Boolean)
      .join(" · ");
    els.sub.textContent = meta || info.url || "";

    if (info.thumbnail) {
      els.thumb.hidden = false;
      els.thumbImg.referrerPolicy = "no-referrer";
      els.thumbImg.src = info.thumbnail;
      els.thumbImg.onerror = () => { els.thumb.hidden = true; };
    } else {
      els.thumb.hidden = true;
    }

    const limit = healthInfo && healthInfo.max_parallel
      ? healthInfo.max_parallel
      : 2;
    const active = healthInfo && healthInfo.active ? healthInfo.active : 0;
    els.dest.textContent =
      "Downloads · resume ON · limit " + limit + " · " + active + " active";

    state.pinned = null;
    state.preset = "best";
    els.selector.value = PRESETS.best;
    renderFormats(info);
    els.download.disabled = false;
    setStatus("ONLINE", "on");
    show("ready");
  }

  function showOffline() {
    setStatus("OFFLINE", "err");
    show("offline");
  }

  function showError(message) {
    setStatus("ERROR", "err");
    els.errorText.textContent = message;
    show("error");
  }

  async function boot() {
    setStatus("CONNECTING", "busy");
    show("loading");

    if (DEMO) return demoBoot();

    const url = await activeTabUrl();
    if (!url || !/^https?:/i.test(url)) {
      showError("Open a video or audio page in this tab first.");
      return;
    }
    state.url = url;
    els.loadingUrl.textContent = url;

    try {
      const healthInfo = await health();
      const info = await post("/probe", { url });
      renderReady(info, healthInfo);
    } catch (error) {
      if (error && error.name === "AbortError") {
        showOffline();
      } else if (error instanceof TypeError) {
        showOffline();
      } else {
        showError(error.message || String(error));
      }
    }
  }

  async function download() {
    if (state.sending) return;
    const selector = els.selector.value.trim() || PRESETS.best;
    if (!state.url) return;

    if (DEMO) {
      state.sending = true;
      els.download.disabled = true;
      els.download.textContent = "SENDING…";
      await new Promise((resolve) => setTimeout(resolve, 500));
      state.sending = false;
      els.download.textContent = "DOWNLOAD";
      showSent({ id: 3, title: state.info.title, summary: "1080p · merge" });
      return;
    }

    state.sending = true;
    els.download.disabled = true;
    els.download.textContent = "SENDING…";
    setStatus("SENDING", "busy");
    try {
      const result = await post("/enqueue", { url: state.url, selector });
      showSent(result);
    } catch (error) {
      if (error instanceof TypeError) {
        showOffline();
      } else {
        toast(error.message || String(error));
        setStatus("ONLINE", "on");
      }
      els.download.disabled = false;
      els.download.textContent = "DOWNLOAD";
    } finally {
      state.sending = false;
    }
  }

  function showSent(result) {
    const id = Number(result.id) || 0;
    els.jobId.textContent = String(id).padStart(2, "0");
    els.sentTitle.textContent = result.title || state.info?.title || "Queued";
    els.sentSummary.textContent = result.summary || "Sent to the transfer queue.";
    setStatus("ONLINE", "on");
    show("sent");
  }

  const DEMO_INFO = {
    ok: true,
    url: "https://www.youtube.com/watch?v=4TqZZrLD6jI",
    title: "Jilla — Tamil full movie (remastered)",
    uploader: "Super Good Films",
    duration_label: "2:49:24",
    extractor: "youtube",
    thumbnail: "",
    formats: [
      { format_id: "313", ext: "webm", protocol: "https", resolution: "3840x2160", height: 2160, codecs: "AV1 (video)", vcodec: "av01", acodec: "none", filesize_label: "2.9 GB" },
      { format_id: "137", ext: "mp4", protocol: "https", resolution: "1920x1080", height: 1080, codecs: "H.264 (video)", vcodec: "avc1", acodec: "none", filesize_label: "2.8 GB" },
      { format_id: "136", ext: "mp4", protocol: "https", resolution: "1280x720", height: 720, codecs: "H.264 (video)", vcodec: "avc1", acodec: "none", filesize_label: "1.1 GB" },
      { format_id: "135", ext: "mp4", protocol: "https", resolution: "854x480", height: 480, codecs: "H.264 + AAC", vcodec: "avc1", acodec: "mp4a", filesize_label: "512 MB" },
      { format_id: "251", ext: "webm", protocol: "https", resolution: "", height: 0, codecs: "Opus 143k", vcodec: "none", acodec: "opus", filesize_label: "174 MB" },
    ],
  };

  function demoBoot() {
    if (DEMO === "offline") return showOffline();
    if (DEMO === "error") return showError("The page did not expose a playable video.");
    if (DEMO === "loading") {
      els.loadingUrl.textContent = "https://www.youtube.com/watch?v=4TqZZrLD6jI";
      return;
    }
    state.url = DEMO_INFO.url;
    renderReady(DEMO_INFO, { max_parallel: 4, active: 2 });
    if (DEMO === "sent") {
      showSent({ id: 3, title: DEMO_INFO.title, summary: "137+140 · 1080p · merge → mp4" });
    }
  }

  for (const chip of document.querySelectorAll(".chip")) {
    chip.addEventListener("click", () => {
      const preset = chip.dataset.preset;
      if (preset === "custom") {
        state.preset = "custom";
        state.pinned = null;
        syncSelection();
        els.selector.focus();
        els.selector.select();
        return;
      }
      state.preset = preset;
      state.pinned = null;
      els.selector.value = PRESETS[preset];
      syncSelection();
    });
  }

  els.selector.addEventListener("input", () => {
    const value = els.selector.value.trim();
    const match = Object.keys(PRESETS).find((key) => PRESETS[key] === value);
    state.preset = match || "custom";
    state.pinned = null;
    syncSelection();
  });

  els.selector.addEventListener("keydown", (event) => {
    if (event.key === "Enter") {
      event.preventDefault();
      download();
    }
  });

  els.download.addEventListener("click", download);
  $("retry").addEventListener("click", boot);
  $("error-retry").addEventListener("click", boot);
  $("again").addEventListener("click", boot);
  $("close").addEventListener("click", () => window.close());

  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape") window.close();
  });

  boot();
})();
