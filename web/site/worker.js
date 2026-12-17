// MaaC WebAssembly Worker — runs deterministic compile, DSP render,
// single-pass `maac analyze`, OGG/WAV/MIDI encoding, MIDI import, and
// SFX region slicing completely off the main thread.

let wasm = null;
let lastPanicMessage = null;
const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder("utf-8");

function writeBytes(bytes) {
  const ptr = wasm.alloc(bytes.length);
  if (!ptr) throw new Error("WASM memory allocation failed");
  const mem = new Uint8Array(wasm.memory.buffer);
  mem.set(bytes, ptr);
  return ptr;
}

function readResultBytes() {
  const ptr = wasm.result_ptr();
  const len = wasm.result_len();
  return new Uint8Array(wasm.memory.buffer, ptr, len).slice();
}

function readResultJson() {
  return JSON.parse(textDecoder.decode(readResultBytes()));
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
  const pcmBytes = raw.subarray(metaEnd);
  // Copy into a properly 4-byte-aligned ArrayBuffer for Float32Array transfer.
  const aligned = new ArrayBuffer(pcmBytes.byteLength);
  new Uint8Array(aligned).set(pcmBytes);
  const pcm = new Float32Array(aligned);
  return { meta, pcm };
}

async function initWasm(wasmUrl) {
  const response = await fetch(wasmUrl);
  if (!response.ok) {
    throw new Error(`Failed to fetch ${wasmUrl} (HTTP ${response.status})`);
  }
  const bytes = await response.arrayBuffer();
  const imports = {
    env: {
      js_panic(ptr, len) {
        if (!wasm) return;
        const msg = textDecoder.decode(new Uint8Array(wasm.memory.buffer, ptr, len));
        lastPanicMessage = msg;
        console.error("[maac-wasm panic]", msg);
      },
    },
  };
  const { instance } = await WebAssembly.instantiate(bytes, imports);
  wasm = instance.exports;
  if (typeof wasm.init_panic_hook === "function") {
    wasm.init_panic_hook();
  }

  wasm.maac_version();
  const { version } = readResultJson();
  wasm.maac_templates_json();
  const templates = readResultJson();
  return { version, templates, wasmBytes: bytes.byteLength };
}

function callWithUtf8(str, fn) {
  const bytes = textEncoder.encode(str);
  const ptr = writeBytes(bytes);
  try {
    return fn(ptr, bytes.length);
  } finally {
    wasm.dealloc(ptr, bytes.length);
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

    if (!wasm) {
      throw new Error("WASM engine is not initialized yet");
    }

    if (type === "render") {
      const t0 = performance.now();
      const status = callWithUtf8(payload.source, (ptr, len) =>
        wasm.maac_compile_and_render(
          ptr,
          len,
          payload.loopWrap ? 1 : 0,
          payload.analyze ? 1 : 0
        )
      );
      const elapsedMs = Math.round(performance.now() - t0);
      if (status !== 0) {
        self.postMessage({ id, ok: false, error: readResultJson(), elapsedMs });
        return;
      }
      const raw = readResultBytes();
      const { meta, pcm } = unpackMetaAndPcm(raw);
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
      const midPtr = writeBytes(midBytes);
      const namePtr = writeBytes(nameBytes);
      let status = 1;
      try {
        status = wasm.maac_import_midi(
          midPtr,
          midBytes.length,
          namePtr,
          nameBytes.length
        );
      } finally {
        wasm.dealloc(midPtr, midBytes.length);
        wasm.dealloc(namePtr, nameBytes.length);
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
      const srcPtr = writeBytes(srcBytes);
      const regPtr = writeBytes(regBytes);
      let status = 1;
      try {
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
      } finally {
        wasm.dealloc(srcPtr, srcBytes.length);
        wasm.dealloc(regPtr, regBytes.length);
      }
      const elapsedMs = Math.round(performance.now() - t0);
      if (status !== 0) {
        self.postMessage({ id, ok: false, error: readResultJson(), elapsedMs });
        return;
      }
      const raw = readResultBytes();
      if ((payload.formatCode || 0) === 0) {
        const { meta, pcm } = unpackMetaAndPcm(raw);
        self.postMessage(
          { id, ok: true, result: { meta, pcm, elapsedMs } },
          [pcm.buffer]
        );
      } else {
        self.postMessage(
          { id, ok: true, result: { bytes: raw, elapsedMs } },
          [raw.buffer]
        );
      }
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

    if (type === "sf2_list_presets") {
      const sf2Bytes = new Uint8Array(payload.bytes);
      const sf2Ptr = writeBytes(sf2Bytes);
      let status = 1;
      try {
        status = wasm.maac_sf2_list_presets(sf2Ptr, sf2Bytes.length);
      } finally {
        wasm.dealloc(sf2Ptr, sf2Bytes.length);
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
      const sf2Bytes = new Uint8Array(payload.bytes);
      const nodeBytes = textEncoder.encode(payload.targetNode || "");
      const srcPtr = writeBytes(srcBytes);
      const sf2Ptr = writeBytes(sf2Bytes);
      const nodePtr = writeBytes(nodeBytes);
      let status = 1;
      try {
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
      } finally {
        wasm.dealloc(srcPtr, srcBytes.length);
        wasm.dealloc(sf2Ptr, sf2Bytes.length);
        wasm.dealloc(nodePtr, nodeBytes.length);
      }
      const elapsedMs = Math.round(performance.now() - t0);
      if (status !== 0) {
        self.postMessage({ id, ok: false, error: readResultJson(), elapsedMs });
        return;
      }
      const raw = readResultBytes();
      const { meta, pcm } = unpackMetaAndPcm(raw);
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
