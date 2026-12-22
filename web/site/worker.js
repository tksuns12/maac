// MaaC WebAssembly Worker — runs deterministic compile, DSP render,
// single-pass `maac analyze`, OGG/WAV/MIDI encoding, MIDI import, and
// SFX region slicing completely off the main thread.

let wasm = null;
let wasmModule = null;
let wasmByteLength = 0;
let wasmUrlCached = null;
let wasmTrapped = false;
let instantiatingPromise = null;
let lastPanicMessage = null;
let cachedSf2 = null; // { token: string, bytes: Uint8Array }
let nextSf2TokenId = 1;
let activeProgressReqId = null;
let lastProgressPostMs = 0;
const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder("utf-8");

function isWasmTrap(err) {
  return (
    err instanceof WebAssembly.RuntimeError ||
    Boolean(err && err.name === "RuntimeError")
  );
}

function markWasmTrapped() {
  wasmTrapped = true;
  wasm = null;
}

function safeDealloc(ptr, len) {
  if (wasmTrapped || !wasm || !ptr) return;
  try {
    wasm.dealloc(ptr, len);
  } catch (err) {
    if (isWasmTrap(err)) {
      markWasmTrapped();
    }
  }
}

function writeBytes(bytes) {
  let ptr = 0;
  try {
    ptr = wasm.alloc(bytes.length);
  } catch (err) {
    if (isWasmTrap(err)) {
      markWasmTrapped();
    }
    throw err;
  }
  if (!ptr) throw new Error("WASM memory allocation failed");
  const mem = new Uint8Array(wasm.memory.buffer);
  mem.set(bytes, ptr);
  return ptr;
}

function readResultBytes() {
  const ptr = wasm.result_ptr();
  const len = wasm.result_len();
  const copy = new Uint8Array(wasm.memory.buffer, ptr, len).slice();
  if (typeof wasm.maac_clear_result === "function") {
    wasm.maac_clear_result();
  }
  return copy;
}

function readResultJson() {
  const ptr = wasm.result_ptr();
  const len = wasm.result_len();
  return JSON.parse(textDecoder.decode(new Uint8Array(wasm.memory.buffer, ptr, len)));
}

function readResultMetaAndPcm() {
  const ptr = wasm.result_ptr();
  const len = wasm.result_len();
  if (len < 4) {
    throw new Error("Malformed WASM PCM payload");
  }
  const view = new DataView(wasm.memory.buffer, ptr, len);
  const metaLen = view.getUint32(0, true);
  const metaStart = 4;
  const metaEnd = metaStart + metaLen;
  if (metaEnd > len) {
    throw new Error("Malformed WASM PCM metadata length");
  }
  const meta = JSON.parse(
    textDecoder.decode(new Uint8Array(wasm.memory.buffer, ptr + metaStart, metaLen))
  );
  const pcmByteOffset = ptr + metaEnd;
  const pcmByteLen = len - metaEnd;
  let pcm;
  if ((pcmByteOffset & 3) === 0 && (pcmByteLen & 3) === 0) {
    pcm = new Float32Array(wasm.memory.buffer, pcmByteOffset, pcmByteLen / 4).slice();
  } else {
    const aligned = new ArrayBuffer(pcmByteLen);
    new Uint8Array(aligned).set(new Uint8Array(wasm.memory.buffer, pcmByteOffset, pcmByteLen));
    pcm = new Float32Array(aligned);
  }
  return { meta, pcm };
}

function unpackMetaAndPcm(raw) {
  if (raw.byteLength < 4) {
    throw new Error("Malformed WASM PCM payload");
  }
  const view = new DataView(raw.buffer, raw.byteOffset, raw.byteLength);
  const metaLen = view.getUint32(0, true);
  const metaStart = 4;
  const metaEnd = metaStart + metaLen;
  const meta = JSON.parse(textDecoder.decode(raw.subarray(metaStart, metaEnd)));
  const pcmOffset = raw.byteOffset + metaEnd;
  const pcmByteLen = raw.byteLength - metaEnd;
  if ((pcmOffset & 3) === 0 && (pcmByteLen & 3) === 0) {
    return { meta, pcm: new Float32Array(raw.buffer, pcmOffset, pcmByteLen / 4) };
  }
  // Fallback copy into a 4-byte-aligned ArrayBuffer for unaligned payloads.
  const aligned = new ArrayBuffer(pcmByteLen);
  new Uint8Array(aligned).set(raw.subarray(metaEnd));
  return { meta, pcm: new Float32Array(aligned) };
}

