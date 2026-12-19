// MaaC Browser Playground — Main UI Controller & Web Audio Playback Engine

(() => {
  const $ = (id) => document.getElementById(id);

  const el = {
    versionPill: $("versionPill"),
    templateStrip: $("templateStrip"),
    templateDesc: $("templateDesc"),
    seasonalDiffBtn: $("seasonalDiffBtn"),
    importMidiBtn: $("importMidiBtn"),
    midiFileInput: $("midiFileInput"),
    copySourceBtn: $("copySourceBtn"),
    resetBtn: $("resetBtn"),
    dirtyPill: $("dirtyPill"),
    cursorPill: $("cursorPill"),
    editorDropZone: $("editorDropZone"),
    lineGutter: $("lineGutter"),
    codeEditor: $("codeEditor"),
    errorBanner: $("errorBanner"),
    errorText: $("errorText"),
    errorJumpBtn: $("errorJumpBtn"),
    renderPlayBtn: $("renderPlayBtn"),
    stopBtn: $("stopBtn"),
    loopWrapToggle: $("loopWrapToggle"),
    loopPlayToggle: $("loopPlayToggle"),
    analyzeToggle: $("analyzeToggle"),
    renderTimingPill: $("renderTimingPill"),
    waveformBox: $("waveformBox"),
    waveformCanvas: $("waveformCanvas"),
    waveformEmpty: $("waveformEmpty"),
    playTimeText: $("playTimeText"),
    scoreStatsText: $("scoreStatsText"),
    dlOggBtn: $("dlOggBtn"),
    dlWav16Btn: $("dlWav16Btn"),
    dlWav32Btn: $("dlWav32Btn"),
    dlMidiBtn: $("dlMidiBtn"),
    sfxCard: $("sfxCard"),
    sfxTrimToggle: $("sfxTrimToggle"),
    sfxJitterToggle: $("sfxJitterToggle"),
    sfxVarSelect: $("sfxVarSelect"),
    sfxGrid: $("sfxGrid"),
    findingsCountPill: $("findingsCountPill"),
    kpiLufs: $("kpiLufs"),
    kpiPeak: $("kpiPeak"),
    kpiCrest: $("kpiCrest"),
    kpiStereo: $("kpiStereo"),
    spectrumBars: $("spectrumBars"),
    findingsList: $("findingsList"),
    sourcesDetails: $("sourcesDetails"),
    sourcesTableBody: $("sourcesTableBody"),
    cliHintText: $("cliHintText"),
    copyCliBtn: $("copyCliBtn"),
    shareBtn: $("shareBtn"),
    toast: $("toast"),
    extStatusPill: $("extStatusPill"),
    sf2PickBtn: $("sf2PickBtn"),
    sf2FileInput: $("sf2FileInput"),
    sf2PresetSelect: $("sf2PresetSelect"),
    sf2NodeSelect: $("sf2NodeSelect"),
    sf2ApplyBtn: $("sf2ApplyBtn"),
    sf2ClearBtn: $("sf2ClearBtn"),
    midiConnectBtn: $("midiConnectBtn"),
    midiPortSelect: $("midiPortSelect"),
    midiNodeSelect: $("midiNodeSelect"),
    midiStreamBtn: $("midiStreamBtn"),
    wamUrlInput: $("wamUrlInput"),
    wamLoadBtn: $("wamLoadBtn"),
    wamPlayBtn: $("wamPlayBtn"),
    wamUnloadBtn: $("wamUnloadBtn"),
    extFootnote: $("extFootnote"),
  };

  const TEMPLATE_SHORT_LABELS = {
    "town-loop": "Town Loop",
    "town-holiday": "Holiday Diff",
    "lofi-cafe": "Lo-Fi Rain",
    "cyber-synth": "Cyber Synth",
    "epic-orchestra": "Grand Orchestra",
    "sfx-pack": "SFX Pack",
    hello: "Piano Starter",
    "game-bgm": "16-Bar Orch.",
    christmas: "16-Bar Xmas",
    "game-stems": "Game Stems",
  };

  const BAND_LABELS = ["31", "63", "125", "250", "500", "1k", "2k", "4k", "8k", "16k"];

  let worker = null;
  let nextReqId = 1;
  const pending = new Map();

  let templates = [];
  let activeTemplateId = "game-bgm";
  let lastRenderedSource = null;
  let lastRenderedLoopWrap = null;
  let lastMeta = null;
  let lastPeaks = null;
  let lastErrorLine = null;
  let busy = false;
  let extPlugins = null;
  let sf2OverrideActive = false;
  let renderGen = 0;
  let playbackGen = 0;
  let importGen = 0;

  // Web Audio state
  let audioCtx = null;
  let currentBuffer = null;
  let currentSource = null;
  let isPlaying = false;
  let playStartCtxTime = 0;
  let playOffsetSec = 0;
  let rafId = null;
  let sfxSource = null;

  function showToast(msg) {
    el.toast.textContent = msg;
    el.toast.classList.add("visible");
    clearTimeout(showToast._timer);
    showToast._timer = setTimeout(() => el.toast.classList.remove("visible"), 2400);
  }

  function rejectAllPending(err) {
    for (const [id, entry] of pending.entries()) {
      pending.delete(id);
      entry.reject(err);
    }
  }

  function workerCall(type, payload = {}, transfer = []) {
    return new Promise((resolve, reject) => {
      if (!worker) {
        reject({ ok: false, code: "E_WORKER", message: "WASM worker is not initialized" });
        return;
      }
      const id = nextReqId++;
      pending.set(id, { resolve, reject });
      try {
        worker.postMessage({ id, type, payload }, transfer);
      } catch (err) {
        pending.delete(id);
        reject({ ok: false, code: "E_WORKER", message: err && err.message ? err.message : String(err) });
      }
    });
  }

  function formatTime(sec) {
    if (!Number.isFinite(sec) || sec < 0) sec = 0;
    const mins = Math.floor(sec / 60);
    const rem = sec - mins * 60;
    const whole = Math.floor(rem);
    const tenths = Math.floor((rem - whole) * 10);
    return `${String(mins).padStart(2, "0")}:${String(whole).padStart(2, "0")}.${tenths}`;
  }

  let lastGutterLines = 0;

  function updateGutter() {
    const val = el.codeEditor.value;
    let lines = 1;
    for (let idx = val.indexOf("\n"); idx !== -1; idx = val.indexOf("\n", idx + 1)) {
      lines++;
    }
    if (lines !== lastGutterLines) {
      lastGutterLines = lines;
      const nums = new Array(lines);
      for (let i = 0; i < lines; i++) nums[i] = i + 1;
      el.lineGutter.textContent = nums.join("\n");
    }
    el.lineGutter.scrollTop = el.codeEditor.scrollTop;
  }

  function updateCursor() {
    const pos = el.codeEditor.selectionStart || 0;
    const before = el.codeEditor.value.slice(0, pos);
    const parts = before.split("\n");
    el.cursorPill.textContent = `Ln ${parts.length}, Col ${parts[parts.length - 1].length + 1}`;
  }

  function updateDirtyState() {
    const dirty =
      lastRenderedSource !== el.codeEditor.value ||
      lastRenderedLoopWrap !== el.loopWrapToggle.checked;
    if (lastRenderedSource === null) {
      el.dirtyPill.textContent = "Not rendered";
      el.dirtyPill.className = "pill";
    } else if (dirty) {
      el.dirtyPill.textContent = "Edited · Cmd+Enter";
      el.dirtyPill.className = "pill warn";
    } else {
      el.dirtyPill.textContent = "Synced";
      el.dirtyPill.className = "pill ok";
    }
    if (!busy && worker) {
      el.renderPlayBtn.textContent =
        isPlaying && !dirty ? "↻ Restart" : dirty || !currentBuffer ? "▶ Render & Play" : "▶ Play";
    }
  }

  function showError(err) {
    lastErrorLine = err && err.line ? err.line : null;
    const loc = err && err.line ? ` (line ${err.line}${err.col ? ":" + err.col : ""})` : "";
    el.errorText.textContent = `${err.code || "ERROR"}${loc}: ${err.message || String(err)}`;
    el.errorBanner.classList.add("visible");
    el.errorJumpBtn.classList.toggle("hidden", !lastErrorLine);
  }

  function clearError() {
    lastErrorLine = null;
    el.errorBanner.classList.remove("visible");
  }

  function jumpToLine(lineNum) {
    const lines = el.codeEditor.value.split("\n");
    const target = Math.max(1, Math.min(lineNum, lines.length));
    let offset = 0;
    for (let i = 0; i < target - 1; i++) offset += lines[i].length + 1;
    el.codeEditor.focus();
    el.codeEditor.setSelectionRange(offset, offset + lines[target - 1].length);
    const lineHeight = 19.5;
    el.codeEditor.scrollTop = Math.max(0, (target - 4) * lineHeight);
    el.lineGutter.scrollTop = el.codeEditor.scrollTop;
    updateCursor();
  }

  function setBusy(flag, label) {
    busy = flag;
    el.renderPlayBtn.disabled = flag || !worker;
    el.dlOggBtn.disabled = flag || !worker;
    el.dlWav16Btn.disabled = flag || !worker;
    el.dlWav32Btn.disabled = flag || !worker;
    el.dlMidiBtn.disabled = flag || !worker;
    if (el.sf2PickBtn) el.sf2PickBtn.disabled = flag || !worker;
    if (el.sf2ApplyBtn) el.sf2ApplyBtn.disabled = flag || !worker || !extPlugins || !extPlugins.sf2Bytes;
    if (el.sf2ClearBtn) el.sf2ClearBtn.disabled = flag || !worker;
    if (el.midiConnectBtn) el.midiConnectBtn.disabled = flag || !worker;
    if (el.wamLoadBtn) el.wamLoadBtn.disabled = flag || !worker;
    if (flag) {
      el.renderPlayBtn.textContent = label || "Rendering…";
      el.renderTimingPill.textContent = label || "Working…";
      el.renderTimingPill.className = "pill warn";
    } else {
      updateDirtyState();
    }
  }

  function ensureAudioContext() {
    if (!audioCtx) {
      const Ctx = window.AudioContext || window.webkitAudioContext;
      audioCtx = new Ctx();
    }
    if (audioCtx.state === "suspended") {
      try {
        audioCtx.resume().catch(() => {});
      } catch (_) {}
    }
    return audioCtx;
  }

  function stopPlayback() {
    playbackGen++;
    if (currentSource) {
      try {
        currentSource.onended = null;
        currentSource.stop();
        currentSource.disconnect();
      } catch (_) {}
      currentSource = null;
    }
    isPlaying = false;
    el.stopBtn.disabled = true;
    if (rafId) {
      cancelAnimationFrame(rafId);
      rafId = null;
    }
    drawWaveform(0);
    if (currentBuffer) {
      el.playTimeText.textContent = `00:00.0 / ${formatTime(currentBuffer.duration)}`;
    }
    updateDirtyState();
  }

  async function startPlayback(offsetSec = 0) {
    if (!currentBuffer) return;
    const ctx = ensureAudioContext();
    const targetBuf = currentBuffer;
    stopPlayback();
    const myPlayGen = ++playbackGen;

    if (ctx.state === "suspended") {
      try {
        await ctx.resume();
      } catch (_) {}
    }
    if (myPlayGen !== playbackGen || currentBuffer !== targetBuf) return;

    const src = ctx.createBufferSource();
    src.buffer = targetBuf;
    src.loop = el.loopPlayToggle.checked;
    if (src.loop && lastMeta && lastMeta.loop_wrapped) {
      src.loopStart = 0;
      src.loopEnd = targetBuf.duration;
    }
    src.connect(ctx.destination);

    const clampedOffset = Math.max(0, Math.min(offsetSec, Math.max(0, targetBuf.duration - 0.01)));
    playOffsetSec = clampedOffset;
    playStartCtxTime = ctx.currentTime;
    isPlaying = true;
    currentSource = src;
    el.stopBtn.disabled = false;

    src.onended = () => {
      if (currentSource === src) {
        stopPlayback();
      }
    };

    src.start(0, clampedOffset);
    updateDirtyState();

    const tick = () => {
      if (!isPlaying || !currentBuffer) return;
      const elapsed = audioCtx.currentTime - playStartCtxTime;
      let pos = playOffsetSec + elapsed;
      if (el.loopPlayToggle.checked && currentBuffer.duration > 0) {
        pos = pos % currentBuffer.duration;
      } else if (pos >= currentBuffer.duration) {
        pos = currentBuffer.duration;
      }
      el.playTimeText.textContent = `${formatTime(pos)} / ${formatTime(currentBuffer.duration)}`;
      drawWaveform(currentBuffer.duration > 0 ? pos / currentBuffer.duration : 0);
      rafId = requestAnimationFrame(tick);
    };
    rafId = requestAnimationFrame(tick);
  }

  function stopExternalStreams() {
    if (!extPlugins) return;
    if (extPlugins.midiStreaming) {
      extPlugins.stopMidiStream();
      if (el.midiStreamBtn) el.midiStreamBtn.textContent = "▶ Stream MIDI";
    }
    if (extPlugins.wamPlaying) {
      extPlugins.stopWam2Stream();
      if (el.wamPlayBtn) el.wamPlayBtn.textContent = "▶ Drive";
    }
  }

  function resetSf2UiState() {
    if (sf2OverrideActive) {
      lastRenderedSource = null;
    }
    sf2OverrideActive = false;
    if (extPlugins) extPlugins.clearSf2Override();
    if (el.sf2ClearBtn) el.sf2ClearBtn.classList.add("hidden");
  }

  function buildAudioBuffer(pcm, sampleRate, channels) {
    const ctx = ensureAudioContext();
    const frames = Math.floor(pcm.length / channels);
    const buf = ctx.createBuffer(channels, Math.max(1, frames), sampleRate);
    for (let c = 0; c < channels; c++) {
      const chData = buf.getChannelData(c);
      for (let f = 0; f < frames; f++) {
        chData[f] = pcm[f * channels + c];
      }
    }
    return buf;
  }

  function computePeaks(pcm, channels, buckets = 360) {
    const frames = Math.floor(pcm.length / channels);
    const mins = new Float32Array(buckets);
    const maxs = new Float32Array(buckets);
    if (frames === 0) return { mins, maxs };
    for (let b = 0; b < buckets; b++) {
      const fStart = Math.floor((b * frames) / buckets);
      const fEnd = Math.max(fStart + 1, Math.floor(((b + 1) * frames) / buckets));
      let mn = 0;
      let mx = 0;
      for (let f = fStart; f < fEnd && f < frames; f++) {
        let s = 0;
        for (let c = 0; c < channels; c++) s += pcm[f * channels + c];
        s /= channels;
        if (s < mn) mn = s;
        if (s > mx) mx = s;
      }
      mins[b] = mn;
      maxs[b] = mx;
    }
    return { mins, maxs };
  }

  // Cached waveform offscreen layers & dimensions to avoid 60 fps reflows and bar redraws.
  let waveformWidth = 0;
  let waveformHeight = 0;
  let waveformDpr = 1;
  let waveformMetricsReady = false;
  let waveformObserverAttached = false;
  let waveformCtx = null;
  let waveformMonoFont = null;
  let waveformBaseCanvas = null;
  let waveformPlayedCanvas = null;
  let waveformCachePeaks = null;
  let waveformCacheMeta = null;
  let waveformCacheW = 0;
  let waveformCacheH = 0;
  let waveformLastPlayheadNorm = 0;

  function syncWaveformMetrics() {
    const canvas = el.waveformCanvas;
    if (!canvas) return;
    const rect = canvas.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return;
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const width = Math.max(1, Math.round(rect.width * dpr));
    const height = Math.max(1, Math.round(rect.height * dpr));
    waveformDpr = dpr;
    waveformWidth = width;
    waveformHeight = height;
    waveformMetricsReady = true;
    if (canvas.width !== width || canvas.height !== height) {
      canvas.width = width;
      canvas.height = height;
    }
  }

  function ensureWaveformObserver() {
    if (waveformObserverAttached || !el.waveformCanvas) return;
    waveformObserverAttached = true;
    if (typeof ResizeObserver === "function") {
      const ro = new ResizeObserver(() => {
        syncWaveformMetrics();
        drawWaveform(waveformLastPlayheadNorm);
      });
      ro.observe(el.waveformCanvas);
    }
    window.addEventListener("resize", () => {
      syncWaveformMetrics();
    });
  }

  function renderWaveformLayer(canvas, width, height, dpr, barColor) {
    if (canvas.width !== width || canvas.height !== height) {
      canvas.width = width;
      canvas.height = height;
    }
    const ctx = canvas.getContext("2d");
    ctx.clearRect(0, 0, width, height);

    // Center line
    ctx.strokeStyle = "#1f293d";
    ctx.lineWidth = Math.max(1, dpr);
    ctx.beginPath();
    ctx.moveTo(0, height / 2);
    ctx.lineTo(width, height / 2);
    ctx.stroke();

    if (!lastPeaks || !lastMeta) return;

    // Region overlays
    if (lastMeta.regions && lastMeta.regions.length > 0 && lastMeta.frames > 0) {
      const palette = [
        "rgba(56, 189, 248, 0.10)",
        "rgba(167, 139, 250, 0.10)",
        "rgba(52, 211, 153, 0.10)",
        "rgba(251, 191, 36, 0.10)",
      ];
      if (!waveformMonoFont) {
        waveformMonoFont =
          getComputedStyle(document.body).getPropertyValue("--mono").trim() || "monospace";
      }
      ctx.font = `${Math.round(10 * dpr)}px ${waveformMonoFont}`;
      lastMeta.regions.forEach((reg, idx) => {
        const x1 = (reg.start_frame / lastMeta.frames) * width;
        const x2 = Math.min(width, (reg.end_frame / lastMeta.frames) * width);
        if (x2 <= x1) return;
        ctx.fillStyle = palette[idx % palette.length];
        ctx.fillRect(x1, 0, x2 - x1, height);
        ctx.strokeStyle = "rgba(148, 163, 184, 0.28)";
        ctx.beginPath();
        ctx.moveTo(x1, 0);
        ctx.lineTo(x1, height);
        ctx.stroke();
        ctx.fillStyle = "rgba(226, 232, 240, 0.85)";
        ctx.fillText(reg.id, x1 + 4 * dpr, 13 * dpr);
      });
    }

    // Waveform bars
    const { mins, maxs } = lastPeaks;
    const count = mins.length;
    const barW = width / count;
    const midY = height / 2;
    const amp = height * 0.44;
    const rectW = Math.max(1, barW - dpr * 0.6);

    ctx.fillStyle = barColor;
    for (let i = 0; i < count; i++) {
      const x = i * barW;
      const yTop = midY - Math.min(1, maxs[i]) * amp;
      const yBot = midY - Math.max(-1, mins[i]) * amp;
      const h = Math.max(dpr, yBot - yTop);
      ctx.fillRect(x, yTop, rectW, h);
    }
  }

  function drawWaveform(playheadNorm = 0) {
    waveformLastPlayheadNorm = playheadNorm;
    const canvas = el.waveformCanvas;
    ensureWaveformObserver();
    if (!waveformMetricsReady) {
      syncWaveformMetrics();
    }
    const width = waveformWidth;
    const height = waveformHeight;
    const dpr = waveformDpr;
    if (width <= 0 || height <= 0) return;

    if (!waveformBaseCanvas) waveformBaseCanvas = document.createElement("canvas");
    if (!waveformPlayedCanvas) waveformPlayedCanvas = document.createElement("canvas");

    if (
      waveformCachePeaks !== lastPeaks ||
      waveformCacheMeta !== lastMeta ||
      waveformCacheW !== width ||
      waveformCacheH !== height
    ) {
      renderWaveformLayer(waveformBaseCanvas, width, height, dpr, "#38bdf8");
      renderWaveformLayer(waveformPlayedCanvas, width, height, dpr, "#34d399");
      waveformCachePeaks = lastPeaks;
      waveformCacheMeta = lastMeta;
      waveformCacheW = width;
      waveformCacheH = height;
    }

    if (!waveformCtx) waveformCtx = canvas.getContext("2d");
    const ctx = waveformCtx;
    ctx.clearRect(0, 0, width, height);

    const playX = playheadNorm * width;
    if (isPlaying && lastPeaks && lastMeta && playX > 0) {
      const splitX = Math.max(0, Math.min(width, Math.round(playX)));
      if (splitX > 0) {
        ctx.drawImage(waveformPlayedCanvas, 0, 0, splitX, height, 0, 0, splitX, height);
      }
      if (splitX < width) {
        ctx.drawImage(
          waveformBaseCanvas,
          splitX,
          0,
          width - splitX,
          height,
          splitX,
          0,
          width - splitX,
          height
        );
      }
    } else {
      ctx.drawImage(waveformBaseCanvas, 0, 0);
    }

    // Playhead
    if (lastPeaks && lastMeta && (isPlaying || playheadNorm > 0)) {
      ctx.strokeStyle = "#f8fafc";
      ctx.lineWidth = Math.max(1.5, 1.5 * dpr);
      ctx.beginPath();
      ctx.moveTo(playX, 0);
      ctx.lineTo(playX, height);
      ctx.stroke();
    }
  }

  function renderAnalysisUI(meta) {
    const a = meta.analysis;
    if (!a) {
      el.findingsCountPill.textContent = "Analyze Off";
      el.findingsCountPill.className = "pill";
      el.kpiLufs.textContent = "—";
      el.kpiPeak.textContent = "—";
      el.kpiCrest.textContent = "—";
      el.kpiStereo.textContent = "—";
      el.spectrumBars.innerHTML = "";
      el.findingsList.innerHTML =
        '<div class="finding">Enable the Analyze toggle to measure LUFS, True Peak, spectrum, and mix findings.</div>';
      el.sourcesDetails.classList.add("hidden");
      return;
    }

    const fmtDb = (v, unit) =>
      v === null || v === undefined || !Number.isFinite(v) ? "—" : `${v.toFixed(1)} ${unit}`;

    el.kpiLufs.textContent = fmtDb(a.integrated_lufs, "LUFS");
    el.kpiLufs.className = "kpi-val";

    el.kpiPeak.textContent = fmtDb(a.true_peak_dbtp, "dBTP");
    el.kpiPeak.className =
      "kpi-val " +
      (a.true_peak_dbtp !== null && a.true_peak_dbtp > -0.5
        ? "err"
        : a.true_peak_dbtp !== null && a.true_peak_dbtp > -1.0
        ? "warn"
        : "ok");

    el.kpiCrest.textContent =
      a.crest_db !== null && a.crest_db !== undefined
        ? `${a.crest_db.toFixed(1)} dB`
        : fmtDb(a.rms_dbfs, "dBFS");
    el.kpiCrest.className = "kpi-val";

    el.kpiStereo.textContent =
      a.stereo_correlation !== null && a.stereo_correlation !== undefined
        ? a.stereo_correlation.toFixed(2)
        : meta.channels === 1
        ? "Mono"
        : "—";
    el.kpiStereo.className =
      "kpi-val " +
      (a.stereo_correlation !== null && a.stereo_correlation < 0 ? "warn" : "ok");

    // 10-octave spectrum
    el.spectrumBars.innerHTML = "";
    BAND_LABELS.forEach((lbl, i) => {
      const db = a.bands_db && a.bands_db[i] !== undefined ? a.bands_db[i] : null;
      const pct =
        db === null || !Number.isFinite(db) ? 4 : Math.max(4, Math.min(100, ((db + 42) / 42) * 100));
      const col = document.createElement("div");
      col.className = "band-col";
      col.title = `${lbl} Hz: ${db === null ? "silent" : db.toFixed(1) + " dB"}`;
      col.innerHTML = `
        <div class="band-bar-wrap"><div class="band-bar" style="height:${pct.toFixed(1)}%"></div></div>
        <div class="band-lbl">${lbl}</div>
      `;
      el.spectrumBars.appendChild(col);
    });

    // Findings
    el.findingsList.innerHTML = "";
    if (!a.findings || a.findings.length === 0) {
      el.findingsCountPill.textContent = "0 findings · clean";
      el.findingsCountPill.className = "pill ok";
      const row = document.createElement("div");
      row.className = "finding ok";
      row.textContent = "✓ No mix issues detected (profile maac.analyze.default/10)";
      el.findingsList.appendChild(row);
    } else {
      const hasErr = a.findings.some((f) => f.severity === "error");
      el.findingsCountPill.textContent = `${a.findings.length} finding${a.findings.length > 1 ? "s" : ""}`;
      el.findingsCountPill.className = `pill ${hasErr ? "err" : "warn"}`;
      a.findings.slice(0, 8).forEach((f) => {
        const row = document.createElement("div");
        row.className = `finding ${f.severity || "warning"}`;
        const tag = `[${f.kind}] ${f.source}`;
        row.innerHTML = `<strong>${escapeHtml(tag)}</strong> <span>${escapeHtml(f.message)}</span>`;
        el.findingsList.appendChild(row);
      });
    }

    // Sources table
    if (a.sources && a.sources.length > 0) {
      el.sourcesDetails.classList.remove("hidden");
      el.sourcesTableBody.innerHTML = "";
      a.sources.forEach((s) => {
        const tr = document.createElement("tr");
        tr.innerHTML = `
          <td>${escapeHtml(s.port)}</td>
          <td>${escapeHtml(s.role)}</td>
          <td>${s.integrated_lufs !== null && s.integrated_lufs !== undefined ? s.integrated_lufs.toFixed(1) : "—"}</td>
          <td>${s.true_peak_dbtp !== null && s.true_peak_dbtp !== undefined ? s.true_peak_dbtp.toFixed(1) : "—"}</td>
        `;
        el.sourcesTableBody.appendChild(tr);
      });
    } else {
      el.sourcesDetails.classList.add("hidden");
    }
  }

  function renderSfxPads(meta) {
    const regions = meta && meta.regions ? meta.regions : [];
    if (regions.length === 0) {
      el.sfxCard.classList.add("hidden");
      return;
    }
    el.sfxCard.classList.remove("hidden");
    el.sfxGrid.innerHTML = "";
    regions.forEach((reg) => {
      const pad = document.createElement("div");
      pad.className = "sfx-pad";
      const dur = Math.max(0, reg.end_seconds - reg.start_seconds).toFixed(2);
      pad.innerHTML = `
        <div class="sfx-pad-top">
          <span class="sfx-pad-name">${escapeHtml(reg.id)}</span>
          <span class="sfx-pad-dur">${dur}s</span>
        </div>
        <div class="sfx-pad-actions">
          <button class="primary sfx-play-btn" data-region="${escapeHtml(reg.id)}">▶ Play</button>
          <button class="sfx-dl-btn" data-region="${escapeHtml(reg.id)}" data-fmt="1" title="Download trimmed OGG">.ogg</button>
          <button class="sfx-dl-btn" data-region="${escapeHtml(reg.id)}" data-fmt="2" title="Download trimmed WAV">.wav</button>
        </div>
      `;
      pad.querySelector(".sfx-play-btn").addEventListener("click", () => auditionSfxPad(reg.id, pad));
      pad.querySelectorAll(".sfx-dl-btn").forEach((btn) => {
        btn.addEventListener("click", () =>
          downloadSfxPad(reg.id, Number(btn.dataset.fmt))
        );
      });
      el.sfxGrid.appendChild(pad);
    });
  }

  async function auditionSfxPad(regionId, padEl) {
    if (!worker) return;
    const ctx = ensureAudioContext();
    const myGen = renderGen;
    try {
      const res = await workerCall("sfx_clip", {
        source: el.codeEditor.value,
        region: regionId,
        variationIndex: Number(el.sfxVarSelect.value || 0),
        formatCode: 0,
        trimSilence: el.sfxTrimToggle.checked,
        pitchJitterCents: el.sfxJitterToggle.checked ? 35.0 : 0.0,
      });
      if (myGen !== renderGen) return;
      const clip = res.meta.clip;
      const buf = buildAudioBuffer(res.pcm, clip.sample_rate_hz, clip.channels);
      if (ctx.state === "suspended") {
        try {
          await ctx.resume();
        } catch (_) {}
      }
      if (myGen !== renderGen) return;
      if (sfxSource) {
        try {
          sfxSource.stop();
        } catch (_) {}
      }
      const src = ctx.createBufferSource();
      src.buffer = buf;
      src.connect(ctx.destination);
      sfxSource = src;
      padEl.classList.add("playing");
      src.onended = () => padEl.classList.remove("playing");
      src.start();
      const shift = clip.pitch_shift_cents
        ? ` · ${clip.pitch_shift_cents > 0 ? "+" : ""}${clip.pitch_shift_cents}c`
        : "";
      showToast(`${clip.id} v${clip.variation}: ${clip.seconds.toFixed(2)}s${shift}`);
    } catch (err) {
      if (myGen === renderGen) showError(err);
    }
  }

  async function downloadSfxPad(regionId, formatCode) {
    if (!worker) return;
    try {
      const variation = Number(el.sfxVarSelect.value || 0);
      const res = await workerCall("sfx_clip", {
        source: el.codeEditor.value,
        region: regionId,
        variationIndex: variation,
        formatCode,
        trimSilence: el.sfxTrimToggle.checked,
        pitchJitterCents: el.sfxJitterToggle.checked ? 35.0 : 0.0,
      });
      const ext = formatCode === 1 ? "ogg" : "wav";
      const mime = formatCode === 1 ? "audio/ogg" : "audio/wav";
      const suffix = variation === 0 ? "" : `_0${variation + 1}`;
      triggerDownload(res.bytes, `${regionId}${suffix}.${ext}`, mime);
      showToast(`Exported ${regionId}${suffix}.${ext} (${(res.bytes.byteLength / 1024).toFixed(1)} KB)`);
    } catch (err) {
      showError(err);
    }
  }

  async function renderAndPlay(autoPlay = true, force = false) {
    if (busy || !worker) return;
    if (autoPlay) {
      ensureAudioContext();
    }
    const source = el.codeEditor.value;
    const loopWrap = el.loopWrapToggle.checked;
    const analyze = el.analyzeToggle.checked;

    // If unchanged and already rendered (and not forced / SF2-overridden), play/restart immediately!
    if (
      !force &&
      !sf2OverrideActive &&
      autoPlay &&
      currentBuffer &&
      lastRenderedSource === source &&
      lastRenderedLoopWrap === loopWrap &&
      (!analyze || (lastMeta && lastMeta.analysis))
    ) {
      await startPlayback(0);
      return;
    }

    const gen = ++renderGen;
    clearError();
    stopPlayback();
    setBusy(true, analyze ? "Rendering & Analyzing…" : "Rendering…");

    try {
      const res = await workerCall("render", { source, loopWrap, analyze });
      if (gen !== renderGen) return;
      sf2OverrideActive = false;
      if (extPlugins) extPlugins.clearSf2Override();
      if (el.sf2ClearBtn) el.sf2ClearBtn.classList.add("hidden");
      lastRenderedSource = source;
      lastRenderedLoopWrap = loopWrap;
      lastMeta = res.meta;
      currentBuffer = buildAudioBuffer(res.pcm, res.meta.sample_rate_hz, res.meta.channels);
      lastPeaks = computePeaks(res.pcm, res.meta.channels);

      el.waveformEmpty.classList.add("hidden");
      el.renderTimingPill.textContent = `${res.elapsedMs} ms · ${Math.round(res.meta.sample_rate_hz / 1000)} kHz ${res.meta.channels === 2 ? "stereo" : "mono"}`;
      el.renderTimingPill.className = "pill ok";
      el.scoreStatsText.textContent = `${res.meta.notes} notes · ${res.meta.hits} hits${res.meta.loop_wrapped ? " · seamless loop" : ""}`;
      el.playTimeText.textContent = `00:00.0 / ${formatTime(currentBuffer.duration)}`;

      drawWaveform(0);
      renderAnalysisUI(res.meta);
      renderSfxPads(res.meta);
      setBusy(false);

      if (autoPlay) {
        await startPlayback(0);
      }
    } catch (err) {
      if (gen !== renderGen) return;
      el.renderTimingPill.textContent = "Error";
      el.renderTimingPill.className = "pill err";
      showError(err);
      setBusy(false);
    }
  }

  function triggerDownload(bytes, filename, mimeType) {
    const blob = new Blob([bytes], { type: mimeType });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = filename;
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }

  async function handleExport(kind) {
    if (busy || !worker) return;
    clearError();
    setBusy(true, `Encoding ${kind}…`);
    try {
      const source = el.codeEditor.value;
      const loopWrap = el.loopWrapToggle.checked;
      const useCachedSf2 =
        sf2OverrideActive &&
        lastRenderedSource === source &&
        lastRenderedLoopWrap === loopWrap;
      const stem = activeTemplateId || "maac_score";
      if (kind === "ogg") {
        const res = useCachedSf2
          ? await workerCall("export_cached_audio", { formatCode: 2 })
          : await workerCall("export_ogg", { source, loopWrap });
        triggerDownload(res.bytes, `${stem}.ogg`, "audio/ogg");
        showToast(`Downloaded ${stem}.ogg (${(res.bytes.byteLength / 1024).toFixed(1)} KB in ${res.elapsedMs} ms)`);
      } else if (kind === "wav16") {
        const res = useCachedSf2
          ? await workerCall("export_cached_audio", { formatCode: 0 })
          : await workerCall("export_wav", { source, format: "pcm16", loopWrap });
        triggerDownload(res.bytes, `${stem}.wav`, "audio/wav");
        showToast(`Downloaded ${stem}.wav (16-bit, ${(res.bytes.byteLength / 1024).toFixed(0)} KB)`);
      } else if (kind === "wav32") {
        const res = useCachedSf2
          ? await workerCall("export_cached_audio", { formatCode: 1 })
          : await workerCall("export_wav", { source, format: "float32", loopWrap });
        triggerDownload(res.bytes, `${stem}_32f.wav`, "audio/wav");
        showToast(`Downloaded ${stem}_32f.wav (${(res.bytes.byteLength / 1024).toFixed(0)} KB)`);
      } else if (kind === "midi") {
        const res = await workerCall("export_midi", { source });
        triggerDownload(res.bytes, `${stem}.mid`, "audio/midi");
        showToast(`Downloaded ${stem}.mid (${(res.bytes.byteLength / 1024).toFixed(1)} KB)`);
      }
      el.renderTimingPill.textContent = lastMeta ? `Ready · ${lastMeta.seconds}s` : "Ready";
      el.renderTimingPill.className = "pill ok";
    } catch (err) {
      showError(err);
      el.renderTimingPill.textContent = "Export Error";
      el.renderTimingPill.className = "pill err";
    } finally {
      setBusy(false);
    }
  }

  async function handleFileImport(file) {
    if (!file || !worker) return;
    const lower = file.name.toLowerCase();
    if (lower.endsWith(".maac")) {
      const myImportGen = ++importGen;
      const text = await file.text();
      if (myImportGen !== importGen) return;
      renderGen++;
      stopPlayback();
      stopExternalStreams();
      resetSf2UiState();
      if (busy) setBusy(false);
      el.codeEditor.value = text;
      clearError();
      updateGutter();
      updateCursor();
      updateDirtyState();
      refreshExternalNodes();
      showToast(`Loaded ${file.name}`);
      return;
    }
    if (lower.endsWith(".sf2")) {
      await handleSf2File(file);
      return;
    }
    if (!lower.endsWith(".mid") && !lower.endsWith(".midi")) {
      showToast("Please select a .mid, .maac, or .sf2 file");
      return;
    }
    const myImportGen = ++importGen;
    clearError();
    try {
      const buf = await file.arrayBuffer();
      if (myImportGen !== importGen) return;
      const stem = file.name.replace(/\.(mid|midi)$/i, "");
      const res = await workerCall("import_midi", { bytes: buf, name: stem }, [buf]);
      if (myImportGen !== importGen) return;
      renderGen++;
      stopPlayback();
      stopExternalStreams();
      resetSf2UiState();
      if (busy) setBusy(false);
      el.codeEditor.value = res.source;
      activeTemplateId = stem;
      updateTemplateTabs();
      el.templateDesc.textContent = `Imported MIDI "${file.name}": ${res.track_count} tracks, ${res.note_count} notes at ${Math.round(res.bpm)} BPM (${res.meter_num}/${res.meter_den})`;
      el.seasonalDiffBtn.classList.add("hidden");
      updateGutter();
      updateCursor();
      updateDirtyState();
      refreshExternalNodes();
      showToast(`Imported ${res.note_count} notes from ${file.name}`);
    } catch (err) {
      if (myImportGen === importGen) showError(err);
    }
  }

  function updateTemplateTabs() {
    el.templateStrip.querySelectorAll(".tpl-tab").forEach((btn) => {
      btn.classList.toggle("active", btn.dataset.id === activeTemplateId);
    });
  }

  function selectTemplate(id, autoReset = true) {
    const tpl = templates.find((t) => t.id === id) || templates[0];
    if (!tpl) return;
    activeTemplateId = tpl.id;
    updateTemplateTabs();
    el.templateDesc.textContent = tpl.description;
    const isCliInitTemplate = ["game-bgm", "game-stems", "sfx-pack", "hello", "christmas"].includes(tpl.id);
    el.cliHintText.textContent = isCliInitTemplate
      ? `maac init --template ${tpl.id} && ${tpl.next_command_hint.replace("<FILE>", "main.maac")}`
      : tpl.next_command_hint.replace("<FILE>", `${tpl.id}.maac`);

    // Seasonal Holiday Diff quick toggle!
    if (tpl.id === "town-loop" || tpl.id === "game-bgm") {
      el.seasonalDiffBtn.classList.remove("hidden");
      el.seasonalDiffBtn.textContent = "+ Add Sleigh Bells (Holiday Diff)";
    } else if (tpl.id === "town-holiday" || tpl.id === "christmas") {
      el.seasonalDiffBtn.classList.remove("hidden");
      el.seasonalDiffBtn.textContent = "← Back to Base BGM";
    } else {
      el.seasonalDiffBtn.classList.add("hidden");
    }

    // Default Loop Wrap off for SFX Pack, on for BGM templates.
    el.loopWrapToggle.checked = tpl.id !== "sfx-pack";
    el.loopPlayToggle.checked = tpl.id !== "sfx-pack";

    resetSf2UiState();

    if (autoReset) {
      renderGen++;
      importGen++;
      stopPlayback();
      stopExternalStreams();
      if (busy) setBusy(false);
      el.codeEditor.value = tpl.source;
      clearError();
      updateGutter();
      updateCursor();
      updateDirtyState();
      refreshExternalNodes();
    }
  }

  async function refreshExternalNodes() {
    if (!extPlugins || !worker) return;
    const nodes = await extPlugins.refreshNodes(el.sf2NodeSelect);
    if (!nodes) return;
    if (el.sf2NodeSelect) el.sf2NodeSelect.disabled = nodes.length === 0;
    if (el.midiNodeSelect) {
      const prev = el.midiNodeSelect.value || "__all__";
      el.midiNodeSelect.innerHTML = `<option value="__all__">All tracks</option>`;
      nodes.forEach((n) => {
        const opt = document.createElement("option");
        opt.value = n;
        opt.textContent = n;
        el.midiNodeSelect.appendChild(opt);
      });
      if (prev === "__all__" || nodes.includes(prev)) el.midiNodeSelect.value = prev;
    }
  }

  async function handleSf2File(file) {
    if (!extPlugins || !file) return;
    clearError();
    try {
      el.extStatusPill.textContent = `Parsing ${file.name}…`;
      el.extStatusPill.className = "pill warn";
      const info = await extPlugins.loadSf2File(file);
      el.sf2PresetSelect.innerHTML = "";
      info.presets.forEach((p, idx) => {
        const opt = document.createElement("option");
        opt.value = `${p.bank}:${p.program}`;
        opt.dataset.name = p.name;
        opt.textContent = `[B${p.bank}:P${p.program}] ${p.name}`;
        if (idx === 0) opt.selected = true;
        el.sf2PresetSelect.appendChild(opt);
      });
      el.sf2PresetSelect.disabled = false;
      el.sf2ApplyBtn.disabled = false;
      await refreshExternalNodes();
      el.extStatusPill.textContent = `.sf2 loaded (${info.presets.length} presets)`;
      el.extStatusPill.className = "pill ok";
      el.extFootnote.textContent = `Loaded ${info.fileName} (${info.sizeKB} KB, ${info.presets.length} presets). Pick a preset & track node, then click "Apply .sf2".`;
      showToast(`Loaded ${info.fileName} (${info.presets.length} presets)`);
    } catch (err) {
      el.extStatusPill.textContent = ".sf2 Error";
      el.extStatusPill.className = "pill err";
      showError(err);
    }
  }

  function renderMidiPortOptions(ports) {
    const prev = el.midiPortSelect.value;
    el.midiPortSelect.innerHTML = "";
    if (!ports || ports.length === 0) {
      el.midiPortSelect.innerHTML = `<option value="">No MIDI outputs (enable IAC Driver / loopMIDI)</option>`;
      el.midiPortSelect.disabled = true;
      el.midiStreamBtn.disabled = true;
      return;
    }
    ports.forEach((p) => {
      const opt = document.createElement("option");
      opt.value = p.id;
      opt.textContent = p.name;
      el.midiPortSelect.appendChild(opt);
    });
    if (prev && ports.some((p) => p.id === prev)) {
      el.midiPortSelect.value = prev;
    }
    el.midiPortSelect.disabled = false;
    el.midiNodeSelect.disabled = false;
    el.midiStreamBtn.disabled = false;
  }

  function wireExternalPlugins() {
    if (!window.MaacExternalPlugins) return;
    extPlugins = new window.MaacExternalPlugins({
      workerCall,
      getSource: () => el.codeEditor.value,
      getAudioContext: ensureAudioContext,
      getLoopWrap: () => el.loopWrapToggle.checked,
      getAnalyze: () => el.analyzeToggle.checked,
      onSf2Rendered: (meta, pcm, info) => {
        if (info.gen !== undefined && info.gen !== renderGen) {
          return false;
        }
        sf2OverrideActive = true;
        lastRenderedSource = info.source !== undefined ? info.source : el.codeEditor.value;
        lastRenderedLoopWrap =
          info.loopWrap !== undefined ? Boolean(info.loopWrap) : el.loopWrapToggle.checked;
        lastMeta = meta;
        currentBuffer = buildAudioBuffer(pcm, meta.sample_rate_hz, meta.channels);
        lastPeaks = computePeaks(pcm, meta.channels);
        el.waveformEmpty.classList.add("hidden");
        el.renderTimingPill.textContent = `SF2 · ${info.elapsedMs} ms · ${Math.round(meta.sample_rate_hz / 1000)} kHz`;
        el.renderTimingPill.className = "pill ok";
        el.scoreStatsText.textContent = `${meta.notes} notes · ${info.presetName} → ${info.targetNode}`;
        el.playTimeText.textContent = `00:00.0 / ${formatTime(currentBuffer.duration)}`;
        drawWaveform(0);
        renderAnalysisUI(meta);
        renderSfxPads(meta);
        el.sf2ClearBtn.classList.remove("hidden");
        updateDirtyState();
        startPlayback(0);
        return true;
      },
      onExternalStatus: (st) => {
        if (st.kind === "midi" && !st.active && el.midiStreamBtn) {
          el.midiStreamBtn.textContent = "▶ Stream MIDI";
        }
        if (st.active) {
          el.extStatusPill.textContent = st.label.slice(0, 38);
          el.extStatusPill.className = "pill ok";
        } else if (!extPlugins.activeSf2Label && !extPlugins.midiStreaming && !extPlugins.wamInstance) {
          el.extStatusPill.textContent = "Built-in Synth";
          el.extStatusPill.className = "pill";
        }
      },
      onMidiPortsChanged: (ports) => {
        renderMidiPortOptions(ports);
      },
      onError: (err) => showError(err),
    });

    el.sf2PickBtn.addEventListener("click", () => el.sf2FileInput.click());
    el.sf2FileInput.addEventListener("change", (e) => {
      const f = e.target.files && e.target.files[0];
      if (f) handleSf2File(f);
      e.target.value = "";
    });

    el.sf2ApplyBtn.addEventListener("click", async () => {
      if (busy || !extPlugins || !extPlugins.sf2Bytes) return;
      ensureAudioContext();
      const val = el.sf2PresetSelect.value || "0:0";
      const [bank, program] = val.split(":").map((x) => Number(x) || 0);
      const opt = el.sf2PresetSelect.selectedOptions[0];
      const presetName = (opt && opt.dataset.name) || val;
      const targetNode = el.sf2NodeSelect.value || "";
      const source = el.codeEditor.value;
      const loopWrap = el.loopWrapToggle.checked;
      const gen = ++renderGen;
      clearError();
      stopPlayback();
      setBusy(true, `Rendering .sf2 (${presetName})…`);
      try {
        const res = await extPlugins.applySf2Override({
          bank,
          program,
          targetNode,
          presetName,
          source,
          loopWrap,
          gen,
        });
        if (gen !== renderGen || !res) return;
        showToast(`Swapped ${targetNode || "track"} → ${presetName} (.sf2)`);
      } catch (err) {
        if (gen === renderGen) showError(err);
      } finally {
        if (gen === renderGen) setBusy(false);
      }
    });

    el.sf2ClearBtn.addEventListener("click", () => {
      if (busy || !worker) return;
      ensureAudioContext();
      sf2OverrideActive = false;
      lastRenderedSource = null;
      extPlugins.clearSf2Override();
      el.sf2ClearBtn.classList.add("hidden");
      renderAndPlay(true, true);
    });

    el.midiConnectBtn.addEventListener("click", async () => {
      try {
        const ports = await extPlugins.connectWebMidi();
        renderMidiPortOptions(ports);
        if (ports.length === 0) {
          el.extFootnote.textContent = "No MIDI outputs detected. On macOS enable Audio MIDI Setup → IAC Driver; on Windows run loopMIDI to drive DAW VST3/CLAP/AUv2 plugins.";
          showToast("No MIDI output ports found");
          return;
        }
        await refreshExternalNodes();
        showToast(`Connected Web MIDI (${ports.length} output${ports.length > 1 ? "s" : ""})`);
      } catch (err) {
        el.extFootnote.textContent = err.message || String(err);
        showToast("Web MIDI unavailable in this browser");
      }
    });

    el.midiStreamBtn.addEventListener("click", async () => {
      if (extPlugins.midiStreaming) {
        extPlugins.stopMidiStream();
        el.midiStreamBtn.textContent = "▶ Stream MIDI";
        showToast("Stopped Web MIDI stream");
        return;
      }
      try {
        const info = await extPlugins.startMidiStream(el.midiPortSelect.value, el.midiNodeSelect.value || "__all__");
        if (!info) return;
        el.midiStreamBtn.textContent = "■ Stop MIDI";
        el.extFootnote.textContent = `Streaming ${info.tracks} track(s) live to "${info.portName}" (${info.loopSeconds.toFixed(2)}s loop). Route this port to any DAW instrument!`;
        showToast(`Streaming live MIDI → ${info.portName}`);
      } catch (err) {
        showError(err);
      }
    });

    el.wamLoadBtn.addEventListener("click", async () => {
      const url = el.wamUrlInput.value.trim();
      if (!url) {
        showToast("Paste a WAM2 plugin URL (https://.../index.js)");
        return;
      }
      ensureAudioContext();
      try {
        el.wamLoadBtn.disabled = true;
        el.wamLoadBtn.textContent = "Loading…";
        const info = await extPlugins.loadWam2Url(url);
        if (!info) return;
        el.wamPlayBtn.classList.remove("hidden");
        el.wamUnloadBtn.classList.remove("hidden");
        el.extFootnote.textContent = `Loaded WAM2 plugin "${info.name}" in Web Audio. Click "▶ Drive" to sequence it live from this .maac score.`;
        showToast(`Loaded WAM2 plugin: ${info.name}`);
      } catch (err) {
        el.extFootnote.textContent = `WAM2 load failed (check URL & CORS headers): ${err.message || err}`;
        showToast("WAM2 load failed — see status note");
      } finally {
        el.wamLoadBtn.disabled = false;
        el.wamLoadBtn.textContent = "Load WAM2";
      }
    });

    el.wamPlayBtn.addEventListener("click", async () => {
      if (extPlugins.wamPlaying) {
        extPlugins.stopWam2Stream();
        el.wamPlayBtn.textContent = "▶ Drive";
        return;
      }
      ensureAudioContext();
      try {
        const node = el.sf2NodeSelect.value || "";
        const info = await extPlugins.startWam2Stream(node);
        if (!info) return;
        el.wamPlayBtn.textContent = "■ Stop WAM2";
        showToast(`Driving WAM2 from track "${info.node}"`);
      } catch (err) {
        showError(err);
      }
    });

    el.wamUnloadBtn.addEventListener("click", () => {
      extPlugins.unloadWam2();
      el.wamPlayBtn.classList.add("hidden");
      el.wamPlayBtn.textContent = "▶ Drive";
      el.wamUnloadBtn.classList.add("hidden");
      showToast("Unloaded WAM2 plugin");
    });
  }

  // URL hash sharing (base64url UTF-8, compact enough for instant sharing)
  function encodeSourceToHash(src) {
    const bytes = new TextEncoder().encode(src);
    let bin = "";
    for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
    return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  }

  function decodeSourceFromHash(hash) {
    const m = hash.match(/code=([A-Za-z0-9\-_]+)/);
    if (!m) return null;
    try {
      let b64 = m[1].replace(/-/g, "+").replace(/_/g, "/");
      while (b64.length % 4) b64 += "=";
      const bin = atob(b64);
      const bytes = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
      return new TextDecoder("utf-8").decode(bytes);
    } catch (_) {
      return null;
    }
  }

  function escapeHtml(str) {
    return String(str)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  function wireEvents() {
    el.codeEditor.addEventListener("input", () => {
      updateGutter();
      updateDirtyState();
    });
    el.codeEditor.addEventListener("scroll", () => {
      el.lineGutter.scrollTop = el.codeEditor.scrollTop;
    });
    el.codeEditor.addEventListener("keyup", updateCursor);
    el.codeEditor.addEventListener("click", updateCursor);
    el.codeEditor.addEventListener("keydown", (e) => {
      if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
        e.preventDefault();
        ensureAudioContext();
        renderAndPlay(true);
        return;
      }
      if (e.key === "Tab") {
        e.preventDefault();
        const start = el.codeEditor.selectionStart;
        const end = el.codeEditor.selectionEnd;
        const v = el.codeEditor.value;
        el.codeEditor.value = v.slice(0, start) + "  " + v.slice(end);
        el.codeEditor.selectionStart = el.codeEditor.selectionEnd = start + 2;
        updateGutter();
        updateDirtyState();
      }
    });

    el.renderPlayBtn.addEventListener("click", () => {
      ensureAudioContext();
      renderAndPlay(true);
    });
    el.stopBtn.addEventListener("click", stopPlayback);
    el.loopWrapToggle.addEventListener("change", updateDirtyState);
    el.loopPlayToggle.addEventListener("change", () => {
      if (currentSource) currentSource.loop = el.loopPlayToggle.checked;
    });

    el.waveformBox.addEventListener("click", (e) => {
      if (!currentBuffer) return;
      ensureAudioContext();
      const rect = el.waveformBox.getBoundingClientRect();
      const norm = Math.max(0, Math.min(1, (e.clientX - rect.left) / rect.width));
      startPlayback(norm * currentBuffer.duration);
    });

    el.dlOggBtn.addEventListener("click", () => handleExport("ogg"));
    el.dlWav16Btn.addEventListener("click", () => handleExport("wav16"));
    el.dlWav32Btn.addEventListener("click", () => handleExport("wav32"));
    el.dlMidiBtn.addEventListener("click", () => handleExport("midi"));

    el.seasonalDiffBtn.addEventListener("click", () => {
      ensureAudioContext();
      let next = "town-holiday";
      if (activeTemplateId === "town-loop") next = "town-holiday";
      else if (activeTemplateId === "town-holiday") next = "town-loop";
      else if (activeTemplateId === "game-bgm") next = "christmas";
      else if (activeTemplateId === "christmas") next = "game-bgm";
      selectTemplate(next, true);
      renderAndPlay(true);
    });

    el.importMidiBtn.addEventListener("click", () => el.midiFileInput.click());
    el.midiFileInput.addEventListener("change", (e) => {
      const file = e.target.files && e.target.files[0];
      if (file) handleFileImport(file);
      e.target.value = "";
    });

    el.editorDropZone.addEventListener("dragover", (e) => {
      e.preventDefault();
      el.editorDropZone.classList.add("drag-over");
    });
    el.editorDropZone.addEventListener("dragleave", () => {
      el.editorDropZone.classList.remove("drag-over");
    });
    el.editorDropZone.addEventListener("drop", (e) => {
      e.preventDefault();
      el.editorDropZone.classList.remove("drag-over");
      const file = e.dataTransfer && e.dataTransfer.files && e.dataTransfer.files[0];
      if (file) handleFileImport(file);
    });

    el.copySourceBtn.addEventListener("click", async () => {
      try {
        await navigator.clipboard.writeText(el.codeEditor.value);
        showToast("Copied .maac source to clipboard");
      } catch (_) {
        showToast("Clipboard copy blocked by browser");
      }
    });

    el.resetBtn.addEventListener("click", () => {
      selectTemplate(activeTemplateId, true);
      showToast("Reset to original template");
    });

    el.copyCliBtn.addEventListener("click", async () => {
      try {
        await navigator.clipboard.writeText(el.cliHintText.textContent);
        showToast("Copied CLI command");
      } catch (_) {}
    });

    el.shareBtn.addEventListener("click", async () => {
      const encoded = encodeSourceToHash(el.codeEditor.value);
      const url = `${window.location.origin}${window.location.pathname}#code=${encoded}`;
      history.replaceState(null, "", `#code=${encoded}`);
      try {
        await navigator.clipboard.writeText(url);
        showToast("Shareable URL copied to clipboard!");
      } catch (_) {
        showToast("Updated URL hash — copy from address bar");
      }
    });

    el.errorJumpBtn.addEventListener("click", () => {
      if (lastErrorLine) jumpToLine(lastErrorLine);
    });

    window.addEventListener("resize", () => drawWaveform(0));
  }

  async function boot() {
    wireEvents();
    wireExternalPlugins();
    worker = new Worker("./worker.js");
    worker.onmessage = (event) => {
      const { id, ok, result, error } = event.data;
      const entry = pending.get(id);
      if (!entry) return;
      pending.delete(id);
      if (ok) entry.resolve(result);
      else entry.reject(error || { code: "E_WORKER", message: "Unknown worker error" });
    };
    worker.onerror = (event) => {
      const err = {
        ok: false,
        code: "E_WORKER",
        message: (event && event.message) || "WASM worker crashed unexpectedly",
      };
      rejectAllPending(err);
      setBusy(false);
      el.renderTimingPill.textContent = "Worker Error";
      el.renderTimingPill.className = "pill err";
      showError(err);
    };
    worker.onmessageerror = () => {
      const err = {
        ok: false,
        code: "E_WORKER",
        message: "Failed to deserialize message from WASM worker",
      };
      rejectAllPending(err);
      setBusy(false);
      el.renderTimingPill.textContent = "Worker Error";
      el.renderTimingPill.className = "pill err";
      showError(err);
    };

    try {
      const wasmUrl = new URL("./maac_web.wasm", window.location.href).href;
      const info = await workerCall("init", { wasmUrl });
      const mb = (info.wasmBytes / (1024 * 1024)).toFixed(2);
      el.versionPill.textContent = `v${info.version} · ${mb} MB`;

      // Order fast multi-genre game starters first so visitors hear Cozy Town, Holiday Diff,
      // Lo-Fi Rain, Cyber Synthwave, Grand Orchestra, and SFX Pack within seconds!
      const order = [
        "town-loop",
        "town-holiday",
        "lofi-cafe",
        "cyber-synth",
        "epic-orchestra",
        "sfx-pack",
        "hello",
        "game-bgm",
        "christmas",
        "game-stems",
      ];
      templates = order
        .map((id) => info.templates.find((t) => t.id === id))
        .filter(Boolean);

      el.templateStrip.innerHTML = "";
      templates.forEach((tpl) => {
        const btn = document.createElement("button");
        btn.className = "tpl-tab";
        btn.dataset.id = tpl.id;
        btn.textContent = TEMPLATE_SHORT_LABELS[tpl.id] || tpl.id;
        btn.title = tpl.title;
        btn.addEventListener("click", () => selectTemplate(tpl.id, true));
        el.templateStrip.appendChild(btn);
      });

      const shared = decodeSourceFromHash(window.location.hash || "");
      if (shared) {
        selectTemplate("town-loop", false);
        el.codeEditor.value = shared;
        el.templateDesc.textContent = "Loaded shared MaaC score from URL hash";
        el.seasonalDiffBtn.classList.add("hidden");
        updateGutter();
        updateCursor();
      } else {
        selectTemplate("town-loop", true);
      }

      setBusy(false);
      await refreshExternalNodes();
      el.renderTimingPill.textContent = "WASM Ready";
      el.renderTimingPill.className = "pill ok";
    } catch (err) {
      el.versionPill.textContent = "WASM load failed";
      el.versionPill.className = "pill err";
      showError(err);
    }
  }

  boot();
})();
