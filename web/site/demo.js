// MaaC Arcade — 4-Genre Playable Game Audio Demo powered 100% by MaaC WASM.
// Zero pre-recorded MP3/WAV files. Every BGM loop & all 12 SFX variations are
// compiled live in WebAssembly from embedded plain-text .maac scores, paired
// with handcrafted 16-bit pixel-art worlds and sprites across 4 distinct games:
//   1. Cozy Town RPG (Top-Down 16-Bit Village + Pixel-Exact 0ms Winter Diff)
//   2. Midnight Café Rhythm (Rainy Pixel Café + Turntable + 4-Lane 90 BPM Lo-Fi)
//   3. Cyber Boss Shmup (Scrolling Arcade Orbital Trench + Dreadnought Boss, 128 BPM)
//   4. Citadel JRPG Battle (HD-2D Gothic Throne Hall + Runedragon vs 3 Heroes, 116 BPM)

(() => {
  const $ = (id) => document.getElementById(id);

  const el = {
    canvas: $("gameCanvas"),
    bootOverlay: $("bootOverlay"),
    bootProgress: $("bootProgress"),
    bootStatus: $("bootStatus"),
    startGameBtn: $("startGameBtn"),
    audioModePill: $("audioModePill"),
    audioEngineBtn: $("audioEngineBtn"),
    seasonPill: $("seasonPill"),
    seasonToggleBtn: $("seasonToggleBtn"),
    panelSeasonBtn: $("panelSeasonBtn"),
    autoPlayBtn: $("autoPlayBtn"),
    cinemaBtn: $("cinemaBtn"),
    hudStat1Lbl: $("hudStat1Lbl"),
    hudStat1Val: $("hudStat1Val"),
    hudStat2Lbl: $("hudStat2Lbl"),
    hudStat2Val: $("hudStat2Val"),
    hudBgm: $("hudBgm"),
    hudLoop: $("hudLoop"),
    sfxFeed: $("sfxFeed"),
    actBtn1: $("actBtn1"),
    actBtn2: $("actBtn2"),
    actBtn3: $("actBtn3"),
    actBtn4: $("actBtn4"),
    muteBtn: $("muteBtn"),
    keyHint: $("keyHint"),
    diffTabBtn: $("diffTabBtn"),
    diffView: $("diffView"),
    diffStatusPill: $("diffStatusPill"),
    liveBgmEditor: $("liveBgmEditor"),
    hotReloadBtn: $("hotReloadBtn"),
    hotReloadStatus: $("hotReloadStatus"),
    demoSf2PickBtn: $("demoSf2PickBtn"),
    demoSf2FileInput: $("demoSf2FileInput"),
    demoSf2PresetSelect: $("demoSf2PresetSelect"),
    demoSf2NodeSelect: $("demoSf2NodeSelect"),
    demoSf2ApplyBtn: $("demoSf2ApplyBtn"),
    demoSf2ClearBtn: $("demoSf2ClearBtn"),
    demoMidiConnectBtn: $("demoMidiConnectBtn"),
    demoMidiPortSelect: $("demoMidiPortSelect"),
    demoMidiNodeSelect: $("demoMidiNodeSelect"),
    demoMidiStreamBtn: $("demoMidiStreamBtn"),
    demoWamUrlInput: $("demoWamUrlInput"),
    demoWamLoadBtn: $("demoWamLoadBtn"),
    demoWamPlayBtn: $("demoWamPlayBtn"),
    demoWamUnloadBtn: $("demoWamUnloadBtn"),
    demoExtFootnote: $("demoExtFootnote"),
    demoExtStatusPill: $("demoExtStatusPill"),
    demoEngineSwitchBtn2: $("demoEngineSwitchBtn2"),
    expBaseOgg: $("expBaseOgg"),
    expHolOgg: $("expHolOgg"),
    expLofiOgg: $("expLofiOgg"),
    expLofiWav: $("expLofiWav"),
    expCyberOgg: $("expCyberOgg"),
    expCyberWav: $("expCyberWav"),
    expOrchOgg: $("expOrchOgg"),
    expOrchWav: $("expOrchWav"),
    expCoinOgg: $("expCoinOgg"),
    expJumpOgg: $("expJumpOgg"),
  };

  const GAME_META = {
    town: {
      tplId: "town-loop",
      label: "Harbor Morning (120 BPM)",
      pill: "☀ Town RPG",
      pillClass: "morning",
      bpm: 120,
      accentHex: "#fbbf24",
    },
    winter: {
      tplId: "town-holiday",
      label: "Winter Diff (+celesta/sleigh)",
      pill: "❄ Town RPG · Winter (+25L)",
      pillClass: "winter",
      bpm: 120,
      accentHex: "#a78bfa",
    },
    lofi: {
      tplId: "lofi-cafe",
      label: "Midnight Rain Lo-Fi (90 BPM)",
      pill: "🌙 Café Rhythm",
      pillClass: "lofi",
      bpm: 90,
      accentHex: "#f472b6",
    },
    cyber: {
      tplId: "cyber-synth",
      label: "Hyperdrive Synthwave (128 BPM)",
      pill: "⚡ Cyber Shmup",
      pillClass: "cyber",
      bpm: 128,
      accentHex: "#22d3ee",
    },
    orch: {
      tplId: "epic-orchestra",
      label: "Citadel Overture (116 BPM)",
      pill: "⚔ JRPG Battle",
      pillClass: "orch",
      bpm: 116,
      accentHex: "#fb923c",
    },
  };

  // --- Pixel-Art Asset Registry & Preloader ---
  const ASSET_MANIFEST = {
    townMorning: "./assets/town_morning.jpg",
    townWinter: "./assets/town_winter.jpg",
    lofiBg: "./assets/lofi_cafe_bg.jpg",
    cyberBg: "./assets/cyber_space_bg.jpg",
    jrpgBg: "./assets/jrpg_citadel_bg.jpg",
    townHero: "./assets/town_hero.png",
    townBell: "./assets/town_bell.png",
    townBarrel: "./assets/town_barrel.png",
    lofiTurntable: "./assets/lofi_turntable.png",
    cyberShip: "./assets/cyber_ship.png",
    cyberBoss: "./assets/cyber_boss.png",
    jrpgDragon: "./assets/jrpg_dragon.png",
    jrpgKnight: "./assets/jrpg_knight.png",
    jrpgMage: "./assets/jrpg_mage.png",
    jrpgBard: "./assets/jrpg_bard.png",
  };
  const art = {};
  const whiteFlashCache = new Map();

  function loadArtAssets() {
    const entries = Object.entries(ASSET_MANIFEST);
    return Promise.all(
      entries.map(
        ([key, url]) =>
          new Promise((resolve) => {
            const img = new Image();
            img.decoding = "async";
            img.onload = () => {
              art[key] = img;
              resolve(true);
            };
            img.onerror = () => resolve(false);
            img.src = url;
          })
      )
    );
  }

  // Generate & cache a pure-white silhouette canvas for crisp arcade/JRPG hit-flashes
  function getWhiteSilhouette(key) {
    if (whiteFlashCache.has(key)) return whiteFlashCache.get(key);
    const img = art[key];
    if (!img) return null;
    const c = document.createElement("canvas");
    c.width = img.naturalWidth || img.width;
    c.height = img.naturalHeight || img.height;
    const g = c.getContext("2d");
    g.drawImage(img, 0, 0);
    g.globalCompositeOperation = "source-atop";
    g.fillStyle = "#ffffff";
    g.fillRect(0, 0, c.width, c.height);
    whiteFlashCache.set(key, c);
    return c;
  }

  // Draw a 16:9 background cleanly covering viewport without stretching, returning map helpers
  function computeCoverLayout(img, vw, vh) {
    const iw = img ? img.naturalWidth || 1280 : 1280;
    const ih = img ? img.naturalHeight || 720 : 720;
    const scale = Math.max(vw / iw, vh / ih);
    const dw = iw * scale;
    const dh = ih * scale;
    const ox = (vw - dw) * 0.5;
    const oy = (vh - dh) * 0.5;
    return {
      ox,
      oy,
      dw,
      dh,
      scale,
      x: (nx) => ox + nx * dw,
      y: (ny) => oy + ny * dh,
    };
  }

  // Draw crisp pixel-art sprite anchored at (cx, cy) with optional flip, rotation & hit-flash
  function drawSprite(ctx, key, cx, cy, targetH, opts = {}) {
    const img = art[key];
    if (!img) return;
    const iw = img.naturalWidth || img.width;
    const ih = img.naturalHeight || img.height;
    const ratio = iw / Math.max(1, ih);
    const h = targetH;
    const w = h * ratio;
    const ax = opts.anchorX ?? 0.5;
    const ay = opts.anchorY ?? 0.5;
    ctx.save();
    ctx.translate(cx, cy);
    if (opts.rot) ctx.rotate(opts.rot);
    const sx = (opts.flipX ? -1 : 1) * (opts.scaleX ?? 1);
    const sy = opts.scaleY ?? 1;
    if (sx !== 1 || sy !== 1) ctx.scale(sx, sy);
    if (opts.alpha !== undefined) ctx.globalAlpha = opts.alpha;
    ctx.imageSmoothingEnabled = false;
    ctx.drawImage(img, -w * ax, -h * ay, w, h);
    if (opts.flash && opts.flash > 0.05) {
      const sil = getWhiteSilhouette(key);
      if (sil) {
        ctx.globalAlpha = clamp(opts.flash, 0, 0.92);
        ctx.drawImage(sil, -w * ax, -h * ay, w, h);
      }
    }
    ctx.restore();
  }

  // --- Worker RPC ---
  let worker = null;
  let nextId = 1;
  const pending = new Map();
  function rejectAllPending(err) {
    for (const [id, entry] of pending.entries()) {
      pending.delete(id);
      entry.reject(err);
    }
  }
  function workerCall(type, payload = {}, transfer = []) {
    return new Promise((resolve, reject) => {
      if (!worker) {
        reject({ code: "E_WORKER", message: "WASM worker is not initialized" });
        return;
      }
      const id = nextId++;
      pending.set(id, { resolve, reject });
      try {
        worker.postMessage({ id, type, payload }, transfer);
      } catch (err) {
        pending.delete(id);
        reject({ code: "E_WORKER", message: err && err.message ? err.message : String(err) });
      }
    });
  }

  const STUDIO_AUDIO_MANIFEST = {
    town: "./assets/studio/town_morning.m4a",
    winter: "./assets/studio/town_winter.m4a",
    lofi: "./assets/studio/lofi_cafe.m4a",
    cyber: "./assets/studio/cyber_synth.m4a",
    orch: "./assets/studio/jrpg_orch.m4a",
  };

  // Exact sample-locked musical loop lengths matching the compiled .maac scores
  const EXACT_LOOP_SECONDS = {
    town: 384000 / 48000,   // 8.000000s (16q @ 120 BPM)
    winter: 384000 / 48000, // 8.000000s (16q @ 120 BPM, 0ms locked to town!)
    lofi: 512000 / 48000,   // 10.666667s (16q @ 90 BPM)
    cyber: 360000 / 48000,  // 7.500000s (16q @ 128 BPM)
    orch: 397242 / 48000,   // 8.275875s (16q @ 116 BPM)
  };

  const STUDIO_ENGINE_LABELS = {
    town: "BBCSO Discover Piano/Flute/Strings + DLS",
    winter: "BBCSO Discover + Celeste/Harp/Glock (+0ms)",
    lofi: "Dexed DX7 Rhodes + Apple DLS Guitar/Drums + BBCSO",
    cyber: "Dexed DX7 FM + MaaC Supersaw Sidechain",
    orch: "100% Spitfire BBCSO Discover Symphony",
  };

  // --- MaaC Sources & Cached AudioBuffers ---
  const sources = { town: "", winter: "", lofi: "", cyber: "", orch: "", sfx: "" };
  const studioBuffers = { town: null, winter: null, lofi: null, cyber: null, orch: null };
  const wasmBuffers = { town: null, winter: null, lofi: null, cyber: null, orch: null };
  const sf2Buffers = { town: null, winter: null, lofi: null, cyber: null, orch: null };
  let audioMode = "studio"; // "studio" | "wasm" | "sf2"
  let extPlugins = null;
  let activeSf2Badge = "";
  let bgmOpGen = 0;

  function resolveActiveBuffer(key) {
    if (audioMode === "sf2") {
      if (sf2Buffers[key]) return { buffer: sf2Buffers[key], kind: "sf2" };
      // In Town RPG, keep both Morning & Winter on pure 0ms PCM rather than mixing
      // AAC-padded .m4a Studio tracks with PCM .sf2 renders.
      if ((key === "town" || key === "winter") && wasmBuffers[key]) {
        return { buffer: wasmBuffers[key], kind: "wasm" };
      }
      if (studioBuffers[key]) return { buffer: studioBuffers[key], kind: "studio" };
      if (wasmBuffers[key]) return { buffer: wasmBuffers[key], kind: "wasm" };
      return null;
    }
    if (audioMode === "wasm") {
      if (wasmBuffers[key]) return { buffer: wasmBuffers[key], kind: "wasm" };
      if (studioBuffers[key]) return { buffer: studioBuffers[key], kind: "studio" };
      return null;
    }
    if (studioBuffers[key]) return { buffer: studioBuffers[key], kind: "studio" };
    if (wasmBuffers[key]) return { buffer: wasmBuffers[key], kind: "wasm" };
    return null;
  }

  function getActiveBuffer(key) {
    const resolved = resolveActiveBuffer(key);
    return resolved ? resolved.buffer : null;
  }

  function loopDurationFor(key, resolved) {
    if (!resolved || !resolved.buffer) return 8.0;
    // Only clamp AAC .m4a Studio buffers (which include encoder padding);
    // WASM and SF2 buffers are exact sample-locked PCM so Live Edit BPM/length changes play fully.
    if (resolved.kind === "studio" && EXACT_LOOP_SECONDS[key]) {
      return Math.min(resolved.buffer.duration, EXACT_LOOP_SECONDS[key]);
    }
    return resolved.buffer.duration;
  }

  function updateAudioModeUI() {
    const key = currentVisualKey();
    const resolved = resolveActiveBuffer(key);
    const effKind = resolved ? resolved.kind : audioMode;
    if (el.demoSf2ClearBtn) {
      el.demoSf2ClearBtn.classList.toggle("hidden", audioMode !== "sf2");
    }
    if (effKind === "sf2") {
      el.audioModePill.textContent = `🔌 ${activeSf2Badge || "Local .sf2 WASM"}`;
      el.audioModePill.className = "pill winter";
      el.audioEngineBtn.textContent = "🎛 Back to Studio";
      if (el.demoExtStatusPill) {
        el.demoExtStatusPill.textContent = activeSf2Badge || "Local .sf2 active";
        el.demoExtStatusPill.className = "pill winter";
      }
      if (el.demoEngineSwitchBtn2) el.demoEngineSwitchBtn2.textContent = "Use Studio Plugins";
    } else if (effKind === "wasm") {
      el.audioModePill.textContent = "⚡ Built-in WASM Synth (Live Edit)";
      el.audioModePill.className = "pill morning";
      el.audioEngineBtn.textContent = "⚡ WASM Synth";
      if (el.demoExtStatusPill) {
        el.demoExtStatusPill.textContent = "Built-in WASM Synth active";
        el.demoExtStatusPill.className = "pill morning";
      }
      if (el.demoEngineSwitchBtn2) el.demoEngineSwitchBtn2.textContent = "Use Studio Plugins";
    } else {
      el.audioModePill.textContent = `🎛 Studio Plugins · ${STUDIO_ENGINE_LABELS[key] || "BBCSO · Dexed · DLS"}`;
      el.audioModePill.className = "pill ok";
      el.audioEngineBtn.textContent = "🎛 Studio Plugins";
      if (el.demoExtStatusPill) {
        el.demoExtStatusPill.textContent = "Studio Plugins active";
        el.demoExtStatusPill.className = "pill ok";
      }
      if (el.demoEngineSwitchBtn2) el.demoEngineSwitchBtn2.textContent = "Use Built-in WASM";
    }
  }

  // --- Web Audio State ---
  let audioCtx = null;
  let masterGain = null;
  let analyser = null;
  let freqData = null;

  let activeNodes = [];
  let bgmStartCtxTime = 0;
  let bgmLoopDuration = 8.0;

  const sfxBank = { click: [], coin: [], jump: [], hit: [] };
  const sfxCursor = { click: 0, coin: 0, jump: 0, hit: 0 };

  let audioReady = false;
  let muted = false;
  let activeGame = "town"; // "town" | "lofi" | "cyber" | "orch"
  let isWinter = false;
  let gameSwitching = false;

  // --- Shared Stage State ---
  let started = false;
  let autoPlay = true;
  let worldTime = 0;
  let screenShake = 0;
  let hitStop = 0;
  let viewW = 960;
  let viewH = 560;
  let canvasCtx = null;
  let canvasDpr = Math.min(window.devicePixelRatio || 1, 2);
  let canvasSized = false;
  let canvasObserverAttached = false;
  const lastHudText = { loop: "", stat1: "", stat2: "" };

  function setHudText(key, node, text) {
    if (lastHudText[key] === text) return;
    lastHudText[key] = text;
    node.textContent = text;
  }

  function syncCanvasSize() {
    const canvas = el.canvas;
    if (!canvas) return;
    const rect = canvas.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return;
    canvasDpr = Math.min(window.devicePixelRatio || 1, 2);
    const w = Math.max(320, Math.floor(rect.width * canvasDpr));
    const h = Math.max(240, Math.floor(rect.height * canvasDpr));
    if (canvas.width !== w || canvas.height !== h) {
      canvas.width = w;
      canvas.height = h;
    }
    viewW = rect.width;
    viewH = rect.height;
    canvasSized = true;
  }

  function ensureCanvasObserver() {
    if (canvasObserverAttached || !el.canvas) return;
    canvasObserverAttached = true;
    if (typeof ResizeObserver === "function") {
      const ro = new ResizeObserver(() => syncCanvasSize());
      ro.observe(el.canvas);
    }
    window.addEventListener("resize", syncCanvasSize);
  }

  const keys = { up: false, down: false, left: false, right: false, space: false };

  function currentVisualKey() {
    if (activeGame === "town") return isWinter ? "winter" : "town";
    return activeGame;
  }

  function lerp(a, b, t) {
    return a + (b - a) * t;
  }

  function clamp(v, lo, hi) {
    return Math.max(lo, Math.min(hi, v));
  }

  function pushFeed(text, isHighlight = false) {
    const chip = document.createElement("div");
    chip.className = `sfx-chip${isHighlight ? " season" : ""}`;
    chip.textContent = text;
    el.sfxFeed.appendChild(chip);
    while (el.sfxFeed.children.length > 3) {
      el.sfxFeed.removeChild(el.sfxFeed.firstChild);
    }
    setTimeout(() => {
      if (chip.parentNode) chip.remove();
    }, 2400);
  }

  // --- Audio Helpers ---
  function buildAudioBuffer(pcm, sampleRate, channels) {
    const frames = Math.max(1, Math.floor(pcm.length / channels));
    const buf = audioCtx.createBuffer(channels, frames, sampleRate);
    for (let c = 0; c < channels; c++) {
      const ch = buf.getChannelData(c);
      for (let f = 0; f < frames; f++) ch[f] = pcm[f * channels + c];
    }
    return buf;
  }

  function fadeOutAndStopActiveBgm(fadeSec = 0.25) {
    if (!audioCtx) return;
    const now = audioCtx.currentTime;
    const prev = activeNodes;
    activeNodes = [];
    prev.forEach(({ src, gain }) => {
      try {
        gain.gain.cancelScheduledValues(now);
        gain.gain.setValueAtTime(gain.gain.value, now);
        gain.gain.linearRampToValueAtTime(0.0001, now + fadeSec);
        src.stop(now + fadeSec + 0.05);
      } catch (_) {}
    });
  }

  function startTownDualBgm() {
    const townInfo = resolveActiveBuffer("town");
    const winterInfo = resolveActiveBuffer("winter");
    if (!audioCtx || !townInfo || !winterInfo) return;
    fadeOutAndStopActiveBgm(0.28);
    const now = audioCtx.currentTime + 0.04;
    const townLoop = loopDurationFor("town", townInfo);
    const winterLoop = loopDurationFor("winter", winterInfo);
    bgmStartCtxTime = now;
    bgmLoopDuration = isWinter ? winterLoop : townLoop;

    const sBase = audioCtx.createBufferSource();
    sBase.buffer = townInfo.buffer;
    sBase.loop = true;
    sBase.loopStart = 0;
    sBase.loopEnd = townLoop;
    const gBase = audioCtx.createGain();
    gBase.gain.setValueAtTime(0.0001, now);
    gBase.gain.linearRampToValueAtTime(isWinter ? 0.0001 : 0.92, now + 0.28);

    const sWin = audioCtx.createBufferSource();
    sWin.buffer = winterInfo.buffer;
    sWin.loop = true;
    sWin.loopStart = 0;
    sWin.loopEnd = winterLoop;
    const gWin = audioCtx.createGain();
    gWin.gain.setValueAtTime(0.0001, now);
    gWin.gain.linearRampToValueAtTime(isWinter ? 0.92 : 0.0001, now + 0.28);

    sBase.connect(gBase);
    sWin.connect(gWin);
    gBase.connect(masterGain);
    gWin.connect(masterGain);
    sBase.start(now);
    sWin.start(now);
    activeNodes = [
      { key: "town", src: sBase, gain: gBase, loopDuration: townLoop },
      { key: "winter", src: sWin, gain: gWin, loopDuration: winterLoop },
    ];
  }

  function startSingleGameBgm(key) {
    const resolved = resolveActiveBuffer(key);
    if (!audioCtx || !resolved) return;
    fadeOutAndStopActiveBgm(0.28);
    const now = audioCtx.currentTime + 0.04;
    const exactLoop = loopDurationFor(key, resolved);
    bgmStartCtxTime = now;
    bgmLoopDuration = exactLoop;

    const src = audioCtx.createBufferSource();
    src.buffer = resolved.buffer;
    src.loop = true;
    src.loopStart = 0;
    src.loopEnd = exactLoop;
    const gain = audioCtx.createGain();
    gain.gain.setValueAtTime(0.0001, now);
    gain.gain.linearRampToValueAtTime(0.92, now + 0.28);

    src.connect(gain);
    gain.connect(masterGain);
    src.start(now);
    activeNodes = [{ key, src, gain, loopDuration: exactLoop }];

    if (key === "lofi") {
      lofi.resetForPlayback();
    }
  }

  function playSfx(kind, customLabel, gainScale = 1.0) {
    if (!audioCtx || !audioReady) return;
    const pool = sfxBank[kind];
    if (!pool || pool.length === 0) return;
    const idx = sfxCursor[kind] % pool.length;
    sfxCursor[kind] = (sfxCursor[kind] + 1) % pool.length;
    const entry = pool[idx];

    const src = audioCtx.createBufferSource();
    src.buffer = entry.buffer;
    const g = audioCtx.createGain();
    const baseGain = kind === "coin" ? 0.68 : kind === "jump" ? 0.58 : kind === "click" ? 0.52 : 0.72;
    g.gain.value = baseGain * gainScale;
    src.connect(g);
    g.connect(masterGain);
    src.start();

    if (customLabel !== null) {
      const clip = entry.meta;
      const shift = clip.pitch_shift_cents
        ? ` ${clip.pitch_shift_cents > 0 ? "+" : ""}${clip.pitch_shift_cents}c`
        : "";
      pushFeed(
        customLabel ||
          `SFX ${clip.id}_0${clip.variation} · ${clip.seconds.toFixed(2)}s${shift}`
      );
    }
  }

  function getAudioBands() {
    if (!analyser || !freqData || !audioReady) {
      return { bass: 0.2, mid: 0.15, energy: 0.18, bins: null };
    }
    analyser.getByteFrequencyData(freqData);
    let bass = 0;
    let mid = 0;
    let total = 0;
    for (let i = 0; i < freqData.length; i++) {
      const v = freqData[i] / 255;
      total += v;
      if (i < 5) bass += v;
      else if (i < 16) mid += v;
    }
    return {
      bass: bass / 5,
      mid: mid / 11,
      energy: total / freqData.length,
      bins: freqData,
    };
  }

  function getBgmLoopTime() {
    if (audioReady && audioCtx && bgmLoopDuration > 0) {
      const elapsed = Math.max(0, audioCtx.currentTime - bgmStartCtxTime);
      return elapsed % bgmLoopDuration;
    }
    return worldTime % Math.max(1, bgmLoopDuration);
  }

  // =========================================================================
  // GAME 1: 16-BIT TOP-DOWN COZY TOWN RPG ("Harbor Morning" + "Winter Diff")
  // =========================================================================
  const town = {
    winterAmt: 0,
    lanternsCount: 0,
    barrelsCount: 0,
    hero: { x: 0.5, y: 0.66, facing: 1, walkPhase: 0, moving: false, target: null },
    bell: { x: 0.5, y: 0.5, ringAnim: 0, autoTimer: 11.5 },
    lanterns: [],
    barrels: [],
    particles: [],
    popups: [],
    snow: [],
    smoke: [],
    init() {
      // Positioned cleanly along the cobblestone crossroads & wooden pier of town_morning.jpg
      this.lanterns = [
        { x: 0.27, y: 0.5, collected: false, respawn: 0, phase: 0.2 },
        { x: 0.74, y: 0.5, collected: false, respawn: 0, phase: 1.4 },
        { x: 0.5, y: 0.31, collected: false, respawn: 0, phase: 2.3 },
        { x: 0.36, y: 0.61, collected: false, respawn: 0, phase: 3.1 },
        { x: 0.65, y: 0.61, collected: false, respawn: 0, phase: 4.0 },
        { x: 0.5, y: 0.77, collected: false, respawn: 0, phase: 5.2 },
      ];
      this.barrels = [
        { x: 0.35, y: 0.45, broken: false, respawn: 0, shake: 0 },
        { x: 0.66, y: 0.45, broken: false, respawn: 0, shake: 0 },
        { x: 0.39, y: 0.68, broken: false, respawn: 0, shake: 0 },
        { x: 0.61, y: 0.68, broken: false, respawn: 0, shake: 0 },
      ];
      this.snow = Array.from({ length: 110 }, () => ({
        x: Math.random(),
        y: Math.random(),
        r: 1.2 + Math.random() * 2.4,
        spd: 0.055 + Math.random() * 0.09,
        drift: (Math.random() - 0.5) * 0.045,
        phase: Math.random() * Math.PI * 2,
      }));
      this.smoke = [];
      this.particles = [];
      this.popups = [];
    },
    burst(nx, ny, color, count = 16) {
      for (let i = 0; i < count; i++) {
        const a = (Math.PI * 2 * i) / count + (Math.random() - 0.5) * 0.5;
        const sp = 0.05 + Math.random() * 0.16;
        this.particles.push({
          x: nx,
          y: ny,
          vx: Math.cos(a) * sp,
          vy: Math.sin(a) * sp - 0.04,
          life: 0.5 + Math.random() * 0.35,
          maxLife: 0.85,
          r: 2.2 + Math.random() * 3,
          color,
        });
      }
    },
    ringBell() {
      this.bell.ringAnim = 1.0;
      screenShake = 4;
      this.burst(this.bell.x, this.bell.y - 0.03, isWinter ? "#fde68a" : "#c4b5fd", 28);
      this.popups.push({
        x: this.bell.x,
        y: this.bell.y - 0.1,
        text: isWinter ? "☀ MORNING" : "❄ WINTER DIFF!",
        color: isWinter ? "#fde047" : "#ddd6fe",
        life: 1.15,
        maxLife: 1.15,
      });
      toggleSeason(true);
    },
    smashBarrel() {
      let best = null;
      let bestD = 0.25;
      for (const b of this.barrels) {
        if (b.broken) continue;
        const d = Math.hypot(b.x - this.hero.x, b.y - this.hero.y);
        if (d < bestD) {
          bestD = d;
          best = b;
        }
      }
      if (!best) best = this.barrels.find((b) => !b.broken) || null;
      if (best) {
        best.broken = true;
        best.respawn = 7.0;
        this.barrelsCount += 1;
        screenShake = 6;
        hitStop = 0.035;
        this.burst(best.x, best.y, "#d97706", 16);
        this.burst(best.x, best.y, "#fde047", 10);
        this.popups.push({
          x: best.x,
          y: best.y - 0.05,
          text: "+1 LANTERN!",
          color: "#fde047",
          life: 0.95,
          maxLife: 0.95,
        });
        this.lanterns.push({
          x: clamp(best.x + (Math.random() - 0.5) * 0.06, 0.2, 0.8),
          y: clamp(best.y + (Math.random() - 0.5) * 0.05, 0.34, 0.72),
          collected: false,
          respawn: 0,
          phase: Math.random() * 6,
          temp: true,
        });
        playSfx("hit");
      } else {
        playSfx("hit", "SFX hit (town swing)");
      }
    },
    dropLanterns() {
      for (let i = 0; i < 4; i++) {
        const ang = (Math.PI * 2 * i) / 4 + worldTime;
        this.lanterns.push({
          x: clamp(this.hero.x + Math.cos(ang) * 0.09, 0.2, 0.8),
          y: clamp(this.hero.y + Math.sin(ang) * 0.08, 0.34, 0.74),
          collected: false,
          respawn: 0,
          phase: i,
          temp: true,
        });
      }
      playSfx("click", "✦ Dropped 4 festival lanterns");
    },
    update(dt) {
      this.winterAmt += ((isWinter ? 1 : 0) - this.winterAmt) * Math.min(1, dt * 3.0);
      if (this.bell.ringAnim > 0) this.bell.ringAnim = Math.max(0, this.bell.ringAnim - dt * 1.4);

      // Bakery & Harbor Inn chimney smoke aligned to exact roof chimneys
      if (Math.random() < dt * 2.8) {
        const src = Math.random() < 0.55 ? { x: 0.325, y: 0.08 } : { x: 0.67, y: 0.1 };
        this.smoke.push({ x: src.x, y: src.y, r: 4, life: 2.3, maxLife: 2.3 });
      }
      for (let i = this.smoke.length - 1; i >= 0; i--) {
        const s = this.smoke[i];
        s.y -= dt * 0.032;
        s.x += (0.012 + Math.sin(worldTime * 2 + i) * 0.008) * dt;
        s.r += dt * 4.5;
        s.life -= dt;
        if (s.life <= 0) this.smoke.splice(i, 1);
      }

      for (const f of this.snow) {
        f.y = (f.y + f.spd * dt) % 1;
        f.x = (f.x + (f.drift + Math.sin(worldTime * 1.8 + f.phase) * 0.018) * dt + 1) % 1;
      }

      // Hero movement (WASD, click-to-walk, or charming Auto-Explore AI)
      let mx = (keys.right ? 1 : 0) - (keys.left ? 1 : 0);
      let my = (keys.down ? 1 : 0) - (keys.up ? 1 : 0);
      if (mx !== 0 || my !== 0) {
        this.hero.target = null;
      } else if (this.hero.target) {
        const dx = this.hero.target.x - this.hero.x;
        const dy = this.hero.target.y - this.hero.y;
        const d = Math.hypot(dx, dy);
        if (d < 0.014) this.hero.target = null;
        else {
          mx = dx / d;
          my = dy / d;
        }
      } else if (started && autoPlay) {
        this.bell.autoTimer -= dt;
        let goal = null;
        if (this.bell.autoTimer <= 0) {
          goal = { x: this.bell.x, y: this.bell.y + 0.06, kind: "bell" };
        } else {
          let bestD = 99;
          for (const l of this.lanterns) {
            if (l.collected) continue;
            const d = Math.hypot(l.x - this.hero.x, l.y - this.hero.y);
            if (d < bestD) {
              bestD = d;
              goal = { x: l.x, y: l.y, kind: "lantern" };
            }
          }
          if (!goal) {
            const b = this.barrels.find((item) => !item.broken);
            if (b) goal = { x: b.x, y: b.y, kind: "barrel" };
          }
        }
        if (goal) {
          const dx = goal.x - this.hero.x;
          const dy = goal.y - this.hero.y;
          const d = Math.hypot(dx, dy);
          if (goal.kind === "bell" && d < 0.055) {
            this.bell.autoTimer = 13.5;
            this.ringBell();
          } else if (goal.kind === "barrel" && d < 0.07) {
            this.smashBarrel();
          } else if (d > 0.01) {
            mx = dx / d;
            my = dy / d;
          }
        }
      }

      const len = Math.hypot(mx, my);
      this.hero.moving = len > 0.001;
      if (this.hero.moving) {
        mx /= len;
        my /= len;
        const spd = 0.21;
        this.hero.x = clamp(this.hero.x + mx * spd * dt, 0.16, 0.84);
        this.hero.y = clamp(this.hero.y + my * spd * dt, 0.3, 0.78);
        if (Math.abs(mx) > 0.08) this.hero.facing = mx >= 0 ? 1 : -1;
        this.hero.walkPhase += dt * 12;
      }

      // Collect glowing star-lanterns
      for (let i = this.lanterns.length - 1; i >= 0; i--) {
        const l = this.lanterns[i];
        if (l.collected) {
          l.respawn -= dt;
          if (l.respawn <= 0) l.collected = false;
          continue;
        }
        if (started && Math.hypot(l.x - this.hero.x, l.y - this.hero.y) < 0.05) {
          this.lanternsCount += 1;
          this.burst(l.x, l.y, "#fde047", 14);
          this.popups.push({
            x: l.x,
            y: l.y - 0.03,
            text: "+1 ✦",
            color: "#fef08a",
            life: 0.75,
            maxLife: 0.75,
          });
          playSfx("coin");
          if (l.temp) this.lanterns.splice(i, 1);
          else {
            l.collected = true;
            l.respawn = 5.5;
          }
        }
      }

      for (const b of this.barrels) {
        if (b.broken) {
          b.respawn -= dt;
          if (b.respawn <= 0) b.broken = false;
        }
      }

      for (let i = this.particles.length - 1; i >= 0; i--) {
        const p = this.particles[i];
        p.x += p.vx * dt;
        p.y += p.vy * dt;
        p.vy += dt * 0.12;
        p.life -= dt;
        if (p.life <= 0) this.particles.splice(i, 1);
      }
      for (let i = this.popups.length - 1; i >= 0; i--) {
        this.popups[i].life -= dt;
        if (this.popups[i].life <= 0) this.popups.splice(i, 1);
      }

      setHudText("stat1", el.hudStat1Val, String(this.lanternsCount));
      setHudText("stat2", el.hudStat2Val, String(this.barrelsCount));
    },
    onClick(nx, ny, vw, vh) {
      const L = computeCoverLayout(art.townMorning, vw, vh);
      const mapX = clamp((nx * vw - L.ox) / L.dw, 0, 1);
      const mapY = clamp((ny * vh - L.oy) / L.dh, 0, 1);
      if (Math.hypot(mapX - this.bell.x, mapY - this.bell.y) < 0.075) {
        this.ringBell();
        return;
      }
      const clickedBarrel = this.barrels.find(
        (b) => !b.broken && Math.hypot(b.x - mapX, b.y - mapY) < 0.055
      );
      if (clickedBarrel) {
        this.hero.target = { x: clickedBarrel.x, y: clickedBarrel.y };
        this.smashBarrel();
        return;
      }
      this.hero.target = { x: clamp(mapX, 0.16, 0.84), y: clamp(mapY, 0.3, 0.78) };
    },
    draw(ctx, vw, vh, bands) {
      const wAmt = this.winterAmt;
      const L = computeCoverLayout(art.townMorning, vw, vh);

      // 1. Pixel-Exact Crossfading 16-Bit Village Map (Morning <-> Winter Festival!)
      if (art.townMorning) {
        ctx.drawImage(art.townMorning, L.ox, L.oy, L.dw, L.dh);
      }
      if (art.townWinter && wAmt > 0.01) {
        ctx.save();
        ctx.globalAlpha = wAmt;
        ctx.drawImage(art.townWinter, L.ox, L.oy, L.dw, L.dh);
        ctx.restore();
      }

      // Animated water glints on harbor ocean
      ctx.save();
      ctx.fillStyle = `rgba(224, 247, 255, ${0.35 + bands.mid * 0.25})`;
      for (let i = 0; i < 14; i++) {
        const wx = L.x(0.08 + ((i * 0.071 + worldTime * 0.01) % 0.84));
        const wy = L.y(0.84 + (i % 4) * 0.036);
        const tw = 6 + Math.sin(worldTime * 3.8 + i * 1.7) * 5;
        if (tw > 2) ctx.fillRect(wx, wy, tw, 2.2);
      }
      ctx.restore();

      // Chimney smoke puffs
      for (const s of this.smoke) {
        ctx.fillStyle = `rgba(241, 245, 249, ${(s.life / s.maxLife) * 0.38})`;
        ctx.beginPath();
        ctx.arc(L.x(s.x), L.y(s.y), s.r * L.scale * 0.7, 0, Math.PI * 2);
        ctx.fill();
      }

      // Cozy moonlit twilight wash + warm glowing cottage window light pools in Winter
      if (wAmt > 0.03) {
        ctx.fillStyle = `rgba(12, 22, 54, ${wAmt * 0.22})`;
        ctx.fillRect(0, 0, vw, vh);
        const glows = [
          { x: 0.28, y: 0.29, r: 95, col: "253, 210, 96" },
          { x: 0.72, y: 0.29, r: 105, col: "253, 210, 96" },
          { x: 0.5, y: 0.5, r: 120, col: "196, 181, 253" },
        ];
        ctx.save();
        ctx.globalCompositeOperation = "screen";
        for (const gl of glows) {
          const gx = L.x(gl.x);
          const gy = L.y(gl.y);
          const rad = gl.r * L.scale * (0.95 + bands.bass * 0.16);
          const grad = ctx.createRadialGradient(gx, gy, 4, gx, gy, rad);
          grad.addColorStop(0, `rgba(${gl.col}, ${wAmt * 0.34})`);
          grad.addColorStop(1, `rgba(${gl.col}, 0)`);
          ctx.fillStyle = grad;
          ctx.beginPath();
          ctx.arc(gx, gy, rad, 0, Math.PI * 2);
          ctx.fill();
        }
        ctx.restore();
      }

      // 2. Depth-sorted RPG Entities (Barrels, Festival Bell Shrine, Lanterns, Hero)
      const renderables = [];

      // Festival Bell Shrine at exact center plaza
      renderables.push({
        y: this.bell.y,
        draw: () => {
          const bx = L.x(this.bell.x);
          const by = L.y(this.bell.y);
          const h = L.dh * 0.145;
          if (this.bell.ringAnim > 0.01) {
            const ringR = (1 - this.bell.ringAnim) * L.dw * 0.15 + 24;
            ctx.strokeStyle = isWinter
              ? `rgba(216, 180, 254, ${this.bell.ringAnim})`
              : `rgba(253, 224, 71, ${this.bell.ringAnim})`;
            ctx.lineWidth = 3.5;
            ctx.beginPath();
            ctx.arc(bx, by - h * 0.3, ringR, 0, Math.PI * 2);
            ctx.stroke();
          }
          // Contact shadow
          ctx.fillStyle = "rgba(8, 12, 24, 0.42)";
          ctx.beginPath();
          ctx.ellipse(bx, by + 4, h * 0.42, h * 0.13, 0, 0, Math.PI * 2);
          ctx.fill();
          const wobble = Math.sin(this.bell.ringAnim * Math.PI * 6) * this.bell.ringAnim * 0.12;
          drawSprite(ctx, "townBell", bx, by + 4, h, {
            anchorX: 0.5,
            anchorY: 0.92,
            rot: wobble,
          });
          // Retro RPG prompt tag
          ctx.fillStyle = "rgba(10, 14, 26, 0.82)";
          ctx.strokeStyle = isWinter ? "rgba(196,181,253,0.65)" : "rgba(251,191,36,0.65)";
          ctx.lineWidth = 1.2;
          ctx.beginPath();
          ctx.roundRect(bx - 52, by + 10, 104, 17, 5);
          ctx.fill();
          ctx.stroke();
          ctx.fillStyle = isWinter ? "#ede9fe" : "#fef08a";
          ctx.font = "800 9.5px ui-monospace, monospace";
          ctx.textAlign = "center";
          ctx.fillText(isWinter ? "❄ WINTER BELL [F]" : "🔔 FESTIVAL BELL [F]", bx, by + 22);
        },
      });

      // Pixel-art Wooden Barrels
      for (const b of this.barrels) {
        if (b.broken) continue;
        renderables.push({
          y: b.y,
          draw: () => {
            const bx = L.x(b.x);
            const by = L.y(b.y);
            const h = L.dh * 0.068;
            ctx.fillStyle = "rgba(8, 12, 24, 0.38)";
            ctx.beginPath();
            ctx.ellipse(bx, by + 2, h * 0.38, h * 0.15, 0, 0, Math.PI * 2);
            ctx.fill();
            drawSprite(ctx, "townBarrel", bx, by + 3, h, { anchorX: 0.5, anchorY: 0.9 });
          },
        });
      }

      // Glowing Floating Star-Lanterns
      for (const l of this.lanterns) {
        if (l.collected) continue;
        renderables.push({
          y: l.y,
          draw: () => {
            const lx = L.x(l.x);
            const bob = Math.sin(worldTime * 4.2 + l.phase) * 4.5;
            const ly = L.y(l.y) - 10 + bob;
            ctx.fillStyle = "rgba(8, 12, 24, 0.28)";
            ctx.beginPath();
            ctx.ellipse(lx, L.y(l.y) + 2, 10, 4, 0, 0, Math.PI * 2);
            ctx.fill();
            const g = ctx.createRadialGradient(lx, ly, 2, lx, ly, 26 + bands.mid * 10);
            g.addColorStop(0, "rgba(254, 240, 138, 0.85)");
            g.addColorStop(0.5, "rgba(251, 191, 36, 0.34)");
            g.addColorStop(1, "rgba(251, 191, 36, 0)");
            ctx.fillStyle = g;
            ctx.beginPath();
            ctx.arc(lx, ly, 26 + bands.mid * 10, 0, Math.PI * 2);
            ctx.fill();
            ctx.fillStyle = "#f59e0b";
            ctx.beginPath();
            ctx.roundRect(lx - 6, ly - 8, 12, 14, 4);
            ctx.fill();
            ctx.fillStyle = "#fef9c3";
            ctx.beginPath();
            ctx.roundRect(lx - 3.5, ly - 5, 7, 8, 2);
            ctx.fill();
            ctx.fillStyle = "#78350f";
            ctx.fillRect(lx - 5, ly - 10, 10, 2.5);
            ctx.fillRect(lx - 4, ly + 5.5, 8, 2);
          },
        });
      }

      // Pixel-Art Hero Adventurer Sprite
      renderables.push({
        y: this.hero.y,
        draw: () => {
          const hx = L.x(this.hero.x);
          const hy = L.y(this.hero.y);
          const h = L.dh * 0.125;
          const bob = this.hero.moving ? Math.abs(Math.sin(this.hero.walkPhase)) * 5 : Math.sin(worldTime * 3) * 1.5;
          const tilt = this.hero.moving ? Math.sin(this.hero.walkPhase) * 0.055 : 0;

          // Ground shadow
          ctx.fillStyle = "rgba(8, 12, 24, 0.42)";
          ctx.beginPath();
          ctx.ellipse(hx, hy + 2, h * 0.24, h * 0.09, 0, 0, Math.PI * 2);
          ctx.fill();

          // Warm lantern light pool around hero's hand
          const lg = ctx.createRadialGradient(
            hx - this.hero.facing * 4,
            hy - h * 0.36 - bob,
            4,
            hx,
            hy - h * 0.3,
            h * (0.65 + wAmt * 0.45 + bands.energy * 0.2)
          );
          lg.addColorStop(0, `rgba(254, 240, 138, ${0.32 + wAmt * 0.3})`);
          lg.addColorStop(1, "rgba(254, 240, 138, 0)");
          ctx.fillStyle = lg;
          ctx.beginPath();
          ctx.arc(hx, hy - h * 0.32, h * (0.65 + wAmt * 0.45 + bands.energy * 0.2), 0, Math.PI * 2);
          ctx.fill();

          drawSprite(ctx, "townHero", hx, hy + 2 - bob, h, {
            anchorX: 0.5,
            anchorY: 0.94,
            flipX: this.hero.facing < 0,
            rot: tilt,
          });
        },
      });

      renderables.sort((a, b) => a.y - b.y);
      renderables.forEach((r) => r.draw());

      // 3. Action Particles & Popups
      for (const p of this.particles) {
        ctx.globalAlpha = clamp(p.life / p.maxLife, 0, 1);
        ctx.fillStyle = p.color;
        ctx.beginPath();
        ctx.arc(L.x(p.x), L.y(p.y), p.r, 0, Math.PI * 2);
        ctx.fill();
      }
      ctx.globalAlpha = 1;

      for (const pp of this.popups) {
        const t = 1 - pp.life / pp.maxLife;
        const px = L.x(pp.x);
        const py = L.y(pp.y) - t * 26;
        ctx.globalAlpha = clamp(pp.life / pp.maxLife, 0, 1);
        ctx.font = "900 13px ui-monospace, monospace";
        ctx.textAlign = "center";
        ctx.strokeStyle = "rgba(8,10,18,0.9)";
        ctx.lineWidth = 3.5;
        ctx.strokeText(pp.text, px, py);
        ctx.fillStyle = pp.color;
        ctx.fillText(pp.text, px, py);
      }
      ctx.globalAlpha = 1;

      // 4. Multi-depth Winter Snowfall
      if (wAmt > 0.04) {
        ctx.fillStyle = `rgba(241, 248, 255, ${wAmt * 0.9})`;
        for (const f of this.snow) {
          ctx.beginPath();
          ctx.arc(f.x * vw, f.y * vh, f.r, 0, Math.PI * 2);
          ctx.fill();
        }
      }
    },
  };

  // =========================================================================
  // GAME 2: MIDNIGHT CAFÉ RHYTHM ("Midnight Rain Lo-Fi", 90 BPM Swung)
  // =========================================================================
  const lofi = {
    laneColors: ["#f472b6", "#fbbf24", "#a78bfa", "#34d399"],
    laneKeys: ["D", "F", "J", "K"],
    laneFlash: [0, 0, 0, 0],
    combo: 0,
    comboBounce: 0,
    hits: 0,
    totalNotes: 0,
    vinylAngle: 0,
    notes: [],
    popups: [],
    ripples: [],
    sparks: [],
    rain: [],
    steam: [],
    nextSpawnBeat: 1.0,
    clockBeats: 0,
    // Exact 90 BPM 2/3-swung beat map matching compiled lofi-cafe.maac:
    // 0.0 (Kick+Rhodes+Guitar), 1.0 (Snare), 1.75 (Ghost Kick), 2.0 (Guitar),
    // 2.6667 (Swung Kick+Pushed Rhodes 5/2q), 3.0 (Snare), 3.6667 (Swung Hat)
    pattern: [
      { beat: 0.0, lane: 0 },
      { beat: 1.0, lane: 1 },
      { beat: 1.75, lane: 2 },
      { beat: 2.0, lane: 3 },
      { beat: 2.6667, lane: 0 },
      { beat: 3.0, lane: 1 },
      { beat: 3.6667, lane: 2 },
    ],
    spawnAheadTo(maxBeat) {
      while (this.nextSpawnBeat < maxBeat) {
        const barIdx = Math.floor(this.nextSpawnBeat / 4);
        const barStart = barIdx * 4;
        const step = this.pattern.find((p) => barStart + p.beat >= this.nextSpawnBeat - 0.008);
        if (step) {
          const targetBeat = barStart + step.beat;
          if (!this.notes.some((n) => Math.abs(n.beat - targetBeat) < 0.05)) {
            this.notes.push({
              id: Math.random(),
              beat: targetBeat,
              lane: (step.lane + barIdx) % 4,
              hit: false,
              missed: false,
            });
          }
          this.nextSpawnBeat = targetBeat + 0.12;
        } else {
          this.nextSpawnBeat = barStart + 4.0;
        }
      }
    },
    resetForPlayback() {
      this.notes = [];
      this.popups = [];
      this.ripples = [];
      this.sparks = [];
      this.clockBeats = 0;
      this.nextSpawnBeat = 1.0; // Start catching cleanly from Beat 2 onward (no instant-0 miss!)
      this.spawnAheadTo(5.5);
    },
    init() {
      this.rain = Array.from({ length: 80 }, () => ({
        x: Math.random(),
        y: Math.random(),
        len: 10 + Math.random() * 16,
        spd: 0.72 + Math.random() * 0.52,
      }));
      this.steam = Array.from({ length: 14 }, (_, i) => ({
        t: i / 14,
        phase: Math.random() * 6,
      }));
      this.resetForPlayback();
    },
    hitLane(lane, isAuto = false) {
      this.laneFlash[lane] = 1.0;
      let best = null;
      let bestErr = 0.36;
      for (const n of this.notes) {
        if (n.hit || n.missed || n.lane !== lane) continue;
        const err = Math.abs(n.beat - this.clockBeats);
        if (err < bestErr) {
          bestErr = err;
          best = n;
        }
      }
      if (best) {
        best.hit = true;
        this.hits += 1;
        this.totalNotes += 1;
        this.combo += 1;
        this.comboBounce = 1.0;
        const grade = bestErr < 0.16 ? "PERFECT" : "GREAT";
        const col = bestErr < 0.16 ? "#fde047" : this.laneColors[lane];
        this.popups.push({
          lane,
          text: grade,
          color: col,
          life: 0.68,
          maxLife: 0.68,
        });
        this.ripples.push({ lane, r: 12, maxR: 54, life: 0.42, color: this.laneColors[lane] });
        for (let i = 0; i < 8; i++) {
          const a = -Math.PI * (0.1 + Math.random() * 0.8);
          const spd = 65 + Math.random() * 120;
          this.sparks.push({
            lane,
            dx: 0,
            dy: 0,
            vx: Math.cos(a) * spd,
            vy: Math.sin(a) * spd,
            life: 0.4,
            maxLife: 0.4,
            color: col,
          });
        }
        // Keep Auto-Play pure Lo-Fi music (zero cheesy 8-bit coin chimes over Rhodes & Guitar!);
        // manual taps get a subtle tactile click.
        if (!isAuto) {
          playSfx("click", `♪ Lo-Fi ${this.laneKeys[lane]} · ${grade} (${this.combo}x)`, 0.18);
        }
      } else if (!isAuto) {
        this.popups.push({ lane, text: "TAP", color: "#94a3b8", life: 0.38, maxLife: 0.38 });
        playSfx("click", null, 0.16);
      }
    },
    update(dt) {
      // Lock rhythm highway 100% directly to the Web Audio playback clock (0ms drift even under slow FPS!)
      if (audioReady && audioCtx && activeGame === "lofi") {
        const elapsedAudioSec = Math.max(0, audioCtx.currentTime - bgmStartCtxTime);
        this.clockBeats = elapsedAudioSec * 1.5; // Exact 90 BPM = 1.5 beats/sec
      } else {
        this.clockBeats += dt * 1.5;
      }
      this.vinylAngle += dt * 2.1;
      if (this.comboBounce > 0) this.comboBounce = Math.max(0, this.comboBounce - dt * 5);

      this.spawnAheadTo(this.clockBeats + 4.8);

      if (started && autoPlay) {
        for (const n of this.notes) {
          const diff = n.beat - this.clockBeats;
          if (!n.hit && !n.missed && diff <= 0.03 && diff >= -0.18) {
            this.hitLane(n.lane, true);
          }
        }
      }

      for (let i = this.notes.length - 1; i >= 0; i--) {
        const n = this.notes[i];
        if (!n.hit && !n.missed && this.clockBeats - n.beat > 0.34) {
          n.missed = true;
          this.totalNotes += 1;
          this.combo = 0;
          this.popups.push({ lane: n.lane, text: "MISS", color: "#fb7185", life: 0.55, maxLife: 0.55 });
        }
        if (this.clockBeats - n.beat > 1.0) this.notes.splice(i, 1);
      }

      for (let i = 0; i < 4; i++) this.laneFlash[i] = Math.max(0, this.laneFlash[i] - dt * 4.5);
      for (let i = this.popups.length - 1; i >= 0; i--) {
        this.popups[i].life -= dt;
        if (this.popups[i].life <= 0) this.popups.splice(i, 1);
      }
      for (let i = this.ripples.length - 1; i >= 0; i--) {
        this.ripples[i].life -= dt;
        if (this.ripples[i].life <= 0) this.ripples.splice(i, 1);
      }
      for (let i = this.sparks.length - 1; i >= 0; i--) {
        const s = this.sparks[i];
        s.dx += s.vx * dt;
        s.dy += s.vy * dt;
        s.vy += 260 * dt;
        s.life -= dt;
        if (s.life <= 0) this.sparks.splice(i, 1);
      }
      for (const r of this.rain) {
        r.y = (r.y + r.spd * dt) % 1;
        r.x = (r.x - r.spd * 0.16 * dt + 1) % 1;
      }
      for (const s of this.steam) s.t = (s.t + dt * 0.3) % 1;

      const acc = this.totalNotes > 0 ? Math.round((this.hits / this.totalNotes) * 100) : 100;
      setHudText("stat1", el.hudStat1Val, `${this.combo}x`);
      setHudText("stat2", el.hudStat2Val, `${acc}%`);
    },
    onClick(nx) {
      if (nx >= 0.57 && nx <= 0.97) {
        const lane = clamp(Math.floor(((nx - 0.57) / 0.4) * 4), 0, 3);
        this.hitLane(lane, false);
      } else {
        playSfx("click", "♪ Vinyl turntable nudge", 0.34);
      }
    },
    draw(ctx, vw, vh, bands) {
      const L = computeCoverLayout(art.lofiBg, vw, vh);

      // 1. Hand-Pixelled Rainy Midnight Lo-Fi Café Background
      if (art.lofiBg) {
        ctx.drawImage(art.lofiBg, L.ox, L.oy, L.dw, L.dh);
      } else {
        ctx.fillStyle = "#120b1f";
        ctx.fillRect(0, 0, vw, vh);
      }

      // 2. Animated Rain Streaks masked cleanly over the glass window panes
      ctx.save();
      const wx = L.x(0.072);
      const wy = L.y(0.11);
      const ww = L.dw * 0.455;
      const wh = L.dh * 0.58;
      ctx.beginPath();
      ctx.rect(wx, wy, ww, wh);
      ctx.clip();
      ctx.strokeStyle = "rgba(232, 200, 248, 0.36)";
      ctx.lineWidth = 1.25;
      ctx.beginPath();
      for (const r of this.rain) {
        const rx = wx + r.x * ww;
        const ry = wy + r.y * wh;
        ctx.moveTo(rx, ry);
        ctx.lineTo(rx - 4.5, ry + r.len);
      }
      ctx.stroke();
      ctx.restore();

      // 3. Warm Audio-Reactive Desk Lamp Glow + Rising Coffee Steam + Cat Zzz
      const lampX = L.x(0.55);
      const lampY = L.y(0.61);
      ctx.save();
      ctx.globalCompositeOperation = "screen";
      const lg = ctx.createRadialGradient(lampX, lampY, 6, lampX, lampY, L.dw * (0.14 + bands.bass * 0.04));
      lg.addColorStop(0, `rgba(253, 212, 110, ${0.26 + bands.bass * 0.14})`);
      lg.addColorStop(1, "rgba(253, 212, 110, 0)");
      ctx.fillStyle = lg;
      ctx.beginPath();
      ctx.arc(lampX, lampY, L.dw * (0.14 + bands.bass * 0.04), 0, Math.PI * 2);
      ctx.fill();
      ctx.restore();

      // Rising coffee steam curls above the ceramic mug
      const mugX = L.x(0.502);
      const mugY = L.y(0.775);
      for (const s of this.steam) {
        const sy = mugY - s.t * L.dh * 0.1;
        const sx = mugX + Math.sin(s.t * 5.2 + s.phase + worldTime * 1.4) * (5 + bands.mid * 7);
        ctx.fillStyle = `rgba(254, 243, 199, ${(1 - s.t) * 0.28})`;
        ctx.beginPath();
        ctx.arc(sx, sy, 3 + s.t * 5.5, 0, Math.PI * 2);
        ctx.fill();
      }

      // Floating dreamy Zzz above the curled-up windowsill cat
      const catX = L.x(0.45);
      const catY = L.y(0.635);
      const zFloat = (worldTime * 0.65) % 1;
      ctx.fillStyle = `rgba(253, 224, 71, ${(1 - zFloat) * 0.72})`;
      ctx.font = "800 11px ui-monospace, monospace";
      ctx.textAlign = "center";
      ctx.fillText("z", catX - 18, catY - zFloat * 16);
      ctx.fillStyle = `rgba(244, 180, 224, ${(1 - ((zFloat + 0.5) % 1)) * 0.7})`;
      ctx.fillText("z", catX - 27, catY - 8 - ((zFloat + 0.5) % 1) * 18);

      // 4. Real 16-Bit Vintage Vinyl Turntable resting on Left Mahogany Counter
      const tx = L.x(0.245);
      const ty = L.y(0.845);
      const th = L.dh * 0.22;
      // Soft counter contact shadow
      ctx.fillStyle = "rgba(8, 4, 12, 0.45)";
      ctx.beginPath();
      ctx.ellipse(tx, ty + th * 0.34, th * 0.9, th * 0.14, 0, 0, Math.PI * 2);
      ctx.fill();
      drawSprite(ctx, "lofiTurntable", tx, ty, th, { anchorX: 0.5, anchorY: 0.5 });

      // Animated spinning specular sheen on the vinyl disc synced to 90 BPM!
      const platterX = tx - th * 0.16;
      const platterY = ty - th * 0.08;
      ctx.save();
      ctx.translate(platterX, platterY);
      ctx.scale(1, 0.45);
      ctx.rotate(this.vinylAngle);
      ctx.strokeStyle = `rgba(244, 180, 224, ${0.28 + bands.bass * 0.25})`;
      ctx.lineWidth = 2.5;
      ctx.beginPath();
      ctx.arc(0, 0, th * 0.42, 0, 0.75);
      ctx.stroke();
      ctx.beginPath();
      ctx.arc(0, 0, th * 0.42, Math.PI, Math.PI + 0.75);
      ctx.stroke();
      ctx.restore();

      // 5. Right Half: High-Craft Translucent 4-Lane Lo-Fi Beat Highway
      const hwX = vw * 0.575;
      const hwY = vh * 0.14;
      const hwW = vw * 0.395;
      const hwH = vh * 0.81;
      const laneW = hwW / 4;
      const hitY = hwY + hwH * 0.78;
      const pxPerBeat = (hitY - hwY - 26) / 3.6;

      // Frosted dark-glass highway frame with subtle neon border
      ctx.fillStyle = "rgba(9, 7, 20, 0.82)";
      ctx.strokeStyle = "rgba(244, 114, 182, 0.45)";
      ctx.lineWidth = 1.6;
      ctx.beginPath();
      ctx.roundRect(hwX, hwY, hwW, hwH, 12);
      ctx.fill();
      ctx.stroke();

      // Subtle floating Combo centerpiece inside highway upper-middle
      if (this.combo >= 2) {
        const sc = 1 + this.comboBounce * 0.18;
        ctx.save();
        ctx.translate(hwX + hwW * 0.5, hwY + hwH * 0.25);
        ctx.scale(sc, sc);
        ctx.fillStyle = "rgba(255, 255, 255, 0.16)";
        ctx.font = "900 44px ui-monospace, monospace";
        ctx.textAlign = "center";
        ctx.fillText(String(this.combo), 0, 0);
        ctx.fillStyle = "rgba(244, 180, 224, 0.42)";
        ctx.font = "800 10.5px ui-monospace, monospace";
        ctx.fillText("COMBO · 90 BPM SWING", 0, 16);
        ctx.restore();
      }

      // Lane press flash beams & dividers
      for (let i = 0; i < 4; i++) {
        const lx = hwX + i * laneW;
        if (this.laneFlash[i] > 0.01) {
          const beam = ctx.createLinearGradient(0, hwY, 0, hitY);
          beam.addColorStop(0, "rgba(0,0,0,0)");
          beam.addColorStop(1, this.laneColors[i]);
          ctx.globalAlpha = this.laneFlash[i] * 0.38;
          ctx.fillStyle = beam;
          ctx.fillRect(lx + 2, hwY + 4, laneW - 4, hitY - hwY);
          ctx.globalAlpha = 1;
        }
        if (i > 0) {
          ctx.strokeStyle = "rgba(148, 163, 184, 0.15)";
          ctx.lineWidth = 1;
          ctx.beginPath();
          ctx.moveTo(lx, hwY + 12);
          ctx.lineTo(lx, hitY + 34);
          ctx.stroke();
        }
      }

      // Scrolling Beat Measure Lines
      const firstBeat = Math.ceil(this.clockBeats);
      ctx.strokeStyle = "rgba(244, 180, 224, 0.16)";
      ctx.lineWidth = 1;
      for (let b = firstBeat; b < this.clockBeats + 3.8; b += 1) {
        const y = hitY - (b - this.clockBeats) * pxPerBeat;
        if (y >= hwY + 10 && y <= hitY) {
          ctx.beginPath();
          ctx.moveTo(hwX + 8, y);
          ctx.lineTo(hwX + hwW - 8, y);
          ctx.stroke();
        }
      }

      // Receptor Line & Key Targets
      ctx.strokeStyle = "rgba(255, 255, 255, 0.42)";
      ctx.lineWidth = 2;
      ctx.beginPath();
      ctx.moveTo(hwX + 10, hitY);
      ctx.lineTo(hwX + hwW - 10, hitY);
      ctx.stroke();

      for (let i = 0; i < 4; i++) {
        const cx = hwX + (i + 0.5) * laneW;
        const glow = this.laneFlash[i];
        ctx.fillStyle = glow > 0.1 ? this.laneColors[i] : "rgba(15, 23, 42, 0.92)";
        ctx.strokeStyle = this.laneColors[i];
        ctx.lineWidth = 2.5;
        ctx.beginPath();
        ctx.arc(cx, hitY, 17 + glow * 4.5, 0, Math.PI * 2);
        ctx.fill();
        ctx.stroke();
        ctx.fillStyle = glow > 0.1 ? "#0b0d14" : "#f8fafc";
        ctx.font = "800 13px ui-monospace, monospace";
        ctx.textAlign = "center";
        ctx.fillText(this.laneKeys[i], cx, hitY + 4.5);
      }

      // Falling Glowing Note Gems
      for (const n of this.notes) {
        if (n.hit) continue;
        const y = hitY - (n.beat - this.clockBeats) * pxPerBeat;
        if (y < hwY + 14 || y > hitY + 26) continue;
        const cx = hwX + (n.lane + 0.5) * laneW;
        const col = this.laneColors[n.lane];
        ctx.save();
        ctx.shadowColor = col;
        ctx.shadowBlur = 14;
        ctx.fillStyle = col;
        ctx.beginPath();
        ctx.roundRect(cx - laneW * 0.33, y - 9, laneW * 0.66, 18, 9);
        ctx.fill();
        ctx.fillStyle = "rgba(255,255,255,0.82)";
        ctx.beginPath();
        ctx.roundRect(cx - laneW * 0.22, y - 4.5, laneW * 0.44, 5, 3);
        ctx.fill();
        ctx.restore();
      }

      // Hit Ripples & Sparks
      for (const rp of this.ripples) {
        const t = 1 - rp.life / 0.42;
        const cx = hwX + (rp.lane + 0.5) * laneW;
        ctx.strokeStyle = rp.color;
        ctx.globalAlpha = clamp(rp.life / 0.42, 0, 1);
        ctx.lineWidth = 2.5;
        ctx.beginPath();
        ctx.arc(cx, hitY, lerp(rp.r, rp.maxR, t), 0, Math.PI * 2);
        ctx.stroke();
      }
      for (const sp of this.sparks) {
        const cx = hwX + (sp.lane + 0.5) * laneW;
        ctx.globalAlpha = clamp(sp.life / sp.maxLife, 0, 1);
        ctx.fillStyle = sp.color;
        ctx.fillRect(cx + sp.dx - 2, hitY + sp.dy - 2, 4, 4);
      }
      ctx.globalAlpha = 1;

      // Judgment Popups
      for (const p of this.popups) {
        const cx = hwX + (p.lane + 0.5) * laneW;
        const t = 1 - p.life / p.maxLife;
        ctx.globalAlpha = clamp(p.life / p.maxLife, 0, 1);
        ctx.font = "900 12.5px ui-monospace, monospace";
        ctx.textAlign = "center";
        ctx.strokeStyle = "rgba(8, 10, 18, 0.9)";
        ctx.lineWidth = 3;
        ctx.strokeText(p.text, cx, hitY - 28 - t * 24);
        ctx.fillStyle = p.color;
        ctx.fillText(p.text, cx, hitY - 28 - t * 24);
      }
      ctx.globalAlpha = 1;

      // Live Spectrum Equalizer Bar beneath Receptor
      const eqY = hwY + hwH - 16;
      const bars = 24;
      const bw = (hwW - 28) / bars;
      for (let i = 0; i < bars; i++) {
        const val = bands.bins
          ? bands.bins[i % bands.bins.length] / 255
          : 0.25 + 0.2 * Math.sin(worldTime * 4 + i * 0.6);
        const bh = Math.max(4, val * 42);
        ctx.fillStyle = this.laneColors[i % 4];
        ctx.globalAlpha = 0.78;
        ctx.fillRect(hwX + 14 + i * bw, eqY - bh, bw - 3, bh);
      }
      ctx.globalAlpha = 1;
    },
  };

  // =========================================================================
  // GAME 3: 16-BIT ARCADE CYBER BOSS SHMUP ("Hyperdrive Synthwave", 128 BPM)
  // =========================================================================
  const cyber = {
    score: 0,
    wave: 1,
    scrollY: 0,
    ship: { x: 0.5, y: 0.79, vx: 0, vy: 0, fireCd: 0, dashCd: 0, invuln: 0, muzzle: 0, ghosts: [] },
    boss: { x: 0.5, y: 0.31, hp: 100, maxHp: 100, flash: 0, fireTimer: 0.5, phase: 0, muzzle: 0 },
    playerBullets: [],
    enemyBullets: [],
    shards: [],
    particles: [],
    stars: [],
    empWave: 0,
    init() {
      this.score = 0;
      this.wave = 1;
      this.scrollY = 0;
      this.ship = { x: 0.5, y: 0.79, vx: 0, vy: 0, fireCd: 0, dashCd: 0, invuln: 0, muzzle: 0, ghosts: [] };
      // Boss Patrol Init
      this.boss = { x: 0.5, y: 0.37, hp: 100, maxHp: 100, flash: 0, fireTimer: 0.45, phase: 0, muzzle: 0 };
      this.playerBullets = [];
      this.enemyBullets = [];
      this.shards = [];
      this.particles = [];
      this.empWave = 0;
      this.stars = Array.from({ length: 60 }, () => ({
        x: Math.random(),
        y: Math.random(),
        len: 6 + Math.random() * 14,
        spd: 0.35 + Math.random() * 0.55,
      }));
    },
    burst(nx, ny, color, count = 14) {
      for (let i = 0; i < count; i++) {
        const a = (Math.PI * 2 * i) / count + (Math.random() - 0.5) * 0.4;
        const s = 0.08 + Math.random() * 0.28;
        this.particles.push({
          x: nx,
          y: ny,
          vx: Math.cos(a) * s,
          vy: Math.sin(a) * s,
          life: 0.38 + Math.random() * 0.32,
          maxLife: 0.7,
          r: 2 + Math.random() * 3.5,
          color,
        });
      }
    },
    fireVolley() {
      if (this.ship.fireCd > 0) return;
      this.ship.fireCd = 0.13;
      this.ship.muzzle = 1.0;
      this.playerBullets.push(
        { x: this.ship.x - 0.022, y: this.ship.y - 0.035, vy: -1.05 },
        { x: this.ship.x + 0.022, y: this.ship.y - 0.035, vy: -1.05 }
      );
    },
    phaseDash() {
      if (this.ship.dashCd > 0) return;
      this.ship.dashCd = 0.72;
      this.ship.invuln = 0.5;
      const oldX = this.ship.x;
      const dir = this.ship.x < 0.5 ? 0.17 : -0.17;
      this.ship.x = clamp(this.ship.x + dir, 0.1, 0.9);
      for (let i = 0; i < 4; i++) {
        this.ship.ghosts.push({
          x: lerp(oldX, this.ship.x, i / 4),
          y: this.ship.y,
          life: 0.32 - i * 0.04,
          maxLife: 0.32,
        });
      }
      this.burst(this.ship.x, this.ship.y, "#22d3ee", 14);
      playSfx("jump", "⚡ Phase Dash (invulnerable)");
    },
    triggerEmpBomb() {
      this.empWave = 1.0;
      screenShake = 9;
      hitStop = 0.04;
      let cleared = 0;
      for (const eb of this.enemyBullets) {
        this.shards.push({ x: eb.x, y: eb.y, vx: (Math.random() - 0.5) * 0.08, vy: 0.06 });
        cleared++;
      }
      this.enemyBullets = [];
      this.boss.hp = Math.max(1, this.boss.hp - 12);
      this.boss.flash = 1.0;
      this.score += 180 + cleared * 25;
      this.burst(this.ship.x, this.ship.y, "#38bdf8", 24);
      playSfx("hit", `✦ EMP Overdrive! (${cleared} bullets -> shards)`);
    },
    update(dt) {
      this.scrollY += dt * 0.24;
      if (this.ship.fireCd > 0) this.ship.fireCd -= dt;
      if (this.ship.dashCd > 0) this.ship.dashCd -= dt;
      if (this.ship.invuln > 0) this.ship.invuln -= dt;
      if (this.ship.muzzle > 0) this.ship.muzzle = Math.max(0, this.ship.muzzle - dt * 10);
      if (this.boss.flash > 0) this.boss.flash = Math.max(0, this.boss.flash - dt * 15);
      if (this.boss.muzzle > 0) this.boss.muzzle = Math.max(0, this.boss.muzzle - dt * 7);
      if (this.empWave > 0) this.empWave = Math.max(0, this.empWave - dt * 2.2);

      for (const s of this.stars) s.y = (s.y + s.spd * dt) % 1;
      for (let i = this.ship.ghosts.length - 1; i >= 0; i--) {
        this.ship.ghosts[i].life -= dt;
        if (this.ship.ghosts[i].life <= 0) this.ship.ghosts.splice(i, 1);
      }

      // Boss Patrol & Bullet-Hell Patterns synced to 128 BPM (cleanly clear of top HUD tabs)
      this.boss.x = 0.5 + Math.sin(worldTime * 0.85) * 0.24;
      this.boss.y = 0.37 + Math.sin(worldTime * 1.7) * 0.028;

      // Damaged smoke/sparks when Boss HP < 40%
      if (this.boss.hp / this.boss.maxHp < 0.4 && Math.random() < dt * 14) {
        this.particles.push({
          x: this.boss.x + (Math.random() - 0.5) * 0.1,
          y: this.boss.y + (Math.random() - 0.5) * 0.06,
          vx: (Math.random() - 0.5) * 0.06,
          vy: -0.05 - Math.random() * 0.05,
          life: 0.45,
          maxLife: 0.45,
          r: 2.5 + Math.random() * 2.5,
          color: Math.random() < 0.5 ? "#fb923c" : "#fde047",
        });
      }

      this.boss.fireTimer -= dt;
      if (started && this.boss.fireTimer <= 0) {
        this.boss.phase = (this.boss.phase + 1) % 3;
        this.boss.muzzle = 1.0;
        this.boss.fireTimer = 0.9375; // 2 beats @ 128 BPM
        if (this.boss.phase === 0) {
          const count = 12;
          for (let i = 0; i < count; i++) {
            const a = (Math.PI * 2 * i) / count + worldTime;
            this.enemyBullets.push({
              x: this.boss.x,
              y: this.boss.y + 0.05,
              vx: Math.cos(a) * 0.22,
              vy: Math.sin(a) * 0.26,
              color: "#f43f5e",
            });
          }
        } else if (this.boss.phase === 1) {
          const baseAng = Math.atan2(this.ship.y - this.boss.y, this.ship.x - this.boss.x);
          for (let i = -2; i <= 2; i++) {
            const a = baseAng + i * 0.2;
            this.enemyBullets.push({
              x: this.boss.x - 0.05,
              y: this.boss.y + 0.06,
              vx: Math.cos(a) * 0.29,
              vy: Math.sin(a) * 0.33,
              color: "#e879f9",
            });
            this.enemyBullets.push({
              x: this.boss.x + 0.05,
              y: this.boss.y + 0.06,
              vx: Math.cos(a) * 0.29,
              vy: Math.sin(a) * 0.33,
              color: "#e879f9",
            });
          }
        } else {
          for (let i = 0; i < 7; i++) {
            const a = Math.PI * 0.18 + (i / 6) * Math.PI * 0.64;
            this.enemyBullets.push({
              x: this.boss.x,
              y: this.boss.y + 0.06,
              vx: Math.cos(a) * 0.24,
              vy: Math.sin(a) * 0.3,
              color: "#fbbf24",
            });
          }
        }
      }

      // Player Movement (Manual or Smart Bullet-Dodging Auto-Pilot)
      let mx = (keys.right ? 1 : 0) - (keys.left ? 1 : 0);
      let my = (keys.down ? 1 : 0) - (keys.up ? 1 : 0);
      if (mx === 0 && my === 0 && started && autoPlay) {
        let desiredX = this.boss.x + Math.sin(worldTime * 2.1) * 0.1;
        let desiredY = 0.79 + Math.cos(worldTime * 1.4) * 0.05;
        for (const eb of this.enemyBullets) {
          const dx = this.ship.x - eb.x;
          const dy = this.ship.y - eb.y;
          const d = Math.hypot(dx, dy);
          if (d < 0.145 && d > 0.001) {
            desiredX += (dx / d) * 0.2;
            desiredY += (dy / d) * 0.13;
          }
        }
        mx = clamp((desiredX - this.ship.x) * 6, -1, 1);
        my = clamp((desiredY - this.ship.y) * 6, -1, 1);
        this.fireVolley();
      } else if (keys.space) {
        this.fireVolley();
      }

      const spd = 0.44;
      this.ship.vx = mx * spd;
      this.ship.vy = my * spd;
      this.ship.x = clamp(this.ship.x + this.ship.vx * dt, 0.08, 0.92);
      this.ship.y = clamp(this.ship.y + this.ship.vy * dt, 0.48, 0.9);

      // Update Player Lasers -> Boss Hit
      for (let i = this.playerBullets.length - 1; i >= 0; i--) {
        const b = this.playerBullets[i];
        b.y += b.vy * dt;
        if (b.y < 0.05) {
          this.playerBullets.splice(i, 1);
          continue;
        }
        if (Math.hypot(b.x - this.boss.x, b.y - this.boss.y) < 0.095) {
          this.playerBullets.splice(i, 1);
          this.boss.hp -= 2.3;
          this.boss.flash = Math.max(this.boss.flash, 0.36);
          this.score += 35;
          this.burst(b.x, b.y, "#38bdf8", 5);
          if (Math.random() < 0.26) {
            this.shards.push({
              x: this.boss.x + (Math.random() - 0.5) * 0.09,
              y: this.boss.y + 0.05,
              vx: (Math.random() - 0.5) * 0.07,
              vy: 0.13,
            });
          }
          if (this.boss.hp <= 0) {
            this.wave += 1;
            this.boss.maxHp = 100 + (this.wave - 1) * 25;
            this.boss.hp = this.boss.maxHp;
            this.score += 1200;
            screenShake = 12;
            hitStop = 0.06;
            this.enemyBullets = [];
            this.burst(this.boss.x, this.boss.y, "#f43f5e", 34);
            this.burst(this.boss.x, this.boss.y, "#fbbf24", 26);
            this.burst(this.boss.x, this.boss.y, "#22d3ee", 24);
            playSfx("hit", `⚡ DREADNOUGHT DESTROYED! Wave ${this.wave}`);
          }
        }
      }

      for (let i = this.enemyBullets.length - 1; i >= 0; i--) {
        const eb = this.enemyBullets[i];
        eb.x += eb.vx * dt;
        eb.y += eb.vy * dt;
        if (eb.x < -0.05 || eb.x > 1.05 || eb.y < -0.05 || eb.y > 1.05) {
          this.enemyBullets.splice(i, 1);
          continue;
        }
        const dist = Math.hypot(eb.x - this.ship.x, eb.y - this.ship.y);
        if (dist < 0.065 && dist >= 0.032 && Math.random() < 0.25) {
          // Arcade bullet graze spark!
          this.score += 5;
          this.burst((eb.x + this.ship.x) * 0.5, (eb.y + this.ship.y) * 0.5, "#67e8f9", 2);
        } else if (this.ship.invuln <= 0 && dist < 0.03) {
          this.enemyBullets.splice(i, 1);
          this.ship.invuln = 0.85;
          screenShake = 7;
          hitStop = 0.03;
          this.burst(this.ship.x, this.ship.y, "#f43f5e", 18);
          playSfx("hit", "Shield grazed! Brief invulnerability");
        }
      }

      for (let i = this.shards.length - 1; i >= 0; i--) {
        const sh = this.shards[i];
        const dx = this.ship.x - sh.x;
        const dy = this.ship.y - sh.y;
        const d = Math.hypot(dx, dy);
        if (d < 0.26 && d > 0.001) {
          sh.vx += (dx / d) * dt * 2.0;
          sh.vy += (dy / d) * dt * 2.0;
        }
        sh.x += sh.vx * dt;
        sh.y += sh.vy * dt;
        if (d < 0.044) {
          this.shards.splice(i, 1);
          this.score += 120;
          this.burst(sh.x, sh.y, "#fde047", 8);
          playSfx("coin", null, 0.55);
        } else if (sh.y > 1.05) {
          this.shards.splice(i, 1);
        }
      }

      for (let i = this.particles.length - 1; i >= 0; i--) {
        const p = this.particles[i];
        p.x += p.vx * dt;
        p.y += p.vy * dt;
        p.life -= dt;
        if (p.life <= 0) this.particles.splice(i, 1);
      }

      const hpPct = Math.max(0, Math.round((this.boss.hp / this.boss.maxHp) * 100));
      setHudText("stat1", el.hudStat1Val, String(this.score));
      setHudText("stat2", el.hudStat2Val, `${hpPct}% (W${this.wave})`);
    },
    onClick(nx, ny) {
      this.ship.x = clamp(nx, 0.08, 0.92);
      this.ship.y = clamp(ny, 0.48, 0.9);
      this.fireVolley();
    },
    draw(ctx, vw, vh, bands) {
      const kickPulse = Math.pow(Math.max(0, Math.sin(getBgmLoopTime() * (128 / 60) * Math.PI)), 4);
      const pulse = Math.max(kickPulse * 0.65, bands.bass);

      // 1. Seamless Mirrored Vertical-Scrolling 16-Bit Orbital Megastructure Trench
      if (art.cyberBg) {
        const L = computeCoverLayout(art.cyberBg, vw, vh);
        const tileH = L.dh;
        const period = tileH * 2;
        const offset = (this.scrollY * tileH) % period;
        for (let k = -1; k <= 2; k++) {
          const y0 = offset + k * period;
          const upY = y0 - period;
          // Upright tile covers [upY, upY + tileH]; cull offscreen tiles.
          if (upY + tileH > 0 && upY < vh) {
            ctx.drawImage(art.cyberBg, L.ox, upY, L.dw, tileH);
          }
          // Vertically flipped mirror tile covers [y0 - tileH, y0]; cull offscreen tiles.
          if (y0 > 0 && y0 - tileH < vh) {
            ctx.save();
            ctx.translate(0, y0);
            ctx.scale(1, -1);
            ctx.drawImage(art.cyberBg, L.ox, 0, L.dw, tileH);
            ctx.restore();
          }
        }
        // Moody synthwave indigo-violet tint so glowing bullets & pixel ships pop at 100% contrast
        ctx.fillStyle = `rgba(12, 6, 30, ${0.44 - pulse * 0.08})`;
        ctx.fillRect(0, 0, vw, vh);
      } else {
        ctx.fillStyle = "#080418";
        ctx.fillRect(0, 0, vw, vh);
      }

      // Fast parallax star-speed streaks
      ctx.fillStyle = "rgba(186, 230, 253, 0.55)";
      for (const s of this.stars) {
        ctx.fillRect(s.x * vw, s.y * vh, 1.5, s.len);
      }

      // EMP Overdrive Shockwave
      if (this.empWave > 0) {
        const r = (1 - this.empWave) * vw * 0.68;
        ctx.strokeStyle = `rgba(34, 211, 238, ${this.empWave})`;
        ctx.lineWidth = 6;
        ctx.beginPath();
        ctx.arc(vw * this.ship.x, vh * this.ship.y, r, 0, Math.PI * 2);
        ctx.stroke();
      }

      // 2. Real 16-Bit Cybernetic Dreadnought Boss Sprite
      const bx = vw * this.boss.x;
      const by = vh * this.boss.y;
      const bossH = Math.min(vw * 0.21, vh * 0.29);
      const bossScale = 1 + pulse * 0.055;

      // Audio-reactive crimson-magenta core aura pulsing to 128 BPM kick sidechain!
      ctx.save();
      ctx.globalCompositeOperation = "screen";
      const bgGlow = ctx.createRadialGradient(bx, by, 8, bx, by, bossH * (0.95 + pulse * 0.35));
      bgGlow.addColorStop(0, `rgba(244, 63, 94, ${0.48 + pulse * 0.28})`);
      bgGlow.addColorStop(0.55, `rgba(168, 85, 247, ${0.22 + pulse * 0.14})`);
      bgGlow.addColorStop(1, "rgba(0,0,0,0)");
      ctx.fillStyle = bgGlow;
      ctx.beginPath();
      ctx.arc(bx, by, bossH * (0.95 + pulse * 0.35), 0, Math.PI * 2);
      ctx.fill();
      ctx.restore();

      drawSprite(ctx, "cyberBoss", bx, by, bossH, {
        scaleX: bossScale,
        scaleY: bossScale,
        flash: this.boss.flash,
      });

      // Muzzle glow on boss cannons when firing
      if (this.boss.muzzle > 0.1) {
        ctx.fillStyle = `rgba(253, 224, 71, ${this.boss.muzzle * 0.85})`;
        ctx.beginPath();
        ctx.arc(bx - bossH * 0.28, by + bossH * 0.38, 12 * this.boss.muzzle, 0, Math.PI * 2);
        ctx.arc(bx + bossH * 0.28, by + bossH * 0.38, 12 * this.boss.muzzle, 0, Math.PI * 2);
        ctx.fill();
      }

      // Arcade Boss HP Bar above Boss
      const barW = 166;
      const barX = bx - barW / 2;
      const barY = by - bossH * 0.58 - 18;
      ctx.fillStyle = "rgba(7, 10, 22, 0.88)";
      ctx.strokeStyle = "rgba(244, 63, 94, 0.65)";
      ctx.lineWidth = 1.2;
      ctx.beginPath();
      ctx.roundRect(barX - 4, barY - 17, barW + 8, 28, 5);
      ctx.fill();
      ctx.stroke();
      ctx.fillStyle = "#cffafe";
      ctx.font = "800 9.5px ui-monospace, monospace";
      ctx.textAlign = "center";
      ctx.fillText(`DREADNOUGHT CORE · MK.${this.wave}`, bx, barY - 5);
      ctx.fillStyle = "#1f1224";
      ctx.fillRect(barX, barY, barW, 7);
      ctx.fillStyle = "#f43f5e";
      ctx.fillRect(barX, barY, barW * clamp(this.boss.hp / this.boss.maxHp, 0, 1), 7);

      // 3. Collectible Energy Shards
      for (const sh of this.shards) {
        const sx = vw * sh.x;
        const sy = vh * sh.y;
        ctx.save();
        ctx.translate(sx, sy);
        ctx.rotate(worldTime * 6);
        ctx.fillStyle = "#fde047";
        ctx.strokeStyle = "#fffbeb";
        ctx.lineWidth = 1;
        ctx.beginPath();
        ctx.moveTo(0, -7);
        ctx.lineTo(5.5, 0);
        ctx.lineTo(0, 7);
        ctx.lineTo(-5.5, 0);
        ctx.closePath();
        ctx.fill();
        ctx.stroke();
        ctx.restore();
      }

      // 4. Twin Cyan Plasma Laser Bolts
      ctx.save();
      ctx.shadowColor = "#22d3ee";
      ctx.shadowBlur = 12;
      for (const b of this.playerBullets) {
        const lx = vw * b.x;
        const ly = vh * b.y;
        ctx.fillStyle = "#22d3ee";
        ctx.fillRect(lx - 3, ly - 13, 6, 24);
        ctx.fillStyle = "#ffffff";
        ctx.fillRect(lx - 1.2, ly - 11, 2.4, 20);
      }
      ctx.restore();

      // 5. High-Contrast Outlined Arcade Danmaku Bullets
      for (const eb of this.enemyBullets) {
        const ex = vw * eb.x;
        const ey = vh * eb.y;
        ctx.fillStyle = "rgba(5, 5, 16, 0.85)";
        ctx.beginPath();
        ctx.arc(ex, ey, 8.2, 0, Math.PI * 2);
        ctx.fill();
        ctx.fillStyle = eb.color;
        ctx.beginPath();
        ctx.arc(ex, ey, 6.4, 0, Math.PI * 2);
        ctx.fill();
        ctx.fillStyle = "#ffffff";
        ctx.beginPath();
        ctx.arc(ex, ey, 2.8, 0, Math.PI * 2);
        ctx.fill();
      }

      // 6. Phase Dash Cyan Ghosts + Real 16-Bit Starfighter Sprite
      const shipH = Math.min(vw * 0.088, vh * 0.13);
      for (const g of this.ship.ghosts) {
        drawSprite(ctx, "cyberShip", vw * g.x, vh * g.y, shipH, {
          alpha: (g.life / g.maxLife) * 0.48,
          flash: 0.65,
        });
      }

      const sx = vw * this.ship.x;
      const sy = vh * this.ship.y;
      const bankRot = clamp(this.ship.vx * 0.42, -0.26, 0.26);

      // Flickering twin ion thruster glow beneath sprite
      ctx.save();
      ctx.translate(sx, sy);
      ctx.rotate(bankRot);
      const flameLen = 12 + Math.sin(worldTime * 48) * 5 + pulse * 6;
      const fg = ctx.createRadialGradient(0, shipH * 0.45, 2, 0, shipH * 0.5, flameLen + 14);
      fg.addColorStop(0, "rgba(103, 232, 249, 0.85)");
      fg.addColorStop(1, "rgba(34, 211, 238, 0)");
      ctx.fillStyle = fg;
      ctx.beginPath();
      ctx.arc(0, shipH * 0.48, flameLen + 14, 0, Math.PI * 2);
      ctx.fill();
      if (this.ship.invuln > 0) {
        ctx.strokeStyle = "rgba(56, 189, 248, 0.85)";
        ctx.lineWidth = 2.2;
        ctx.beginPath();
        ctx.arc(0, 0, shipH * 0.62, 0, Math.PI * 2);
        ctx.stroke();
      }
      ctx.restore();

      drawSprite(ctx, "cyberShip", sx, sy, shipH, {
        rot: bankRot,
        flash: this.ship.invuln > 0.65 ? 0.8 : 0,
      });

      // Tiny glowing arcade hitbox core dot
      ctx.fillStyle = "#ffffff";
      ctx.beginPath();
      ctx.arc(sx, sy - 2, 2.5, 0, Math.PI * 2);
      ctx.fill();

      // 7. Explosion & Graze Sparks
      for (const p of this.particles) {
        ctx.globalAlpha = clamp(p.life / p.maxLife, 0, 1);
        ctx.fillStyle = p.color;
        ctx.beginPath();
        ctx.arc(vw * p.x, vh * p.y, p.r, 0, Math.PI * 2);
        ctx.fill();
      }
      ctx.globalAlpha = 1;
    },
  };

  // =========================================================================
  // GAME 4: HD-2D CITADEL JRPG BOSS BATTLE ("Citadel Overture", 116 BPM)
  // =========================================================================
  const jrpg = {
    turn: 1,
    phase: 1,
    dragon: { hp: 2400, maxHp: 2400, flash: 0, recoil: 0, breathAnim: 0, intentCount: 3 },
    party: [
      { id: "knight", sprite: "jrpgKnight", name: "Rowan", role: "Paladin", hp: 420, maxHp: 420, mp: 80, maxMp: 80, x: 0.66, y: 0.64, lunge: 0, flash: 0, col: "#38bdf8" },
      { id: "mage", sprite: "jrpgMage", name: "Lyra", role: "Mage", hp: 310, maxHp: 310, mp: 140, maxMp: 140, x: 0.76, y: 0.73, lunge: 0, flash: 0, col: "#a78bfa" },
      { id: "bard", sprite: "jrpgBard", name: "Pip", role: "Bard", hp: 340, maxHp: 340, mp: 110, maxMp: 110, x: 0.86, y: 0.61, lunge: 0, flash: 0, col: "#34d399" },
    ],
    activeHeroIdx: 0,
    aegisTurns: 0,
    autoTimer: 1.35,
    vfx: [],
    dmgNumbers: [],
    embers: [],
    init() {
      this.turn = 1;
      this.phase = 1;
      this.dragon = { hp: 2400, maxHp: 2400, flash: 0, recoil: 0, breathAnim: 0, intentCount: 3 };
      this.party[0].hp = 420;
      this.party[1].hp = 310;
      this.party[2].hp = 340;
      this.activeHeroIdx = 0;
      this.aegisTurns = 0;
      this.autoTimer = 1.35;
      this.vfx = [];
      this.dmgNumbers = [];
      this.embers = Array.from({ length: 48 }, () => ({
        x: Math.random(),
        y: Math.random(),
        r: 1.2 + Math.random() * 2.4,
        spd: 0.045 + Math.random() * 0.08,
        phase: Math.random() * 6,
      }));
    },
    spawnNumber(nx, ny, text, color) {
      this.dmgNumbers.push({ x: nx, y: ny, text, color, life: 1.25, maxLife: 1.25 });
    },
    damageDragon(dmg, label, color) {
      this.dragon.hp = Math.max(0, this.dragon.hp - dmg);
      this.dragon.flash = 1.0;
      this.dragon.recoil = 1.0;
      screenShake = Math.max(screenShake, 8);
      hitStop = 0.045;
      this.spawnNumber(0.29 + (Math.random() - 0.5) * 0.05, 0.45, `-${dmg} ${label}`, color);
      if (this.dragon.hp <= 0) {
        this.phase += 1;
        this.dragon.maxHp = 2400 + (this.phase - 1) * 600;
        this.dragon.hp = this.dragon.maxHp;
        this.spawnNumber(0.5, 0.34, `PHASE ${this.phase} AWAKENS!`, "#fde047");
        this.vfx.push({ kind: "ring", x: 0.28, y: 0.56, life: 0.95, maxLife: 0.95, color: "#fbbf24" });
        playSfx("coin", `⚔ Veyr vanquished! Ascended Phase ${this.phase}`);
      }
    },
    advanceTurn() {
      this.turn += 1;
      this.activeHeroIdx = (this.activeHeroIdx + 1) % 3;
      this.dragon.intentCount -= 1;
      if (this.dragon.intentCount <= 0) {
        this.dragon.intentCount = 3;
        this.dragon.breathAnim = 1.0;
        screenShake = 9;
        const mitigated = this.aegisTurns > 0;
        this.party.forEach((h) => {
          const dmg = mitigated ? 32 : 76;
          h.hp = Math.max(45, h.hp - dmg);
          h.flash = 1.0;
          this.spawnNumber(
            h.x,
            h.y - 0.14,
            mitigated ? `-${dmg} GUARD` : `-${dmg}`,
            mitigated ? "#38bdf8" : "#fb7185"
          );
        });
        if (this.aegisTurns > 0) this.aegisTurns -= 1;
        playSfx("hit", mitigated ? "🛡 Aegis mitigated Veyr's Dragonbreath!" : "🔥 Veyr unleashed Obsidian Breath!");
      }
    },
    actSlash() {
      const h = this.party[0];
      h.lunge = 1.0;
      this.vfx.push({ kind: "slash", x: 0.33, y: 0.55, life: 0.52, maxLife: 0.52, color: "#38bdf8" });
      const dmg = 340 + Math.floor(Math.random() * 140);
      this.damageDragon(dmg, dmg > 430 ? "CRIT!" : "SLASH", "#7dd3fc");
      playSfx("hit", `⚔ Rowan: Azure Slash (-${dmg})`);
      this.advanceTurn();
    },
    actStarfire() {
      const h = this.party[1];
      h.lunge = 1.0;
      for (let i = 0; i < 5; i++) {
        this.vfx.push({
          kind: "meteor",
          sx: 0.52 + i * 0.055,
          sy: 0.14,
          tx: 0.2 + i * 0.045,
          ty: 0.52 + (i % 2) * 0.08,
          life: 0.58,
          maxLife: 0.58,
          color: i % 2 === 0 ? "#c084fc" : "#fbbf24",
        });
      }
      const dmg = 490 + Math.floor(Math.random() * 170);
      this.damageDragon(dmg, "STARFIRE!", "#e879f9");
      playSfx("jump", `✦ Lyra: Starfire Barrage (-${dmg})`);
      this.advanceTurn();
    },
    actHymn() {
      const h = this.party[2];
      h.lunge = 1.0;
      this.party.forEach((p) => {
        const heal = 95 + Math.floor(Math.random() * 45);
        p.hp = Math.min(p.maxHp, p.hp + heal);
        this.spawnNumber(p.x, p.y - 0.14, `+${heal} ♪`, "#34d399");
        this.vfx.push({ kind: "pillar", x: p.x, y: p.y, life: 0.72, maxLife: 0.72, color: "#34d399" });
      });
      playSfx("coin", "♪ Pip: Bardic Harp Hymn (+Party HP)");
      this.advanceTurn();
    },
    actAegis() {
      this.aegisTurns = 2;
      this.party.forEach((p) => {
        this.vfx.push({ kind: "ring", x: p.x, y: p.y - 0.04, life: 0.7, maxLife: 0.7, color: "#38bdf8" });
        this.spawnNumber(p.x, p.y - 0.14, "AEGIS!", "#bae6fd");
      });
      playSfx("click", "🛡 Party Aegis Barrier active (2 turns)");
      this.advanceTurn();
    },
    update(dt) {
      if (this.dragon.flash > 0) this.dragon.flash = Math.max(0, this.dragon.flash - dt * 4.8);
      if (this.dragon.recoil > 0) this.dragon.recoil = Math.max(0, this.dragon.recoil - dt * 4.5);
      if (this.dragon.breathAnim > 0) this.dragon.breathAnim = Math.max(0, this.dragon.breathAnim - dt * 1.4);

      for (const h of this.party) {
        if (h.lunge > 0) h.lunge = Math.max(0, h.lunge - dt * 3.4);
        if (h.flash > 0) h.flash = Math.max(0, h.flash - dt * 4.0);
      }
      for (const e of this.embers) {
        e.y = (e.y - e.spd * dt + 1) % 1;
        e.x = (e.x + Math.sin(worldTime * 2 + e.phase) * dt * 0.015 + 1) % 1;
      }
      for (let i = this.vfx.length - 1; i >= 0; i--) {
        this.vfx[i].life -= dt;
        if (this.vfx[i].life <= 0) this.vfx.splice(i, 1);
      }
      for (let i = this.dmgNumbers.length - 1; i >= 0; i--) {
        this.dmgNumbers[i].life -= dt;
        if (this.dmgNumbers[i].life <= 0) this.dmgNumbers.splice(i, 1);
      }

      if (started && autoPlay) {
        this.autoTimer -= dt;
        if (this.autoTimer <= 0) {
          this.autoTimer = 1.85;
          const lowest = Math.min(...this.party.map((p) => p.hp / p.maxHp));
          if (lowest < 0.62) this.actHymn();
          else if (this.dragon.intentCount === 1 && this.aegisTurns === 0) this.actAegis();
          else if (this.activeHeroIdx === 0) this.actSlash();
          else if (this.activeHeroIdx === 1) this.actStarfire();
          else this.actHymn();
        }
      }

      const hpPct = Math.max(0, Math.round((this.dragon.hp / this.dragon.maxHp) * 100));
      setHudText("stat1", el.hudStat1Val, `${hpPct}%`);
      setHudText("stat2", el.hudStat2Val, `Turn ${this.turn}`);
    },
    onClick(nx) {
      if (nx < 0.5) this.actSlash();
      else if (nx < 0.74) this.actStarfire();
      else this.actHymn();
    },
    draw(ctx, vw, vh, bands) {
      const L = computeCoverLayout(art.jrpgBg, vw, vh);

      // 1. Breathtaking HD-2D Gothic Citadel Throne Hall Background
      if (art.jrpgBg) {
        ctx.drawImage(art.jrpgBg, L.ox, L.oy, L.dw, L.dh);
      } else {
        ctx.fillStyle = "#160a1c";
        ctx.fillRect(0, 0, vw, vh);
      }

      // Audio-reactive warm rose-window & brazier bloom
      ctx.save();
      ctx.globalCompositeOperation = "screen";
      const rx = L.x(0.5);
      const ry = L.y(0.22);
      const rg = ctx.createRadialGradient(rx, ry, 8, rx, ry, L.dw * (0.22 + bands.bass * 0.06));
      rg.addColorStop(0, `rgba(251, 146, 60, ${0.22 + bands.bass * 0.16})`);
      rg.addColorStop(1, "rgba(251, 146, 60, 0)");
      ctx.fillStyle = rg;
      ctx.beginPath();
      ctx.arc(rx, ry, L.dw * (0.22 + bands.bass * 0.06), 0, Math.PI * 2);
      ctx.fill();
      ctx.restore();

      // 2. Towering 16-Bit Ancient Obsidian Runedragon Boss ("VEYR")
      const dx = vw * 0.27 - this.dragon.recoil * 18;
      const dy = vh * 0.75;
      const dragH = Math.min(vw * 0.34, vh * 0.48);
      const breathScaleY = 1 + Math.sin(worldTime * 2.6) * 0.024;
      const breathScaleX = 1 - Math.sin(worldTime * 2.6) * 0.015;

      // Ground contact shadow
      ctx.fillStyle = "rgba(0, 0, 0, 0.55)";
      ctx.beginPath();
      ctx.ellipse(dx, dy - 4, dragH * 0.44, dragH * 0.09, 0, 0, Math.PI * 2);
      ctx.fill();

      // Magma rune pulse aura behind dragon
      ctx.save();
      ctx.globalCompositeOperation = "screen";
      const dg = ctx.createRadialGradient(dx + 12, dy - dragH * 0.48, 8, dx + 12, dy - dragH * 0.48, dragH * 0.62);
      dg.addColorStop(0, `rgba(249, 115, 22, ${0.25 + bands.bass * 0.22})`);
      dg.addColorStop(1, "rgba(249, 115, 22, 0)");
      ctx.fillStyle = dg;
      ctx.beginPath();
      ctx.arc(dx + 12, dy - dragH * 0.48, dragH * 0.62, 0, Math.PI * 2);
      ctx.fill();
      ctx.restore();

      drawSprite(ctx, "jrpgDragon", dx, dy, dragH, {
        anchorX: 0.5,
        anchorY: 0.96,
        scaleX: breathScaleX,
        scaleY: breathScaleY,
        flash: this.dragon.flash,
      });

      // Dramatic Fiery Dragonbreath Cone erupting from Veyr's jaws
      if (this.dragon.breathAnim > 0) {
        const t = 1 - this.dragon.breathAnim;
        const mouthX = dx + dragH * 0.3;
        const mouthY = dy - dragH * 0.54;
        const reachX = lerp(mouthX, vw * 0.92, Math.min(1, t * 1.4));
        const grad = ctx.createLinearGradient(mouthX, mouthY, reachX, vh * 0.62);
        grad.addColorStop(0, "rgba(254, 249, 195, 0.95)");
        grad.addColorStop(0.35, "rgba(251, 146, 60, 0.85)");
        grad.addColorStop(0.8, "rgba(220, 38, 38, 0.55)");
        grad.addColorStop(1, "rgba(220, 38, 38, 0)");
        ctx.save();
        ctx.globalCompositeOperation = "screen";
        ctx.globalAlpha = clamp(this.dragon.breathAnim, 0, 1);
        ctx.fillStyle = grad;
        ctx.beginPath();
        ctx.moveTo(mouthX, mouthY);
        ctx.lineTo(reachX, vh * 0.46);
        ctx.lineTo(reachX, vh * 0.78);
        ctx.closePath();
        ctx.fill();
        ctx.restore();
      }

      // Ornate Dark-Fantasy Boss HP Bar above Wingtips
      const bw = 212;
      const bx = dx - bw / 2 + 8;
      const by = dy - dragH - 12;
      ctx.fillStyle = "rgba(10, 8, 18, 0.88)";
      ctx.strokeStyle = "rgba(251, 146, 60, 0.65)";
      ctx.lineWidth = 1.6;
      ctx.beginPath();
      ctx.roundRect(bx - 7, by - 22, bw + 14, 38, 7);
      ctx.fill();
      ctx.stroke();
      ctx.fillStyle = "#fed7aa";
      ctx.font = "800 10.5px ui-monospace, monospace";
      ctx.textAlign = "left";
      ctx.fillText(`VEYR · PHASE ${this.phase}`, bx, by - 7);
      ctx.fillStyle = "#fca5a5";
      ctx.textAlign = "right";
      ctx.fillText(`🔥 Breath ${this.dragon.intentCount}t`, bx + bw, by - 7);
      ctx.fillStyle = "#1f1224";
      ctx.fillRect(bx, by, bw, 9);
      ctx.fillStyle = "#ef4444";
      ctx.fillRect(bx, by, bw * clamp(this.dragon.hp / this.dragon.maxHp, 0, 1), 9);

      // 3. Real 16-Bit 3-Hero Party (Rowan, Lyra, Pip) in Staggered JRPG Formation
      const heroH = Math.min(vw * 0.125, vh * 0.19);
      this.party.forEach((h, idx) => {
        const hx = vw * h.x - h.lunge * 58;
        const hy = vh * h.y + Math.sin(worldTime * 3.8 + idx * 1.4) * 2;
        const isActive = idx === this.activeHeroIdx;

        // Ground shadow
        ctx.fillStyle = "rgba(0, 0, 0, 0.5)";
        ctx.beginPath();
        ctx.ellipse(hx, hy - 2, heroH * 0.28, heroH * 0.09, 0, 0, Math.PI * 2);
        ctx.fill();

        // Active Turn Golden Cursor
        if (isActive) {
          const arrowY = hy - heroH - 10 + Math.sin(worldTime * 7) * 4;
          ctx.fillStyle = "#fde047";
          ctx.strokeStyle = "#78350f";
          ctx.lineWidth = 1.5;
          ctx.beginPath();
          ctx.moveTo(hx - 7, arrowY - 9);
          ctx.lineTo(hx + 7, arrowY - 9);
          ctx.lineTo(hx, arrowY);
          ctx.closePath();
          ctx.fill();
          ctx.stroke();
        }

        drawSprite(ctx, h.sprite, hx, hy, heroH, {
          anchorX: 0.5,
          anchorY: 0.94,
          flash: h.flash,
        });

        // Translucent Hexagonal Aegis Barrier Dome
        if (this.aegisTurns > 0) {
          ctx.save();
          ctx.strokeStyle = "rgba(56, 189, 248, 0.82)";
          ctx.fillStyle = "rgba(56, 189, 248, 0.12)";
          ctx.lineWidth = 2;
          ctx.beginPath();
          ctx.arc(hx, hy - heroH * 0.48, heroH * 0.58, 0, Math.PI * 2);
          ctx.fill();
          ctx.stroke();
          ctx.restore();
        }
      });

      // 4. Spell / Slash / Healing Pillar VFX
      for (const v of this.vfx) {
        const t = 1 - v.life / v.maxLife;
        ctx.save();
        ctx.globalCompositeOperation = "screen";
        ctx.globalAlpha = clamp(v.life / v.maxLife, 0, 1);
        if (v.kind === "slash") {
          ctx.strokeStyle = v.color;
          ctx.lineWidth = 12 * (1 - t) + 3;
          ctx.beginPath();
          ctx.arc(vw * v.x, vh * v.y, 56 + t * 34, -1.25, 1.15);
          ctx.stroke();
          ctx.strokeStyle = "#ffffff";
          ctx.lineWidth = 4 * (1 - t) + 1;
          ctx.beginPath();
          ctx.arc(vw * v.x, vh * v.y, 56 + t * 34, -1.1, 1.0);
          ctx.stroke();
        } else if (v.kind === "meteor") {
          const mx = lerp(vw * v.sx, vw * v.tx, t);
          const my = lerp(vh * v.sy, vh * v.ty, t);
          ctx.strokeStyle = v.color;
          ctx.lineWidth = 6;
          ctx.beginPath();
          ctx.moveTo(mx + 34, my - 38);
          ctx.lineTo(mx, my);
          ctx.stroke();
          const mg = ctx.createRadialGradient(mx, my, 2, mx, my, 22);
          mg.addColorStop(0, "#ffffff");
          mg.addColorStop(0.45, v.color);
          mg.addColorStop(1, "rgba(0,0,0,0)");
          ctx.fillStyle = mg;
          ctx.beginPath();
          ctx.arc(mx, my, 22, 0, Math.PI * 2);
          ctx.fill();
        } else if (v.kind === "pillar") {
          const px = vw * v.x;
          const py = vh * v.y;
          const pg = ctx.createLinearGradient(0, py - 140, 0, py);
          pg.addColorStop(0, "rgba(52, 211, 153, 0)");
          pg.addColorStop(0.5, "rgba(52, 211, 153, 0.55)");
          pg.addColorStop(1, "rgba(254, 240, 138, 0.7)");
          ctx.fillStyle = pg;
          ctx.fillRect(px - 24, py - 140, 48, 140);
        } else if (v.kind === "ring") {
          ctx.strokeStyle = v.color;
          ctx.lineWidth = 3.5;
          ctx.beginPath();
          ctx.arc(vw * v.x, vh * v.y, 20 + t * 75, 0, Math.PI * 2);
          ctx.stroke();
        }
        ctx.restore();
      }

      // 5. Crisp Stroked Floating Damage / Heal Numbers
      for (const d of this.dmgNumbers) {
        const t = 1 - d.life / d.maxLife;
        const tx = vw * d.x;
        const ty = vh * d.y - t * 36;
        const pop = t < 0.15 ? 1 + (0.15 - t) * 2.2 : 1;
        ctx.save();
        ctx.translate(tx, ty);
        ctx.scale(pop, pop);
        ctx.globalAlpha = clamp(d.life / d.maxLife, 0, 1);
        ctx.font = "900 16px ui-monospace, monospace";
        ctx.textAlign = "center";
        ctx.strokeStyle = "rgba(8, 10, 18, 0.95)";
        ctx.lineWidth = 4.5;
        ctx.strokeText(d.text, 0, 0);
        ctx.fillStyle = d.color;
        ctx.fillText(d.text, 0, 0);
        ctx.restore();
      }

      // 6. Rising Golden Citadel Embers
      for (const e of this.embers) {
        ctx.fillStyle = `rgba(251, 146, 60, ${0.42 + 0.4 * Math.sin(worldTime * 5 + e.phase)})`;
        ctx.beginPath();
        ctx.arc(e.x * vw, e.y * vh, e.r, 0, Math.PI * 2);
        ctx.fill();
      }

      // 7. Ornate Bottom-Right JRPG Party Status Window
      const cardW = Math.min(vw * 0.44, 396);
      const cardH = 68;
      const cardX = vw - cardW - 14;
      const cardY = vh - cardH - 12;
      ctx.fillStyle = "rgba(10, 8, 18, 0.9)";
      ctx.strokeStyle = "rgba(251, 146, 60, 0.55)";
      ctx.lineWidth = 1.6;
      ctx.beginPath();
      ctx.roundRect(cardX, cardY, cardW, cardH, 9);
      ctx.fill();
      ctx.stroke();

      const colW = cardW / 3;
      this.party.forEach((h, idx) => {
        const cx = cardX + idx * colW + 10;
        const active = idx === this.activeHeroIdx;
        ctx.fillStyle = active ? "#fde047" : "#f8fafc";
        ctx.font = "800 11px ui-monospace, monospace";
        ctx.textAlign = "left";
        ctx.fillText(`${active ? "▸" : ""}${h.name}`, cx, cardY + 18);
        ctx.fillStyle = "#94a3b8";
        ctx.font = "600 9.5px ui-monospace, monospace";
        ctx.fillText(`${h.hp}/${h.maxHp}`, cx, cardY + 32);
        const bw2 = colW - 20;
        ctx.fillStyle = "#1e293b";
        ctx.fillRect(cx, cardY + 38, bw2, 6);
        ctx.fillStyle = h.col;
        ctx.fillRect(cx, cardY + 38, bw2 * clamp(h.hp / h.maxHp, 0, 1), 6);
        ctx.fillStyle = "#cbd5e1";
        ctx.font = "600 9px ui-monospace, monospace";
        ctx.fillText(h.role.toUpperCase(), cx, cardY + 57);
      });
    },
  };

  // =========================================================================
  // INSPECTOR, HEADER, DOCK & AUDIO SWITCHING
  // =========================================================================
  function renderInspectorHighlights() {
    let lines = [];
    if (activeGame === "town") {
      lines = [
        { cls: "ctx", text: "// Base BGM (Harbor Morning) stays byte-identical:" },
        { cls: "ctx", text: "project harbor_morning { score = [0q, 16q]; rate = 48000Hz; }" },
        { cls: "ctx", text: "tempo clock { points = [(0q, 120bpm, step)]; }" },
        { cls: "ctx", text: "place p_harm  { pattern = &harmony; track = &t_piano; }" },
        { cls: "ctx", text: "place p_lead  { pattern = &melody;  track = &t_lead;  }" },
        { cls: "ctx", text: "place p_drums { pattern = &groove;  track = &t_drums; }" },
        { cls: "ctx", text: "" },
        { cls: "add", text: "+ // Additive Winter Festival Layer (0ms beat drift)" },
        { cls: "add", text: "+ instrument winter_celesta { ... }" },
        { cls: "add", text: "+ instrument sleigh_shaker  { seed = 41; highpass = 6000Hz; }" },
        { cls: "add", text: "+ node celesta { instrument = &winter_celesta; voices = 8; }" },
        { cls: "add", text: "+ node sleigh  { instrument = &sleigh_shaker;  voices = 6; }" },
        { cls: "add", text: "+ connect c_ce { from = &celesta:out; to = &mix:in; }" },
        { cls: "add", text: "+ connect c_sl { from = &sleigh:out;  to = &mix:in; }" },
        { cls: "add", text: "+ pattern holiday_sparkle { length = 16q;" },
        { cls: "add", text: "+   note c1 { at = 0q; dur = 1/2q; pitch = A5; }" },
        { cls: "add", text: "+   note c3 { at = 2q; dur = 1/2q; pitch = D6; }" },
        { cls: "add", text: "+   note c9 { at = 8q; dur = 1/2q; pitch = D6; }" },
        { cls: "add", text: "+   note c13 { at = 12q; dur = 1/2q; pitch = E6; }" },
        { cls: "add", text: "+ }" },
        { cls: "add", text: "+ place p_celesta { pattern = &holiday_sparkle; }" },
        { cls: "add", text: "+ place p_sleigh  { pattern = &sleigh_pulse; count = 8; }" },
      ];
    } else if (activeGame === "lofi") {
      lines = [
        { cls: "ctx", text: "// Midnight Rain Lo-Fi — 90 BPM swung café rhythm" },
        { cls: "add", text: "groove lazy { grid = 1/2q; ratio = 2/3; } // triplet swing" },
        { cls: "ctx", text: "import studio   { builtin = \"std/studio/1.2.0\"; }" },
        { cls: "ctx", text: "import acoustic { builtin = \"std/acoustic/1.0.0\"; }" },
        { cls: "ctx", text: "" },
        { cls: "add", text: "node keys   { instrument = &studio.electric_piano; }" },
        { cls: "add", text: "node guitar { instrument = &acoustic.nylon_guitar; }" },
        { cls: "add", text: "node rain   { instrument = &rain_texture; } // filtered rain" },
        { cls: "ctx", text: "" },
        { cls: "ctx", text: "// Fmaj9 -> Em7 -> Dm9 -> Cmaj9 pushed comping" },
        { cls: "add", text: "chord f1 { at = 0q;   pitches = [A3, C4, E4, G4]; }" },
        { cls: "add", text: "chord e1 { at = 4q;   pitches = [G3, B3, D4, E4]; }" },
        { cls: "add", text: "chord d1 { at = 8q;   pitches = [F3, A3, C4, E4]; }" },
        { cls: "add", text: "chord c1 { at = 12q;  pitches = [E3, G3, B3, D4]; }" },
        { cls: "ctx", text: "" },
        { cls: "add", text: "// Tape warmth high-shelf EQ + glue compression" },
        { cls: "add", text: "node warmth { type = \"fx.eq/1\"; mode = high_shelf;" },
        { cls: "add", text: "              params = { frequency = 4800Hz; gain = -5.5dB; }; }" },
        { cls: "add", text: "place p_drums { pattern = &lofi_beat; groove = &lazy; }" },
      ];
    } else if (activeGame === "cyber") {
      lines = [
        { cls: "ctx", text: "// Hyperdrive Synthwave — 128 BPM Bullet-Hell Boss" },
        { cls: "add", text: "harmony prog {" },
        { cls: "add", text: "  chords = [(0q,\"Fm\"),(4q,\"Db\"),(8q,\"Ab\"),(12q,\"Eb\")];" },
        { cls: "add", text: "}" },
        { cls: "ctx", text: "" },
        { cls: "add", text: "// Modular synths authored directly in .maac:" },
        { cls: "add", text: "instrument kick_drum   { /* pitch-drop sine + drive */ }" },
        { cls: "add", text: "instrument saw_bass    { /* sub + detuned saws + SVF */ }" },
        { cls: "add", text: "instrument supersaw    { /* 5 stereo detuned saws + LPF */ }" },
        { cls: "add", text: "instrument synth_pluck { /* saw + octave square lead */ }" },
        { cls: "ctx", text: "" },
        { cls: "add", text: "// Kick-keyed external sidechain compressor pump:" },
        { cls: "add", text: "node pump { type = \"fx.compressor/1\";" },
        { cls: "add", text: "  config = { detector = external; sidechain_channels = 2; };" },
        { cls: "add", text: "  params = { threshold = -30dB; ratio = 8; release = 210ms; };" },
        { cls: "add", text: "}" },
        { cls: "add", text: "connect c_sc { from = &kick:out; to = &pump:sidechain; }" },
        { cls: "ctx", text: "" },
        { cls: "add", text: "place p_bass   { pattern = &bs_roll; harmony = &prog; }" },
        { cls: "add", text: "place p_chords { pattern = &ch_held; harmony = &prog; }" },
      ];
    } else {
      lines = [
        { cls: "ctx", text: "// Citadel Overture — 116 BPM Grand RPG Orchestra (Dm)" },
        { cls: "add", text: "import orchestra { builtin = \"std/orchestra/1.0.0\"; }" },
        { cls: "ctx", text: "" },
        { cls: "add", text: "// Physical-modeling orchestral strings + concert harp:" },
        { cls: "add", text: "node harp    { instrument = &orchestra.concert_harp; }" },
        { cls: "add", text: "node cellos  { instrument = &orchestra.cellos; }" },
        { cls: "add", text: "node violins { instrument = &orchestra.violins; }" },
        { cls: "ctx", text: "" },
        { cls: "add", text: "// Cinematic French-horn brass + concert timpani:" },
        { cls: "add", text: "node brass   { instrument = &epic_brass; }" },
        { cls: "add", text: "node timpani { instrument = &timpani_drum; }" },
        { cls: "ctx", text: "" },
        { cls: "add", text: "// Concert hall reverb + mastering limiter:" },
        { cls: "add", text: "node hall { type = \"fx.reverb/1\"; predelay = 28ms;" },
        { cls: "add", text: "            params = { mix = 0.24; decay = 2.4s; }; }" },
        { cls: "ctx", text: "// Dm -> Bb -> C -> A7 heroic ostinato + timpani cadence" },
      ];
    }

    el.diffView.innerHTML = "";
    lines.forEach((l) => {
      const span = document.createElement("span");
      const dimmed = activeGame === "town" && l.cls === "add" && !isWinter;
      span.className = `diff-line ${l.cls}${dimmed ? " muted" : ""}`;
      span.textContent = l.text;
      el.diffView.appendChild(span);
    });
  }

  function updateGameChromeUI() {
    const key = currentVisualKey();
    const m = GAME_META[key];
    el.seasonPill.textContent = m.pill;
    el.seasonPill.className = `pill ${m.pillClass}`;
    el.hudBgm.textContent = m.label;

    document.querySelectorAll(".biome-btn").forEach((btn) => {
      btn.classList.toggle("active", btn.dataset.biome === activeGame);
    });

    const isTown = activeGame === "town";
    el.seasonToggleBtn.classList.toggle("hidden", !isTown);
    el.panelSeasonBtn.classList.toggle("hidden", !isTown);

    [el.actBtn1, el.actBtn2, el.actBtn3, el.actBtn4].forEach((b) => {
      b.className = "";
    });

    if (activeGame === "town") {
      el.hudStat1Lbl.textContent = "Lanterns";
      el.hudStat2Lbl.textContent = "Barrels";
      el.actBtn1.textContent = "🔔 Ring Bell (Space)";
      el.actBtn2.textContent = "💥 Open Barrel (E)";
      el.actBtn3.textContent = "✦ Drop Lanterns (C)";
      el.actBtn4.classList.add("hidden");
      el.keyHint.innerHTML =
        "<kbd>1</kbd>–<kbd>4</kbd> Games · <kbd>W</kbd><kbd>A</kbd><kbd>S</kbd><kbd>D</kbd> Walk · <kbd>Space</kbd> Bell · <kbd>E</kbd> Barrel · <kbd>F</kbd> Winter · <kbd>P</kbd> Auto";
      el.seasonToggleBtn.textContent = isWinter ? "☀ Morning Base (F)" : "❄ Winter Diff (F)";
      el.panelSeasonBtn.textContent = isWinter ? "☀ Switch to Morning Base" : "❄ Toggle Winter Diff";
      el.diffTabBtn.textContent = "Seasonal Diff (+25 lines)";
      el.diffStatusPill.textContent = isWinter
        ? "Winter Diff ACTIVE (0ms beat drift)"
        : "Base BGM active · Holiday layer muted";
      el.diffStatusPill.className = `pill ${isWinter ? "winter" : ""}`;
    } else if (activeGame === "lofi") {
      el.hudStat1Lbl.textContent = "Combo";
      el.hudStat2Lbl.textContent = "Accuracy";
      el.actBtn1.textContent = "♪ Lane D";
      el.actBtn1.className = "accent-rose";
      el.actBtn2.textContent = "♪ Lane F";
      el.actBtn2.className = "accent-amber";
      el.actBtn3.textContent = "♪ Lane J";
      el.actBtn3.className = "accent-violet";
      el.actBtn4.textContent = "♪ Lane K";
      el.actBtn4.className = "emerald";
      el.keyHint.innerHTML =
        "<kbd>1</kbd>–<kbd>4</kbd> Games · <kbd>D</kbd> <kbd>F</kbd> <kbd>J</kbd> <kbd>K</kbd> Catch Lo-Fi Beats (or click lanes) · <kbd>P</kbd> Auto-Chill";
      el.diffTabBtn.textContent = "Lo-Fi Score Highlights";
      el.diffStatusPill.textContent = "90 BPM · 2/3 swing · Rhodes + Nylon + Rain";
      el.diffStatusPill.className = "pill lofi";
    } else if (activeGame === "cyber") {
      el.hudStat1Lbl.textContent = "Score";
      el.hudStat2Lbl.textContent = "Boss HP";
      el.actBtn1.textContent = "⚡ Laser Volley (Space)";
      el.actBtn1.className = "accent-cyan";
      el.actBtn2.textContent = "💨 Phase Dash (E)";
      el.actBtn3.textContent = "✦ EMP Bomb (C)";
      el.actBtn3.className = "accent-rose";
      el.actBtn4.classList.add("hidden");
      el.keyHint.innerHTML =
        "<kbd>1</kbd>–<kbd>4</kbd> Games · <kbd>W</kbd><kbd>A</kbd><kbd>S</kbd><kbd>D</kbd> Fly · <kbd>Space</kbd> Fire · <kbd>E</kbd> Dash · <kbd>C</kbd> EMP · <kbd>P</kbd> Auto";
      el.diffTabBtn.textContent = "Synthwave Highlights";
      el.diffStatusPill.textContent = "128 BPM · 5-voice Supersaw + Kick Sidechain";
      el.diffStatusPill.className = "pill cyber";
    } else {
      el.hudStat1Lbl.textContent = "Dragon HP";
      el.hudStat2Lbl.textContent = "Battle";
      el.actBtn1.textContent = "⚔ Slash (Q)";
      el.actBtn1.className = "accent-cyan";
      el.actBtn2.textContent = "✦ Starfire (W)";
      el.actBtn2.className = "accent-violet";
      el.actBtn3.textContent = "♪ Bard Hymn (E)";
      el.actBtn3.className = "emerald";
      el.actBtn4.textContent = "🛡 Aegis (R)";
      el.actBtn4.className = "accent-amber";
      el.keyHint.innerHTML =
        "<kbd>1</kbd>–<kbd>4</kbd> Games · <kbd>Q</kbd> Slash · <kbd>W</kbd> Starfire · <kbd>E</kbd> Hymn · <kbd>R</kbd> Aegis · <kbd>P</kbd> Auto-Battle";
      el.diffTabBtn.textContent = "Orchestra Highlights";
      el.diffStatusPill.textContent = "116 BPM · Strings + Concert Harp + Brass + Timpani";
      el.diffStatusPill.className = "pill orch";
    }

    el.liveBgmEditor.value = sources[key];
    renderInspectorHighlights();
    updateAudioModeUI();
    refreshDemoPluginNodes();
  }

  async function ensureWasmBuffer(key) {
    if (wasmBuffers[key]) return wasmBuffers[key];
    const res = await workerCall("render", {
      source: sources[key],
      loopWrap: true,
      analyze: false,
    });
    wasmBuffers[key] = buildAudioBuffer(
      res.pcm,
      res.meta.sample_rate_hz,
      res.meta.channels
    );
    return wasmBuffers[key];
  }

  function stopDemoExternalStreams() {
    if (!extPlugins) return;
    if (extPlugins.midiStreaming) {
      extPlugins.stopMidiStream();
      if (el.demoMidiStreamBtn) el.demoMidiStreamBtn.textContent = "▶ Stream Active Game MIDI";
    }
    if (extPlugins.wamPlaying) {
      extPlugins.stopWam2Stream();
      if (el.demoWamPlayBtn) el.demoWamPlayBtn.textContent = "▶ Drive WAM2";
    }
  }

  async function setAudioMode(nextMode) {
    if (!audioReady || gameSwitching) return;
    if (nextMode === "studio" && !studioBuffers[currentVisualKey()]) {
      pushFeed("Studio Plugin tracks unavailable — staying in WASM synth mode");
      return;
    }
    const prevMode = audioMode;
    const opGen = ++bgmOpGen;
    audioMode = nextMode;
    updateAudioModeUI();

    if (audioMode === "wasm") {
      gameSwitching = true;
      el.audioEngineBtn.disabled = true;
      if (el.demoEngineSwitchBtn2) el.demoEngineSwitchBtn2.disabled = true;
      try {
        if (activeGame === "town") {
          if (!wasmBuffers.town || !wasmBuffers.winter) {
            pushFeed("Compiling Town + Winter in built-in WASM synth…", true);
            await ensureWasmBuffer("town");
            if (opGen !== bgmOpGen) return;
            await ensureWasmBuffer("winter");
            if (opGen !== bgmOpGen) return;
          }
          startTownDualBgm();
        } else {
          if (!wasmBuffers[activeGame]) {
            pushFeed(`Compiling ${GAME_META[activeGame].label} in WASM synth…`, true);
            await ensureWasmBuffer(activeGame);
            if (opGen !== bgmOpGen) return;
          }
          startSingleGameBgm(activeGame);
        }
        pushFeed("⚡ Audio: Built-in WASM Synth (Live Edit)", true);
      } catch (err) {
        if (opGen === bgmOpGen) {
          audioMode = prevMode;
          updateAudioModeUI();
          pushFeed(`WASM compile error: ${err.message || err}`);
        }
      } finally {
        gameSwitching = false;
        el.audioEngineBtn.disabled = false;
        if (el.demoEngineSwitchBtn2) el.demoEngineSwitchBtn2.disabled = false;
      }
      return;
    }

    // Studio Plugins or SF2 mode (already decoded in memory!)
    if (activeGame === "town") startTownDualBgm();
    else startSingleGameBgm(activeGame);
    if (audioMode === "studio") {
      pushFeed(`🎛 Studio Plugins: ${STUDIO_ENGINE_LABELS[currentVisualKey()]}`, true);
    }
  }

  async function toggleAudioEngine() {
    if (audioMode === "studio") {
      await setAudioMode("wasm");
    } else {
      await setAudioMode("studio");
    }
  }

  function toggleSeason(viaBell = false) {
    if (activeGame !== "town") {
      switchGame("town", true);
      return;
    }
    isWinter = !isWinter;
    if (audioCtx) {
      const t = audioCtx.currentTime;
      const baseNode = activeNodes.find((n) => n.key === "town");
      const winNode = activeNodes.find((n) => n.key === "winter");
      if (baseNode && winNode) {
        baseNode.gain.gain.cancelScheduledValues(t);
        winNode.gain.gain.cancelScheduledValues(t);
        baseNode.gain.gain.setValueAtTime(baseNode.gain.gain.value, t);
        winNode.gain.gain.setValueAtTime(winNode.gain.gain.value, t);
        baseNode.gain.gain.linearRampToValueAtTime(isWinter ? 0.0001 : 0.92, t + 0.35);
        winNode.gain.gain.linearRampToValueAtTime(isWinter ? 0.92 : 0.0001, t + 0.35);
        const activeDur = isWinter ? winNode.loopDuration : baseNode.loopDuration;
        if (activeDur) bgmLoopDuration = activeDur;
      }
    }
    if (audioReady) {
      playSfx(
        "click",
        isWinter
          ? "❄ Crossfade -> Winter Diff (+25 lines, 0ms drift)"
          : "☀ Crossfade -> Harbor Morning Base BGM"
      );
    }
    if (!viaBell) {
      town.bell.ringAnim = 1.0;
      town.burst(town.bell.x, town.bell.y - 0.03, isWinter ? "#c4b5fd" : "#fde68a", 24);
    }
    updateGameChromeUI();
  }

  async function switchGame(targetGame, forceWinter = null) {
    if (!audioReady || gameSwitching) return;
    if (targetGame === activeGame && (forceWinter === null || forceWinter === isWinter)) return;

    const prevGame = activeGame;
    const prevWinter = isWinter;
    const opGen = ++bgmOpGen;
    stopDemoExternalStreams();

    if (forceWinter !== null) isWinter = forceWinter;
    activeGame = targetGame;
    updateGameChromeUI();

    if (targetGame === "town") {
      const needsTownWasm =
        (audioMode === "wasm" && (!wasmBuffers.town || !wasmBuffers.winter)) ||
        (audioMode === "sf2" &&
          ((sf2Buffers.town && !sf2Buffers.winter && !wasmBuffers.winter) ||
            (sf2Buffers.winter && !sf2Buffers.town && !wasmBuffers.town)));
      if (needsTownWasm) {
        gameSwitching = true;
        document.querySelectorAll(".biome-btn").forEach((b) => (b.disabled = true));
        pushFeed("Compiling Town + Winter in WASM synth…", true);
        try {
          if (!wasmBuffers.town && !(audioMode === "sf2" && sf2Buffers.town)) {
            await ensureWasmBuffer("town");
            if (opGen !== bgmOpGen) return;
          }
          if (!wasmBuffers.winter && !(audioMode === "sf2" && sf2Buffers.winter)) {
            await ensureWasmBuffer("winter");
            if (opGen !== bgmOpGen) return;
          }
        } catch (err) {
          if (opGen === bgmOpGen) {
            activeGame = prevGame;
            isWinter = prevWinter;
            updateGameChromeUI();
            pushFeed(`Compile error: ${err.message || err}`);
          }
          return;
        } finally {
          gameSwitching = false;
          document.querySelectorAll(".biome-btn").forEach((b) => (b.disabled = false));
        }
      }
      if (opGen !== bgmOpGen) return;
      startTownDualBgm();
      playSfx("click", isWinter ? "❄ Town RPG · Winter Diff" : "☀ Town RPG · Harbor Morning");
      return;
    }

    if (audioMode === "studio" && !studioBuffers[targetGame] && studioTrackPromises[targetGame]) {
      try {
        await studioTrackPromises[targetGame];
      } catch (_err) {}
    }

    if (getActiveBuffer(targetGame)) {
      startSingleGameBgm(targetGame);
      const badge =
        audioMode === "studio"
          ? `🎛 ${GAME_META[targetGame].pill} · ${STUDIO_ENGINE_LABELS[targetGame]}`
          : `⚡ ${GAME_META[targetGame].pill} (WASM)`;
      playSfx("click", badge);
      return;
    }

    gameSwitching = true;
    document.querySelectorAll(".biome-btn").forEach((b) => (b.disabled = true));
    pushFeed(`Compiling ${GAME_META[targetGame].label} in WASM…`, true);
    try {
      const t0 = performance.now();
      await ensureWasmBuffer(targetGame);
      if (opGen !== bgmOpGen) return;
      startSingleGameBgm(targetGame);
      playSfx("click", `✓ Compiled ${GAME_META[targetGame].pill} (${Math.round(performance.now() - t0)} ms)`);
    } catch (err) {
      if (opGen === bgmOpGen) {
        activeGame = prevGame;
        isWinter = prevWinter;
        updateGameChromeUI();
        pushFeed(`Compile error: ${err.message || err}`);
      }
    } finally {
      gameSwitching = false;
      document.querySelectorAll(".biome-btn").forEach((b) => (b.disabled = false));
    }
  }

  const studioTrackPromises = {};

  function loadStudioAudioTrack(key) {
    if (studioBuffers[key]) return Promise.resolve(studioBuffers[key]);
    if (studioTrackPromises[key]) return studioTrackPromises[key];
    const url = STUDIO_AUDIO_MANIFEST[key];
    const p = (async () => {
      const resp = await fetch(url);
      if (!resp.ok) throw new Error(`HTTP ${resp.status} loading ${url}`);
      const arrBuf = await resp.arrayBuffer();
      studioBuffers[key] = await audioCtx.decodeAudioData(arrBuf);
      return studioBuffers[key];
    })();
    studioTrackPromises[key] = p;
    p.catch(() => {
      delete studioTrackPromises[key];
    });
    return p;
  }

  async function loadSfxBankVariation(regions, variationIndex) {
    const bankRes = await workerCall("sfx_bank", {
      source: sources.sfx,
      regions,
      variationIndex,
      trimSilence: true,
      pitchJitterCents: 35.0,
    });
    for (const entry of bankRes.meta.clips) {
      const clip = entry.clip;
      const pcmSlice = bankRes.pcm.subarray(
        entry.pcm_offset,
        entry.pcm_offset + entry.pcm_len
      );
      if (!sfxBank[clip.id]) sfxBank[clip.id] = [];
      sfxBank[clip.id].push({
        buffer: buildAudioBuffer(pcmSlice, clip.sample_rate_hz, clip.channels),
        meta: clip,
      });
    }
  }

  async function compileGameAudioAndStart() {
    el.startGameBtn.disabled = true;
    const Ctx = window.AudioContext || window.webkitAudioContext;
    audioCtx = new Ctx();
    if (audioCtx.state === "suspended") await audioCtx.resume();
    masterGain = audioCtx.createGain();
    masterGain.gain.value = 0.9;
    analyser = audioCtx.createAnalyser();
    analyser.fftSize = 64;
    freqData = new Uint8Array(analyser.frequencyBinCount);
    masterGain.connect(analyser);
    analyser.connect(audioCtx.destination);

    try {
      const setProg = (pct, msg) => {
        el.bootProgress.style.width = `${pct}%`;
        el.bootStatus.textContent = msg;
      };

      const regions = ["click", "coin", "jump", "hit"];
      for (const reg of regions) sfxBank[reg] = [];

      setProg(22, "Loading Town RPG + Winter Diff (Studio Plugins)…");
      try {
        await Promise.all([
          loadStudioAudioTrack("town"),
          loadStudioAudioTrack("winter"),
        ]);
        audioMode = "studio";
      } catch (studioErr) {
        console.warn("Studio tracks unavailable, falling back to WASM synth:", studioErr);
        audioMode = "wasm";
        setProg(28, "Compiling Town RPG + Winter Diff in WebAssembly…");
        await ensureWasmBuffer("town");
        await ensureWasmBuffer("winter");
      }

      // Single batched pass renders variation 1 for all 4 SFX regions at once!
      setProg(64, "Compiling WASM SFX bank v1 (click · coin · jump · hit)…");
      await loadSfxBankVariation(regions, 0);

      setProg(100, "Ready! Press 1–4 for all 4 games · Press G to switch Studio Plugins ↔ WASM Synth!");
      audioReady = true;
      started = true;
      startTownDualBgm();

      [
        el.audioEngineBtn,
        el.demoEngineSwitchBtn2,
        el.demoSf2PickBtn,
        el.demoMidiConnectBtn,
        el.demoWamLoadBtn,
        el.seasonToggleBtn,
        el.panelSeasonBtn,
        el.autoPlayBtn,
        el.actBtn1,
        el.actBtn2,
        el.actBtn3,
        el.actBtn4,
        el.muteBtn,
        el.hotReloadBtn,
        el.expBaseOgg,
        el.expHolOgg,
        el.expLofiOgg,
        el.expLofiWav,
        el.expCyberOgg,
        el.expCyberWav,
        el.expOrchOgg,
        el.expOrchWav,
        el.expCoinOgg,
        el.expJumpOgg,
        ...document.querySelectorAll(".biome-btn"),
      ].forEach((b) => {
        if (b) b.disabled = false;
      });

      el.bootOverlay.classList.add("hidden");
      updateGameChromeUI();
      pushFeed(
        audioMode === "studio"
          ? "🎛 Studio Plugins (BBCSO · Dexed · DLS) + WASM SFX ready!"
          : "⚡ Live WASM BGM + SFX ready! Switch games with keys 1–4",
        true
      );

      // Background preload: remaining studio tracks + SFX variations 2 & 3 (only 2 more batched compiles!)
      if (audioMode === "studio") {
        Promise.allSettled([
          loadStudioAudioTrack("lofi"),
          loadStudioAudioTrack("cyber"),
          loadStudioAudioTrack("orch"),
        ]);
      }
      (async () => {
        try {
          await loadSfxBankVariation(regions, 1);
          await loadSfxBankVariation(regions, 2);
        } catch (bgErr) {
          console.warn("Background SFX variation preload failed:", bgErr);
        }
      })();
    } catch (err) {
      el.bootStatus.textContent = `Compile error: ${err.message || err}`;
      el.startGameBtn.disabled = false;
    }
  }

  async function hotReloadBgm() {
    if (!audioReady || gameSwitching) return;
    const key = currentVisualKey();
    const edited = el.liveBgmEditor.value;
    const opGen = ++bgmOpGen;
    el.hotReloadBtn.disabled = true;
    el.hotReloadStatus.textContent = "Recompiling in WASM…";
    try {
      const res = await workerCall("render", {
        source: edited,
        loopWrap: true,
        analyze: false,
      });
      if (opGen !== bgmOpGen) return;
      sources[key] = edited;
      wasmBuffers[key] = buildAudioBuffer(
        res.pcm,
        res.meta.sample_rate_hz,
        res.meta.channels
      );
      sf2Buffers[key] = null;
      audioMode = "wasm";
      if (key === "town" || key === "winter") {
        if (!wasmBuffers.town) {
          await ensureWasmBuffer("town");
          if (opGen !== bgmOpGen) return;
        }
        if (!wasmBuffers.winter) {
          await ensureWasmBuffer("winter");
          if (opGen !== bgmOpGen) return;
        }
        if (activeGame === "town") startTownDualBgm();
      } else if (activeGame === key) {
        startSingleGameBgm(key);
      }
      updateAudioModeUI();
      el.hotReloadStatus.textContent = `Hot-reloaded in ${res.elapsedMs} ms! (WASM mode)`;
      el.hotReloadStatus.className = "pill ok";
      pushFeed(`↻ Hot-reloaded ${GAME_META[key].label} (${res.elapsedMs} ms)`, true);
    } catch (err) {
      if (opGen === bgmOpGen) {
        el.hotReloadStatus.textContent = `${err.code || "ERR"}: ${err.message || err}`;
        el.hotReloadStatus.className = "pill";
      }
    } finally {
      el.hotReloadBtn.disabled = false;
    }
  }

  function downloadBytes(bytes, filename, mime) {
    const blob = new Blob([bytes], { type: mime });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = filename;
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }

  async function exportTrack(key, stem, fmt) {
    pushFeed(`Encoding ${stem}.${fmt} in WASM…`);
    try {
      const res =
        fmt === "ogg"
          ? await workerCall("export_ogg", { source: sources[key], loopWrap: true })
          : await workerCall("export_wav", {
              source: sources[key],
              format: "pcm16",
              loopWrap: true,
            });
      downloadBytes(
        res.bytes,
        `${stem}.${fmt}`,
        fmt === "ogg" ? "audio/ogg" : "audio/wav"
      );
      pushFeed(`↓ Exported ${stem}.${fmt} (${(res.bytes.byteLength / 1024).toFixed(0)} KB)`, true);
    } catch (err) {
      pushFeed(`Export error: ${err.message || err}`);
    }
  }

  async function exportSfx(region) {
    pushFeed(`Encoding trimmed ${region}_01.ogg…`);
    try {
      const res = await workerCall("sfx_clip", {
        source: sources.sfx,
        region,
        variationIndex: 0,
        formatCode: 1,
        trimSilence: true,
        pitchJitterCents: 0,
      });
      downloadBytes(res.bytes, `${region}_01.ogg`, "audio/ogg");
      pushFeed(`↓ Exported ${region}_01.ogg (${(res.bytes.byteLength / 1024).toFixed(1)} KB)`, true);
    } catch (err) {
      pushFeed(`SFX export error: ${err.message || err}`);
    }
  }

  // --- Main Render Loop (with crisp hit-stop impact freeze!) ---
  function drawFrame(dt) {
    if (audioReady && audioCtx) {
      const pos = getBgmLoopTime();
      setHudText("loop", el.hudLoop, `${pos.toFixed(1)}s / ${bgmLoopDuration.toFixed(1)}s`);
    }

    if (hitStop > 0) {
      hitStop = Math.max(0, hitStop - dt);
    } else {
      worldTime += dt;
      if (screenShake > 0) screenShake = Math.max(0, screenShake - dt * 26);
      if (activeGame === "town") town.update(dt);
      else if (activeGame === "lofi") lofi.update(dt);
      else if (activeGame === "cyber") cyber.update(dt);
      else jrpg.update(dt);
    }

    ensureCanvasObserver();
    if (!canvasSized) syncCanvasSize();
    const dpr = canvasDpr;
    if (!canvasCtx) canvasCtx = el.canvas.getContext("2d");
    const ctx = canvasCtx;
    ctx.save();
    ctx.scale(dpr, dpr);
    if (screenShake > 0.2) {
      ctx.translate(
        (Math.random() - 0.5) * screenShake,
        (Math.random() - 0.5) * screenShake
      );
    }

    const bands = getAudioBands();
    if (activeGame === "town") town.draw(ctx, viewW, viewH, bands);
    else if (activeGame === "lofi") lofi.draw(ctx, viewW, viewH, bands);
    else if (activeGame === "cyber") cyber.draw(ctx, viewW, viewH, bands);
    else jrpg.draw(ctx, viewW, viewH, bands);

    ctx.restore();
  }

  let lastTs = performance.now();
  function loop(ts) {
    const dt = Math.min(0.05, (ts - lastTs) / 1000);
    lastTs = ts;
    drawFrame(dt);
    requestAnimationFrame(loop);
  }

  function handleDockAction(idx) {
    if (!started) return;
    if (activeGame === "town") {
      if (idx === 1) town.ringBell();
      if (idx === 2) town.smashBarrel();
      if (idx === 3) town.dropLanterns();
    } else if (activeGame === "lofi") {
      lofi.hitLane(idx - 1, false);
    } else if (activeGame === "cyber") {
      if (idx === 1) cyber.fireVolley();
      if (idx === 2) cyber.phaseDash();
      if (idx === 3) cyber.triggerEmpBomb();
    } else {
      if (idx === 1) jrpg.actSlash();
      if (idx === 2) jrpg.actStarfire();
      if (idx === 3) jrpg.actHymn();
      if (idx === 4) jrpg.actAegis();
    }
  }

  async function refreshDemoPluginNodes() {
    if (!extPlugins || !worker) return;
    const nodes = await extPlugins.refreshNodes(el.demoSf2NodeSelect);
    if (!nodes) return;
    if (el.demoSf2NodeSelect) el.demoSf2NodeSelect.disabled = nodes.length === 0;
    if (el.demoMidiNodeSelect) {
      const prev = el.demoMidiNodeSelect.value || "__all__";
      el.demoMidiNodeSelect.innerHTML = `<option value="__all__">All tracks</option>`;
      nodes.forEach((n) => {
        const opt = document.createElement("option");
        opt.value = n;
        opt.textContent = n;
        el.demoMidiNodeSelect.appendChild(opt);
      });
      if (prev === "__all__" || nodes.includes(prev)) el.demoMidiNodeSelect.value = prev;
    }
  }

  function renderDemoMidiPortOptions(ports) {
    if (!el.demoMidiPortSelect) return;
    const prev = el.demoMidiPortSelect.value;
    el.demoMidiPortSelect.innerHTML = "";
    if (!ports || ports.length === 0) {
      el.demoMidiPortSelect.innerHTML = `<option value="">No MIDI outputs (enable IAC / loopMIDI)</option>`;
      el.demoMidiPortSelect.disabled = true;
      if (el.demoMidiStreamBtn) el.demoMidiStreamBtn.disabled = true;
      return;
    }
    ports.forEach((p) => {
      const opt = document.createElement("option");
      opt.value = p.id;
      opt.textContent = p.name;
      el.demoMidiPortSelect.appendChild(opt);
    });
    if (prev && ports.some((p) => p.id === prev)) {
      el.demoMidiPortSelect.value = prev;
    }
    el.demoMidiPortSelect.disabled = false;
    if (el.demoMidiNodeSelect) el.demoMidiNodeSelect.disabled = false;
    if (el.demoMidiStreamBtn) el.demoMidiStreamBtn.disabled = false;
  }

  function wireDemoExternalPlugins() {
    if (!window.MaacExternalPlugins) return;
    extPlugins = new window.MaacExternalPlugins({
      workerCall,
      getSource: () => sources[currentVisualKey()] || "",
      getAudioContext: () => audioCtx,
      getAudioDestination: () => masterGain || audioCtx.destination,
      getLoopWrap: () => true,
      getAnalyze: () => false,
      onSf2Rendered: (meta, pcm, info) => {
        if (info.opGen !== undefined && info.opGen !== bgmOpGen) {
          return false;
        }
        const key = info.key || currentVisualKey();
        sf2Buffers[key] = buildAudioBuffer(pcm, meta.sample_rate_hz, meta.channels);
        activeSf2Badge = `${info.presetName} (.sf2 → ${info.targetNode})`;
        if (!info.skipStart) {
          audioMode = "sf2";
          if (activeGame === "town") {
            startTownDualBgm();
          } else {
            startSingleGameBgm(key);
          }
          if (el.demoSf2ClearBtn) el.demoSf2ClearBtn.classList.remove("hidden");
          updateAudioModeUI();
          pushFeed(`🔌 Applied .sf2 ${info.presetName} → ${info.targetNode} (${info.elapsedMs} ms)`, true);
        }
        return true;
      },
      onExternalStatus: (st) => {
        if (st.kind === "midi" && !st.active && el.demoMidiStreamBtn) {
          el.demoMidiStreamBtn.textContent = "▶ Stream Active Game MIDI";
        }
        updateAudioModeUI();
      },
      onMidiPortsChanged: (ports) => {
        renderDemoMidiPortOptions(ports);
      },
      onError: (err) => pushFeed(`Plugin error: ${err.message || err}`),
    });

    if (el.demoSf2PickBtn) {
      el.demoSf2PickBtn.addEventListener("click", () => el.demoSf2FileInput.click());
    }
    if (el.demoSf2FileInput) {
      el.demoSf2FileInput.addEventListener("change", async (e) => {
        const file = e.target.files && e.target.files[0];
        e.target.value = "";
        if (!file) return;
        try {
          el.demoExtFootnote.textContent = `Parsing ${file.name} in WebAssembly…`;
          const info = await extPlugins.loadSf2File(file);
          el.demoSf2PresetSelect.innerHTML = "";
          info.presets.forEach((p, idx) => {
            const opt = document.createElement("option");
            opt.value = `${p.bank}:${p.program}`;
            opt.dataset.name = p.name;
            opt.textContent = `[B${p.bank}:P${p.program}] ${p.name}`;
            if (idx === 0) opt.selected = true;
            el.demoSf2PresetSelect.appendChild(opt);
          });
          el.demoSf2PresetSelect.disabled = false;
          el.demoSf2ApplyBtn.disabled = false;
          await refreshDemoPluginNodes();
          el.demoExtFootnote.textContent = `Loaded ${info.fileName} (${info.sizeKB} KB, ${info.presets.length} presets). Pick a preset & track node, then click "Apply .sf2 to Active Game"!`;
          pushFeed(`🔌 Loaded ${info.fileName} (${info.presets.length} presets)`, true);
        } catch (err) {
          el.demoExtFootnote.textContent = `Failed to load .sf2: ${err.message || err}`;
        }
      });
    }
    if (el.demoSf2ApplyBtn) {
      el.demoSf2ApplyBtn.addEventListener("click", async () => {
        if (!audioReady || gameSwitching || !extPlugins.sf2Bytes) return;
        const key = currentVisualKey();
        const source = sources[key] || "";
        const opGen = ++bgmOpGen;
        const val = el.demoSf2PresetSelect.value || "0:0";
        const [bank, program] = val.split(":").map((x) => Number(x) || 0);
        const opt = el.demoSf2PresetSelect.selectedOptions[0];
        const presetName = (opt && opt.dataset.name) || val;
        const targetNode = el.demoSf2NodeSelect.value || "";
        const isTownDual = key === "town" || key === "winter";
        el.demoSf2ApplyBtn.disabled = true;
        el.demoSf2ApplyBtn.textContent = "Rendering .sf2…";
        try {
          const res = await extPlugins.applySf2Override({
            bank,
            program,
            targetNode,
            presetName,
            source,
            key,
            opGen,
            skipStart: isTownDual,
          });
          if (opGen !== bgmOpGen || !res) return;

          if (isTownDual) {
            // Prepare the sibling season in the same pure-PCM engine so Morning <-> Winter
            // crossfades stay 0ms sample-locked without mixing AAC-padded .m4a with PCM.
            const otherKey = key === "town" ? "winter" : "town";
            try {
              const otherRes = await workerCall("sf2_render_override", {
                source: sources[otherKey],
                bytes: extPlugins.sf2Bytes,
                bank,
                program,
                targetNode,
                loopWrap: true,
                analyze: false,
              });
              if (opGen !== bgmOpGen) return;
              sf2Buffers[otherKey] = buildAudioBuffer(
                otherRes.pcm,
                otherRes.meta.sample_rate_hz,
                otherRes.meta.channels
              );
            } catch (_otherErr) {
              if (opGen !== bgmOpGen) return;
              sf2Buffers[otherKey] = null;
              await ensureWasmBuffer(otherKey);
              if (opGen !== bgmOpGen) return;
            }
            audioMode = "sf2";
            if (activeGame === "town") {
              startTownDualBgm();
            }
            if (el.demoSf2ClearBtn) el.demoSf2ClearBtn.classList.remove("hidden");
            updateAudioModeUI();
            pushFeed(`🔌 Applied .sf2 ${presetName} → ${targetNode || "auto"} (${res.elapsedMs} ms)`, true);
          }

          el.demoExtFootnote.textContent = `Now playing ${presetName} (.sf2) on "${targetNode || "auto"}" inside WebAssembly!`;
        } catch (err) {
          if (opGen === bgmOpGen) {
            el.demoExtFootnote.textContent = `SF2 render error: ${err.message || err}`;
          }
        } finally {
          el.demoSf2ApplyBtn.disabled = false;
          el.demoSf2ApplyBtn.textContent = "Apply .sf2 to Active Game";
        }
      });
    }
    if (el.demoSf2ClearBtn) {
      el.demoSf2ClearBtn.addEventListener("click", () => {
        bgmOpGen++;
        sf2Buffers.town = null;
        sf2Buffers.winter = null;
        sf2Buffers.lofi = null;
        sf2Buffers.cyber = null;
        sf2Buffers.orch = null;
        el.demoSf2ClearBtn.classList.add("hidden");
        activeSf2Badge = "";
        if (extPlugins) extPlugins.clearSf2Override();
        setAudioMode(studioBuffers[currentVisualKey()] ? "studio" : "wasm");
      });
    }
    if (el.demoMidiConnectBtn) {
      el.demoMidiConnectBtn.addEventListener("click", async () => {
        try {
          const ports = await extPlugins.connectWebMidi();
          renderDemoMidiPortOptions(ports);
          if (ports.length === 0) {
            el.demoExtFootnote.textContent = "No MIDI outputs found. Enable macOS IAC Driver or Windows loopMIDI to drive native DAW VST3/CLAP/AUv2 plugins live.";
            return;
          }
          await refreshDemoPluginNodes();
          el.demoExtFootnote.textContent = `Connected ${ports.length} Web MIDI port(s). Click "▶ Stream Active Game MIDI" to drive external DAW plugins live!`;
        } catch (err) {
          el.demoExtFootnote.textContent = err.message || String(err);
        }
      });
    }
    if (el.demoMidiStreamBtn) {
      el.demoMidiStreamBtn.addEventListener("click", async () => {
        if (extPlugins.midiStreaming) {
          extPlugins.stopMidiStream();
          el.demoMidiStreamBtn.textContent = "▶ Stream Active Game MIDI";
          return;
        }
        try {
          const info = await extPlugins.startMidiStream(
            el.demoMidiPortSelect.value,
            el.demoMidiNodeSelect.value || "__all__"
          );
          if (!info) return;
          el.demoMidiStreamBtn.textContent = "■ Stop MIDI Stream";
          el.demoExtFootnote.textContent = `Streaming ${info.tracks} track(s) live to "${info.portName}" (${info.loopSeconds.toFixed(2)}s loop).`;
          pushFeed(`🎹 Live MIDI → ${info.portName}`, true);
        } catch (err) {
          el.demoExtFootnote.textContent = err.message || String(err);
        }
      });
    }
    if (el.demoWamLoadBtn) {
      el.demoWamLoadBtn.addEventListener("click", async () => {
        const url = el.demoWamUrlInput.value.trim();
        if (!url) return;
        try {
          el.demoWamLoadBtn.disabled = true;
          el.demoWamLoadBtn.textContent = "Loading…";
          const info = await extPlugins.loadWam2Url(url);
          if (!info) return;
          el.demoWamPlayBtn.classList.remove("hidden");
          el.demoWamUnloadBtn.classList.remove("hidden");
          el.demoExtFootnote.textContent = `Loaded WAM2 plugin "${info.name}" in Web Audio. Click "▶ Drive WAM2" to sequence it from the active game!`;
          pushFeed(`🔌 Loaded WAM2: ${info.name}`, true);
        } catch (err) {
          el.demoExtFootnote.textContent = `WAM2 load error: ${err.message || err}`;
        } finally {
          el.demoWamLoadBtn.disabled = false;
          el.demoWamLoadBtn.textContent = "Load WAM2";
        }
      });
    }
    if (el.demoWamPlayBtn) {
      el.demoWamPlayBtn.addEventListener("click", async () => {
        if (extPlugins.wamPlaying) {
          extPlugins.stopWam2Stream();
          el.demoWamPlayBtn.textContent = "▶ Drive WAM2";
          return;
        }
        try {
          const info = await extPlugins.startWam2Stream(el.demoSf2NodeSelect.value || "");
          if (!info) return;
          el.demoWamPlayBtn.textContent = "■ Stop WAM2";
          pushFeed(`🎹 Driving WAM2 from "${info.node}"`, true);
        } catch (err) {
          el.demoExtFootnote.textContent = err.message || String(err);
        }
      });
    }
    if (el.demoWamUnloadBtn) {
      el.demoWamUnloadBtn.addEventListener("click", () => {
        extPlugins.unloadWam2();
        el.demoWamPlayBtn.classList.add("hidden");
        el.demoWamPlayBtn.textContent = "▶ Drive WAM2";
        el.demoWamUnloadBtn.classList.add("hidden");
      });
    }
  }

  function wireUi() {
    el.startGameBtn.addEventListener("click", compileGameAudioAndStart);
    el.audioEngineBtn.addEventListener("click", toggleAudioEngine);
    if (el.demoEngineSwitchBtn2) {
      el.demoEngineSwitchBtn2.addEventListener("click", toggleAudioEngine);
    }
    el.seasonToggleBtn.addEventListener("click", () => toggleSeason(false));
    el.panelSeasonBtn.addEventListener("click", () => toggleSeason(false));

    document.querySelectorAll(".biome-btn").forEach((btn) => {
      btn.addEventListener("click", () => switchGame(btn.dataset.biome));
    });

    el.autoPlayBtn.addEventListener("click", () => {
      autoPlay = !autoPlay;
      el.autoPlayBtn.textContent = `Auto-Play: ${autoPlay ? "ON" : "OFF"}`;
      if (audioReady) playSfx("click", autoPlay ? "Auto-Play ON" : "Manual Control ON");
    });

    el.cinemaBtn.addEventListener("click", () => {
      document.body.classList.toggle("cinema");
      el.cinemaBtn.textContent = document.body.classList.contains("cinema")
        ? "Show Inspector (H)"
        : "Cinema Mode (H)";
    });

    el.actBtn1.addEventListener("click", () => handleDockAction(1));
    el.actBtn2.addEventListener("click", () => handleDockAction(2));
    el.actBtn3.addEventListener("click", () => handleDockAction(3));
    el.actBtn4.addEventListener("click", () => handleDockAction(4));

    el.canvas.addEventListener("pointerdown", (e) => {
      if (!started) return;
      const rect = el.canvas.getBoundingClientRect();
      const nx = clamp((e.clientX - rect.left) / Math.max(1, rect.width), 0, 1);
      const ny = clamp((e.clientY - rect.top) / Math.max(1, rect.height), 0, 1);
      if (activeGame === "town") town.onClick(nx, ny, rect.width, rect.height);
      else if (activeGame === "lofi") lofi.onClick(nx, ny);
      else if (activeGame === "cyber") cyber.onClick(nx, ny);
      else jrpg.onClick(nx, ny);
    });

    el.muteBtn.addEventListener("click", () => {
      muted = !muted;
      if (masterGain) masterGain.gain.value = muted ? 0 : 0.9;
      el.muteBtn.textContent = muted ? "🔇 Muted" : "🔊 Audio ON";
    });

    el.hotReloadBtn.addEventListener("click", hotReloadBgm);

    el.expBaseOgg.addEventListener("click", () => exportTrack("town", "harbor_morning", "ogg"));
    el.expHolOgg.addEventListener("click", () => exportTrack("winter", "harbor_winter", "ogg"));
    el.expLofiOgg.addEventListener("click", () => exportTrack("lofi", "midnight_rain_lofi", "ogg"));
    el.expLofiWav.addEventListener("click", () => exportTrack("lofi", "midnight_rain_lofi", "wav"));
    el.expCyberOgg.addEventListener("click", () => exportTrack("cyber", "hyperdrive_synthwave", "ogg"));
    el.expCyberWav.addEventListener("click", () => exportTrack("cyber", "hyperdrive_synthwave", "wav"));
    el.expOrchOgg.addEventListener("click", () => exportTrack("orch", "citadel_overture", "ogg"));
    el.expOrchWav.addEventListener("click", () => exportTrack("orch", "citadel_overture", "wav"));
    el.expCoinOgg.addEventListener("click", () => exportSfx("coin"));
    el.expJumpOgg.addEventListener("click", () => exportSfx("jump"));

    document.querySelectorAll(".panel-tab").forEach((btn) => {
      btn.addEventListener("click", () => {
        document.querySelectorAll(".panel-tab").forEach((b) => b.classList.remove("active"));
        document.querySelectorAll(".panel-pane").forEach((p) => p.classList.remove("active"));
        btn.classList.add("active");
        const pane = document.getElementById(`pane-${btn.dataset.tab}`);
        if (pane) pane.classList.add("active");
        if (btn.dataset.tab === "edit") {
          el.liveBgmEditor.value = sources[currentVisualKey()];
        }
      });
    });

    window.addEventListener("keydown", (e) => {
      const ae = document.activeElement;
      if (ae === el.liveBgmEditor) {
        if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
          e.preventDefault();
          hotReloadBgm();
        }
        return;
      }
      if (ae && (ae.tagName === "INPUT" || ae.tagName === "TEXTAREA" || ae.tagName === "SELECT")) {
        return;
      }
      if (e.metaKey || e.ctrlKey || e.altKey) {
        return;
      }
      const k = e.key.toLowerCase();
      if (k === "1") return switchGame("town");
      if (k === "2") return switchGame("lofi");
      if (k === "3") return switchGame("cyber");
      if (k === "4") return switchGame("orch");
      if (k === "h") return el.cinemaBtn.click();
      if (k === "g") return toggleAudioEngine();
      if (k === "p") {
        autoPlay = !autoPlay;
        el.autoPlayBtn.textContent = `Auto-Play: ${autoPlay ? "ON" : "OFF"}`;
        return;
      }

      if (e.key === "ArrowUp" || k === "w") keys.up = true;
      if (e.key === "ArrowDown" || k === "s") keys.down = true;
      if (e.key === "ArrowLeft" || k === "a") keys.left = true;
      if (e.key === "ArrowRight" || k === "d") keys.right = true;
      if (e.code === "Space") keys.space = true;

      if (!started) return;

      if (activeGame === "town") {
        if (e.code === "Space") {
          e.preventDefault();
          town.ringBell();
        } else if (k === "e") town.smashBarrel();
        else if (k === "c") town.dropLanterns();
        else if (k === "f") toggleSeason(false);
      } else if (activeGame === "lofi") {
        if (k === "d") lofi.hitLane(0, false);
        else if (k === "f") lofi.hitLane(1, false);
        else if (k === "j") lofi.hitLane(2, false);
        else if (k === "k") lofi.hitLane(3, false);
      } else if (activeGame === "cyber") {
        if (e.code === "Space") {
          e.preventDefault();
          cyber.fireVolley();
        } else if (k === "e") cyber.phaseDash();
        else if (k === "c") cyber.triggerEmpBomb();
      } else if (activeGame === "orch") {
        if (k === "q") jrpg.actSlash();
        else if (k === "w") jrpg.actStarfire();
        else if (k === "e") jrpg.actHymn();
        else if (k === "r") jrpg.actAegis();
      }
    });

    window.addEventListener("keyup", (e) => {
      const k = e.key.toLowerCase();
      if (e.key === "ArrowUp" || k === "w") keys.up = false;
      if (e.key === "ArrowDown" || k === "s") keys.down = false;
      if (e.key === "ArrowLeft" || k === "a") keys.left = false;
      if (e.key === "ArrowRight" || k === "d") keys.right = false;
      if (e.code === "Space") keys.space = false;
    });

    function clearHeldKeys() {
      keys.up = false;
      keys.down = false;
      keys.left = false;
      keys.right = false;
      keys.space = false;
    }

    window.addEventListener("blur", clearHeldKeys);
    document.addEventListener("visibilitychange", () => {
      if (document.hidden) clearHeldKeys();
    });
  }

  async function boot() {
    town.init();
    lofi.init();
    cyber.init();
    jrpg.init();
    renderInspectorHighlights();
    wireUi();
    wireDemoExternalPlugins();
    window.__maacDemoState = () => ({
      started,
      audioReady,
      activeGame,
      isWinter,
      audioMode,
      bgmLoopDuration,
      loopTime: getBgmLoopTime(),
      audioElapsed: audioReady && audioCtx ? Math.max(0, audioCtx.currentTime - bgmStartCtxTime) : 0,
      lofiBeats: lofi.clockBeats,
      lofiCombo: lofi.combo,
      lofiHits: lofi.hits,
      lofiTotal: lofi.totalNotes,
    });
    requestAnimationFrame(loop);

    worker = new Worker("./worker.js");
    worker.onmessage = (event) => {
      if (event.data && event.data.progress) return;
      const { id, ok, result, error } = event.data;
      const entry = pending.get(id);
      if (!entry) return;
      pending.delete(id);
      if (ok) entry.resolve(result);
      else entry.reject(error || { message: "Worker error" });
    };
    worker.onerror = (event) => {
      const msg = (event && event.message) || "WASM worker crashed unexpectedly";
      rejectAllPending({ code: "E_WORKER", message: msg });
      pushFeed(`Worker error: ${msg}`);
    };
    worker.onmessageerror = () => {
      const msg = "Failed to deserialize message from WASM worker";
      rejectAllPending({ code: "E_WORKER", message: msg });
      pushFeed(`Worker error: ${msg}`);
    };

    try {
      const wasmUrl = new URL("./maac_web.wasm", window.location.href).href;
      const [, info] = await Promise.all([
        loadArtAssets(),
        workerCall("init", { wasmUrl }),
      ]);
      const findTpl = (id) => info.templates.find((t) => t.id === id)?.source || "";
      sources.town = findTpl("town-loop");
      sources.winter = findTpl("town-holiday");
      sources.lofi = findTpl("lofi-cafe");
      sources.cyber = findTpl("cyber-synth");
      sources.orch = findTpl("epic-orchestra");
      sources.sfx = findTpl("sfx-pack");
      el.liveBgmEditor.value = sources.town;
      await refreshDemoPluginNodes();
      el.bootProgress.style.width = "100%";
      el.bootStatus.textContent = `MaaC WASM v${info.version} + Studio Plugins (BBCSO · Dexed · DLS) ready!`;
      el.startGameBtn.disabled = false;
    } catch (err) {
      el.bootStatus.textContent = `Failed to load WASM: ${err.message || err}`;
    }
  }

  boot();
})();