function makeWasmImports() {
  return {
    env: {
      js_panic(ptr, len) {
        if (!wasm) return;
        try {
          const msg = textDecoder.decode(
            new Uint8Array(wasm.memory.buffer, ptr, len)
          );
          lastPanicMessage = msg;
          console.error("[maac-wasm panic]", msg);
        } catch (_e) {
          lastPanicMessage = "WASM panic";
        }
      },
      js_progress(done, total, phase, barCur, barTotal) {
        if (activeProgressReqId === null) return;
        const now = performance.now();
        const isEdge = phase !== 1 || done === 0 || (total > 0 && done >= total);
        if (!isEdge && now - lastProgressPostMs < 60) return;
        lastProgressPostMs = now;
        self.postMessage({
          id: activeProgressReqId,
          progress: true,
          done: done >>> 0,
          total: total >>> 0,
          phase: phase >>> 0,
          barCur: barCur >>> 0,
          barTotal: barTotal >>> 0,
        });
      },
    },
  };
}

async function instantiateWasm() {
  if (instantiatingPromise) {
    return instantiatingPromise;
  }
  instantiatingPromise = (async () => {
    const instance = await WebAssembly.instantiate(wasmModule, makeWasmImports());
    wasm = instance.exports;
    wasmTrapped = false;
    lastPanicMessage = null;
    if (typeof wasm.init_panic_hook === "function") {
      wasm.init_panic_hook();
    }
  })();
  try {
    await instantiatingPromise;
  } finally {
    instantiatingPromise = null;
  }
}

async function initWasm(wasmUrl) {
  const imports = makeWasmImports();
  const response = await fetch(wasmUrl);
  if (!response.ok) {
    throw new Error(`Failed to fetch ${wasmUrl} (HTTP ${response.status})`);
  }
  wasmUrlCached = wasmUrl;
  let wasmBytes = Number(response.headers.get("content-length") || 0);
  if (!Number.isFinite(wasmBytes) || wasmBytes < 0) wasmBytes = 0;

  let module;
  let instance;
  const contentType = (response.headers.get("content-type") || "").toLowerCase();
  const canStream =
    typeof WebAssembly.instantiateStreaming === "function" &&
    contentType.includes("application/wasm");
  if (canStream) {
    try {
      ({ module, instance } = await WebAssembly.instantiateStreaming(response, imports));
    } catch (_streamErr) {
      const fallbackResp = response.bodyUsed ? await fetch(wasmUrl) : response;
      const bytes = await fallbackResp.arrayBuffer();
      wasmBytes = bytes.byteLength;
      ({ module, instance } = await WebAssembly.instantiate(bytes, imports));
    }
  } else {
    const bytes = await response.arrayBuffer();
    wasmBytes = bytes.byteLength;
    ({ module, instance } = await WebAssembly.instantiate(bytes, imports));
  }

  wasmModule = module;
  wasmByteLength = wasmBytes;
  wasm = instance.exports;
  wasmTrapped = false;
  lastPanicMessage = null;
  if (typeof wasm.init_panic_hook === "function") {
    wasm.init_panic_hook();
  }

  wasm.maac_version();
  const { version } = readResultJson();
  wasm.maac_templates_json();
  const templates = readResultJson();
  return { version, templates, wasmBytes: wasmByteLength };
}

async function ensureWasmReady() {
  if (wasm && !wasmTrapped) return;
  if (wasmModule) {
    await instantiateWasm();
    return;
  }
  if (wasmUrlCached) {
    await initWasm(wasmUrlCached);
    return;
  }
  throw new Error("WASM engine is not initialized yet");
}

function callWithUtf8(str, fn) {
  const bytes = textEncoder.encode(str);
  let ptr = 0;
  try {
    ptr = writeBytes(bytes);
    return fn(ptr, bytes.length);
  } catch (err) {
    if (isWasmTrap(err)) {
      markWasmTrapped();
    }
    throw err;
  } finally {
    safeDealloc(ptr, bytes.length);
  }
}

self.onmessage = async (event) => {
  const { id, type, payload } = event.data;
  try {
    if (type === "init") {
      const info = await initWasm(payload.wasmUrl);
      self.postMessage({ id, ok: true, result: info });
      return;
    }

    await ensureWasmReady();

    if (type === "render") {
      const t0 = performance.now();
      let status = 1;
      activeProgressReqId = payload.reportProgress ? id : null;
      lastProgressPostMs = 0;
      try {
        status = callWithUtf8(payload.source, (ptr, len) =>
          wasm.maac_compile_and_render(
            ptr,
            len,
            payload.loopWrap ? 1 : 0,
            payload.analyze ? 1 : 0
          )
        );
      } finally {
        activeProgressReqId = null;
      }
      const elapsedMs = Math.round(performance.now() - t0);
      if (status !== 0) {
        self.postMessage({ id, ok: false, error: readResultJson(), elapsedMs });
        return;
      }
      const { meta, pcm } = readResultMetaAndPcm();
      self.postMessage(
        { id, ok: true, result: { meta, pcm, elapsedMs } },
        [pcm.buffer]
      );
      return;
    }

    if (type === "export_ogg") {
      const t0 = performance.now();
      const status = callWithUtf8(payload.source, (ptr, len) =>
        wasm.maac_export_ogg(ptr, len, payload.loopWrap ? 1 : 0)
      );
      const elapsedMs = Math.round(performance.now() - t0);
      if (status !== 0) {
        self.postMessage({ id, ok: false, error: readResultJson(), elapsedMs });
        return;
      }
      const bytes = readResultBytes();
      self.postMessage(
        { id, ok: true, result: { bytes, elapsedMs } },
        [bytes.buffer]
      );
      return;
    }

    if (type === "export_wav") {
      const t0 = performance.now();
      const formatCode = payload.format === "float32" ? 1 : 0;
      const status = callWithUtf8(payload.source, (ptr, len) =>
        wasm.maac_export_wav(ptr, len, formatCode, payload.loopWrap ? 1 : 0)
      );
      const elapsedMs = Math.round(performance.now() - t0);
      if (status !== 0) {
        self.postMessage({ id, ok: false, error: readResultJson(), elapsedMs });
        return;
      }
      const bytes = readResultBytes();
      self.postMessage(
        { id, ok: true, result: { bytes, elapsedMs } },
        [bytes.buffer]
      );
      return;
    }

    if (type === "export_midi") {
      const t0 = performance.now();
      const status = callWithUtf8(payload.source, (ptr, len) =>
        wasm.maac_export_midi(ptr, len)
      );
      const elapsedMs = Math.round(performance.now() - t0);
      if (status !== 0) {
        self.postMessage({ id, ok: false, error: readResultJson(), elapsedMs });
        return;
      }
      const bytes = readResultBytes();
      self.postMessage(
        { id, ok: true, result: { bytes, elapsedMs } },
        [bytes.buffer]
      );
      return;
    }

    if (type === "import_midi") {
      const midBytes = new Uint8Array(payload.bytes);
      const nameBytes = textEncoder.encode(payload.name || "imported_midi");
      let midPtr = 0;
      let namePtr = 0;
      let status = 1;
      try {
        midPtr = writeBytes(midBytes);
        namePtr = writeBytes(nameBytes);
        status = wasm.maac_import_midi(
          midPtr,
          midBytes.length,
          namePtr,
          nameBytes.length
        );
      } catch (err) {
        if (isWasmTrap(err)) {
          markWasmTrapped();
        }
        throw err;
      } finally {
        safeDealloc(namePtr, nameBytes.length);
        safeDealloc(midPtr, midBytes.length);
      }
      const result = readResultJson();
      if (status !== 0) {
        self.postMessage({ id, ok: false, error: result });
      } else {
        self.postMessage({ id, ok: true, result });
      }
      return;
    }

    if (type === "sfx_clip") {
      const t0 = performance.now();
      const srcBytes = textEncoder.encode(payload.source);
      const regBytes = textEncoder.encode(payload.region || "");
      let srcPtr = 0;
      let regPtr = 0;
      let status = 1;
      try {
        srcPtr = writeBytes(srcBytes);
        regPtr = writeBytes(regBytes);
        status = wasm.maac_render_sfx_clip(
          srcPtr,
          srcBytes.length,
          regPtr,
          regBytes.length,
          payload.variationIndex || 0,
          payload.formatCode || 0,
          payload.trimSilence ? 1 : 0,
          Number(payload.pitchJitterCents || 0)
        );
      } catch (err) {
        if (isWasmTrap(err)) {
          markWasmTrapped();
        }
        throw err;
      } finally {
        safeDealloc(regPtr, regBytes.length);
        safeDealloc(srcPtr, srcBytes.length);
      }
      const elapsedMs = Math.round(performance.now() - t0);
      if (status !== 0) {
        self.postMessage({ id, ok: false, error: readResultJson(), elapsedMs });
        return;
      }
      if ((payload.formatCode || 0) === 0) {
        const { meta, pcm } = readResultMetaAndPcm();
        self.postMessage(
          { id, ok: true, result: { meta, pcm, elapsedMs } },
          [pcm.buffer]
        );
      } else {
        const raw = readResultBytes();
        self.postMessage(
          { id, ok: true, result: { bytes: raw, elapsedMs } },
          [raw.buffer]
        );
      }
      return;
    }

    if (type === "sfx_bank") {
      const t0 = performance.now();
      const srcBytes = textEncoder.encode(payload.source);
      const regsCsv = Array.isArray(payload.regions)
        ? payload.regions.join(",")
        : String(payload.regions || "");
      const regBytes = textEncoder.encode(regsCsv);
      let srcPtr = 0;
      let regPtr = 0;
      let status = 1;
      try {
        srcPtr = writeBytes(srcBytes);
        regPtr = writeBytes(regBytes);
        status = wasm.maac_render_sfx_bank(
          srcPtr,
          srcBytes.length,
          regPtr,
          regBytes.length,
          payload.variationIndex || 0,
          payload.trimSilence ? 1 : 0,
          Number(payload.pitchJitterCents || 0)
        );
      } catch (err) {
        if (isWasmTrap(err)) {
          markWasmTrapped();
        }
        throw err;
      } finally {
        safeDealloc(regPtr, regBytes.length);
        safeDealloc(srcPtr, srcBytes.length);
      }
      const elapsedMs = Math.round(performance.now() - t0);
      if (status !== 0) {
        self.postMessage({ id, ok: false, error: readResultJson(), elapsedMs });
        return;
      }
      const { meta, pcm } = readResultMetaAndPcm();
      self.postMessage(
        { id, ok: true, result: { meta, pcm, elapsedMs } },
        [pcm.buffer]
      );
      return;
    }

    if (type === "list_instrument_nodes") {
      const status = callWithUtf8(payload.source, (ptr, len) =>
        wasm.maac_list_instrument_nodes(ptr, len)
      );
      const result = readResultJson();
      if (status !== 0) {
        self.postMessage({ id, ok: false, error: result });
      } else {
        self.postMessage({ id, ok: true, result });
      }
      return;
    }

    if (type === "sf2_load") {
      const sf2Bytes =
        payload.bytes instanceof Uint8Array
          ? payload.bytes
          : new Uint8Array(payload.bytes);
      let sf2Ptr = 0;
      let status = 1;
      try {
        sf2Ptr = writeBytes(sf2Bytes);
        status = wasm.maac_sf2_list_presets(sf2Ptr, sf2Bytes.length);
      } catch (err) {
        if (isWasmTrap(err)) {
          markWasmTrapped();
        }
        throw err;
      } finally {
        safeDealloc(sf2Ptr, sf2Bytes.length);
      }
      const result = readResultJson();
      if (status !== 0) {
        self.postMessage({ id, ok: false, error: result });
      } else {
        const token = `sf2_${nextSf2TokenId++}`;
        cachedSf2 = { token, bytes: sf2Bytes };
        self.postMessage({
          id,
          ok: true,
          result: { ...result, token, byteLength: sf2Bytes.byteLength },
        });
      }
      return;
    }

    if (type === "sf2_list_presets") {
      const sf2Bytes = payload.sf2Token
        ? cachedSf2 && cachedSf2.token === payload.sf2Token
          ? cachedSf2.bytes
          : null
        : new Uint8Array(payload.bytes);
      if (!sf2Bytes) {
        throw new Error("Cached SoundFont not found; reload the .sf2 file");
      }
      let sf2Ptr = 0;
      let status = 1;
      try {
        sf2Ptr = writeBytes(sf2Bytes);
        status = wasm.maac_sf2_list_presets(sf2Ptr, sf2Bytes.length);
      } catch (err) {
        if (isWasmTrap(err)) {
          markWasmTrapped();
        }
        throw err;
      } finally {
        safeDealloc(sf2Ptr, sf2Bytes.length);
      }
      const result = readResultJson();
      if (status !== 0) {
        self.postMessage({ id, ok: false, error: result });
      } else {
        self.postMessage({ id, ok: true, result });
      }
      return;
    }

    if (type === "sf2_render_override") {
      const t0 = performance.now();
      const srcBytes = textEncoder.encode(payload.source);
      const sf2Bytes = payload.sf2Token
        ? cachedSf2 && cachedSf2.token === payload.sf2Token
          ? cachedSf2.bytes
          : null
        : new Uint8Array(payload.bytes);
      if (!sf2Bytes) {
        throw new Error("Cached SoundFont not found; reload the .sf2 file");
      }
      const nodeBytes = textEncoder.encode(payload.targetNode || "");
      let srcPtr = 0;
      let sf2Ptr = 0;
      let nodePtr = 0;
      let status = 1;
      activeProgressReqId = payload.reportProgress ? id : null;
      lastProgressPostMs = 0;
      try {
        srcPtr = writeBytes(srcBytes);
        sf2Ptr = writeBytes(sf2Bytes);
        nodePtr = writeBytes(nodeBytes);
        status = wasm.maac_sf2_render_override(
          srcPtr,
          srcBytes.length,
          sf2Ptr,
          sf2Bytes.length,
          payload.bank || 0,
          payload.program || 0,
          nodePtr,
          nodeBytes.length,
          payload.loopWrap ? 1 : 0,
          payload.analyze ? 1 : 0
        );
      } catch (err) {
        if (isWasmTrap(err)) {
          markWasmTrapped();
        }
        throw err;
      } finally {
        activeProgressReqId = null;
        safeDealloc(nodePtr, nodeBytes.length);
        safeDealloc(sf2Ptr, sf2Bytes.length);
        safeDealloc(srcPtr, srcBytes.length);
      }
      const elapsedMs = Math.round(performance.now() - t0);
      if (status !== 0) {
        self.postMessage({ id, ok: false, error: readResultJson(), elapsedMs });
        return;
      }
      const { meta, pcm } = readResultMetaAndPcm();
      self.postMessage(
        { id, ok: true, result: { meta, pcm, elapsedMs } },
        [pcm.buffer]
      );
      return;
    }

    if (type === "export_cached_audio") {
      const t0 = performance.now();
      const status = wasm.maac_export_cached_audio(payload.formatCode || 0);
      const elapsedMs = Math.round(performance.now() - t0);
      if (status !== 0) {
        self.postMessage({ id, ok: false, error: readResultJson(), elapsedMs });
        return;
      }
      const bytes = readResultBytes();
      self.postMessage(
        { id, ok: true, result: { bytes, elapsedMs } },
        [bytes.buffer]
      );
      return;
    }

    if (type === "midi_schedule") {
      const status = callWithUtf8(payload.source, (ptr, len) =>
        wasm.maac_midi_schedule_json(ptr, len)
      );
      const result = readResultJson();
      if (status !== 0) {
        self.postMessage({ id, ok: false, error: result });
      } else {
        self.postMessage({ id, ok: true, result });
      }
      return;
    }

    throw new Error(`Unknown worker action: ${type}`);
  } catch (err) {
    if (isWasmTrap(err)) {
      markWasmTrapped();
    }
    const panicDetail = lastPanicMessage ? ` | PANIC: ${lastPanicMessage}` : "";
    lastPanicMessage = null;
    self.postMessage({
      id,
      ok: false,
      error: {
        ok: false,
        code: "E_WORKER",
        message: (err && err.message ? err.message : String(err)) + panicDetail,
      },
    });
  }
};
