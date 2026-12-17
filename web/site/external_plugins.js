// MaaC Browser External Plugin Bridge
// Supports 3 genuine client-side external-instrument paths in the browser:
//   1. Pure-Rust .sf2 SoundFont Loader (100% local WebAssembly synthesis + WAV/OGG export)
//   2. Live Web MIDI Out (streams exact .maac tracks to IAC Driver / loopMIDI -> DAW VST3/CLAP/AUv2)
//   3. WebAudio Module (WAM2) Plugin URL Loader (runs open-standard WAM2 JS/WASM plugins in AudioContext)

(() => {
  class MaacExternalPlugins {
    constructor(opts) {
      this.workerCall = opts.workerCall;
      this.getSource = opts.getSource;
      this.getAudioContext = opts.getAudioContext;
      this.getAudioDestination = opts.getAudioDestination || (() => opts.getAudioContext().destination);
      this.getLoopWrap = opts.getLoopWrap || (() => true);
      this.getAnalyze = opts.getAnalyze || (() => false);
      this.onSf2Rendered = opts.onSf2Rendered || (() => {});
      this.onExternalStatus = opts.onExternalStatus || (() => {});
      this.onError = opts.onError || ((m) => console.error("[MaacExternalPlugins]", m));

      // State: .sf2
      this.sf2Bytes = null;
      this.sf2FileName = "";
      this.sf2Presets = [];
      this.activeSf2Label = null;

      // State: Web MIDI
      this.midiAccess = null;
      this.midiOutputs = [];
      this.midiStreaming = false;
      this.midiTimer = null;
      this.midiSchedule = null;
      this.midiLoopStartPerfMs = 0;
      this.midiLastSchedSec = 0;
      this.midiTargetNode = "__all__";
      this.midiPortId = "";

      // State: WAM2
      this.wamInstance = null;
      this.wamAudioNode = null;
      this.wamUrl = "";
      this.wamPlaying = false;
      this.wamTimer = null;
      this.wamSchedule = null;
      this.wamLoopStartCtx = 0;
      this.wamLastSchedSec = 0;
      this.wamTargetNode = "";
    }

    async refreshNodes(nodeSelectEl) {
      if (!nodeSelectEl) return [];
      const src = this.getSource();
      if (!src || !src.trim()) return [];
      try {
        const res = await this.workerCall("list_instrument_nodes", { source: src });
        const nodes = (res && res.nodes) || [];
        const prev = nodeSelectEl.value;
        nodeSelectEl.innerHTML = "";
        for (const n of nodes) {
          const opt = document.createElement("option");
          opt.value = n;
          opt.textContent = n;
          nodeSelectEl.appendChild(opt);
        }
        if (prev && nodes.includes(prev)) {
          nodeSelectEl.value = prev;
        }
        return nodes;
      } catch (_err) {
        return [];
      }
    }

    async loadSf2File(file) {
      if (!file) throw new Error("No .sf2 file selected");
      const buf = await file.arrayBuffer();
      const bytes = new Uint8Array(buf);
      const res = await this.workerCall("sf2_list_presets", { bytes });
      if (!res || !res.ok || !Array.isArray(res.presets) || res.presets.length === 0) {
        throw new Error("No presets found in SoundFont (.sf2)");
      }
      this.sf2Bytes = bytes;
      this.sf2FileName = file.name;
      this.sf2Presets = res.presets;
      return { fileName: file.name, sizeKB: Math.round(bytes.byteLength / 1024), presets: res.presets };
    }

    async applySf2Override({ bank, program, targetNode, presetName }) {
      if (!this.sf2Bytes) throw new Error("Load a local .sf2 SoundFont file first");
      const source = this.getSource();
      if (!source || !source.trim()) throw new Error("No active .maac score to render");
      const res = await this.workerCall("sf2_render_override", {
        source,
        bytes: this.sf2Bytes,
        bank: Number(bank) || 0,
        program: Number(program) || 0,
        targetNode: targetNode || "",
        loopWrap: Boolean(this.getLoopWrap()),
        analyze: Boolean(this.getAnalyze()),
      });
      const label = `${this.sf2FileName} · ${presetName || `B${bank}:P${program}`} → ${targetNode || "auto"}`;
      this.activeSf2Label = label;
      this.onSf2Rendered(res.meta, res.pcm, {
        elapsedMs: res.elapsedMs,
        label,
        targetNode,
        presetName,
        fileName: this.sf2FileName,
      });
      this.onExternalStatus({ kind: "sf2", active: true, label });
      return res;
    }

    clearSf2Override() {
      this.activeSf2Label = null;
      this.onExternalStatus({ kind: "sf2", active: false, label: "" });
    }

    // -------------------------------------------------------------------------
    // 2. Live Web MIDI Out (IAC Driver / loopMIDI / Hardware -> DAW Plugins)
    // -------------------------------------------------------------------------
    async connectWebMidi() {
      if (!navigator.requestMIDIAccess) {
        throw new Error(
          "Web MIDI API is not available in this browser (use Chrome, Edge, or Firefox with Web MIDI enabled)."
        );
      }
      this.midiAccess = await navigator.requestMIDIAccess({ sysex: false });
      this.midiOutputs = Array.from(this.midiAccess.outputs.values());
      return this.midiOutputs.map((o) => ({
        id: o.id,
        name: o.name || "Unnamed MIDI Output",
        manufacturer: o.manufacturer || "",
      }));
    }

    async startMidiStream(portId, targetNode = "__all__") {
      this.stopMidiStream();
      if (!this.midiAccess) await this.connectWebMidi();
      const port = this.midiOutputs.find((o) => o.id === portId) || this.midiOutputs[0];
      if (!port) {
        throw new Error(
          "No MIDI output ports found. On macOS enable Audio MIDI Setup → IAC Driver; on Windows run loopMIDI."
        );
      }
      const source = this.getSource();
      const sched = await this.workerCall("midi_schedule", { source });
      if (!sched || !sched.ok || !sched.tracks || sched.tracks.length === 0) {
        throw new Error("No MIDI notes found in current .maac score");
      }
      this.midiPortId = port.id;
      this.midiTargetNode = targetNode;
      this.midiSchedule = sched;
      this.midiStreaming = true;
      this.midiLoopStartPerfMs = performance.now() + 40;
      this.midiLastSchedSec = -0.001;

      const loopSec = Math.max(0.25, Number(sched.loop_seconds) || 8.0);
      const selectedTracks =
        targetNode === "__all__"
          ? sched.tracks
          : sched.tracks.filter((t) => t.node === targetNode);

      const tick = () => {
        if (!this.midiStreaming) return;
        const nowMs = performance.now();
        const elapsedSec = (nowMs - this.midiLoopStartPerfMs) / 1000;
        const lookaheadSec = 0.14;
        const winStart = Math.max(this.midiLastSchedSec, elapsedSec - 0.02);
        const winEnd = elapsedSec + lookaheadSec;

        const firstCycle = Math.max(0, Math.floor(winStart / loopSec));
        const lastCycle = Math.max(0, Math.floor(winEnd / loopSec));
        for (let cyc = firstCycle; cyc <= lastCycle; cyc++) {
          const cycBase = cyc * loopSec;
          for (const tr of selectedTracks) {
            for (const ev of tr.events) {
              const absSec = cycBase + ev[0];
              if (absSec > this.midiLastSchedSec && absSec <= winEnd) {
                const ts = this.midiLoopStartPerfMs + absSec * 1000;
                try {
                  port.send([ev[1] | 0, ev[2] | 0, ev[3] | 0], Math.max(nowMs, ts));
                } catch (_e) {
                  // Ignore disconnected port during stop
                }
              }
            }
          }
        }
        this.midiLastSchedSec = Math.max(this.midiLastSchedSec, winEnd);
      };

      tick();
      this.midiTimer = setInterval(tick, 28);
      const label = `Web MIDI → ${port.name} (${targetNode === "__all__" ? "All tracks" : targetNode})`;
      this.onExternalStatus({ kind: "midi", active: true, label });
      return { portName: port.name, tracks: selectedTracks.length, loopSeconds: loopSec };
    }

    stopMidiStream() {
      if (this.midiTimer) {
        clearInterval(this.midiTimer);
        this.midiTimer = null;
      }
      if (this.midiStreaming && this.midiOutputs.length > 0) {
        const port = this.midiOutputs.find((o) => o.id === this.midiPortId);
        if (port) {
          for (let ch = 0; ch < 16; ch++) {
            try {
              port.send([0xb0 | ch, 123, 0]); // All Notes Off
            } catch (_e) {}
          }
        }
      }
      this.midiStreaming = false;
      this.onExternalStatus({ kind: "midi", active: false, label: "" });
    }

    // -------------------------------------------------------------------------
    // 3. WebAudio Module (WAM2) Open-Standard Browser Plugin URL Loader
    // -------------------------------------------------------------------------
    async loadWam2Url(url) {
      const cleanUrl = String(url || "").trim();
      if (!cleanUrl || (!cleanUrl.startsWith("https://") && !cleanUrl.startsWith("http://") && !cleanUrl.startsWith("./"))) {
        throw new Error("Enter a valid WAM2 plugin module URL (https://.../index.js)");
      }
      this.unloadWam2();
      const ctx = this.getAudioContext();
      if (ctx.state === "suspended") await ctx.resume();

      const mod = await import(/* @vite-ignore */ cleanUrl);
      const PluginClass = mod.default || mod.WebAudioModule;
      if (!PluginClass || typeof PluginClass.createInstance !== "function") {
        throw new Error("Module does not export a valid WAM2 WebAudioModule class with createInstance()");
      }

      // Create or reuse a standard WAM2 host groupId
      let hostGroupId = "maac-wam2-host";
      try {
        if (typeof globalThis.WAMExtensions === "undefined") {
          globalThis.WAMExtensions = {};
        }
      } catch (_e) {}

      const instance = await PluginClass.createInstance(hostGroupId, ctx);
      if (!instance || !instance.audioNode) {
        throw new Error("WAM2 plugin instantiated without an audioNode");
      }
      instance.audioNode.connect(this.getAudioDestination());
      this.wamInstance = instance;
      this.wamAudioNode = instance.audioNode;
      this.wamUrl = cleanUrl;
      const name =
        (instance.descriptor && instance.descriptor.name) ||
        cleanUrl.split("/").filter(Boolean).slice(-2).join("/");
      this.onExternalStatus({ kind: "wam2", active: true, label: `WAM2: ${name}` });
      return { name, descriptor: instance.descriptor || {} };
    }

    async startWam2Stream(targetNode = "") {
      this.stopWam2Stream();
      if (!this.wamAudioNode) throw new Error("Load a WAM2 plugin URL first");
      const ctx = this.getAudioContext();
      if (ctx.state === "suspended") await ctx.resume();

      const source = this.getSource();
      const sched = await this.workerCall("midi_schedule", { source });
      if (!sched || !sched.ok || !sched.tracks || sched.tracks.length === 0) {
        throw new Error("No MIDI tracks available in current .maac score");
      }
      const tr =
        (targetNode && sched.tracks.find((t) => t.node === targetNode)) ||
        sched.tracks.find((t) => !t.is_drum) ||
        sched.tracks[0];
      this.wamSchedule = sched;
      this.wamTargetNode = tr.node;
      this.wamPlaying = true;
      this.wamLoopStartCtx = ctx.currentTime + 0.05;
      this.wamLastSchedSec = -0.001;
      const loopSec = Math.max(0.25, Number(sched.loop_seconds) || 8.0);

      const dispatchWamMidi = (absCtxTime, status, d1, d2) => {
        // Normalize channel to 0 for single-instrument WAM2 synths
        const st = (status & 0xf0) | 0;
        if (typeof this.wamAudioNode.scheduleEvents === "function") {
          this.wamAudioNode.scheduleEvents({
            type: "wam-midi",
            time: Math.max(ctx.currentTime, absCtxTime),
            data: { bytes: [st, d1 | 0, d2 | 0] },
          });
        } else if (typeof this.wamAudioNode.onMidi === "function") {
          const delayMs = Math.max(0, (absCtxTime - ctx.currentTime) * 1000);
          setTimeout(() => {
            if (this.wamPlaying) this.wamAudioNode.onMidi([st, d1 | 0, d2 | 0]);
          }, delayMs);
        }
      };

      const tick = () => {
        if (!this.wamPlaying || !this.wamAudioNode) return;
        const elapsed = ctx.currentTime - this.wamLoopStartCtx;
        const winStart = Math.max(this.wamLastSchedSec, elapsed - 0.02);
        const winEnd = elapsed + 0.16;
        const firstCycle = Math.max(0, Math.floor(winStart / loopSec));
        const lastCycle = Math.max(0, Math.floor(winEnd / loopSec));
        for (let cyc = firstCycle; cyc <= lastCycle; cyc++) {
          const cycBase = cyc * loopSec;
          for (const ev of tr.events) {
            const absSec = cycBase + ev[0];
            if (absSec > this.wamLastSchedSec && absSec <= winEnd) {
              dispatchWamMidi(this.wamLoopStartCtx + absSec, ev[1], ev[2], ev[3]);
            }
          }
        }
        this.wamLastSchedSec = Math.max(this.wamLastSchedSec, winEnd);
      };

      tick();
      this.wamTimer = setInterval(tick, 30);
      return { node: tr.node, events: tr.events.length, loopSeconds: loopSec };
    }

    stopWam2Stream() {
      if (this.wamTimer) {
        clearInterval(this.wamTimer);
        this.wamTimer = null;
      }
      if (this.wamPlaying && this.wamAudioNode && typeof this.wamAudioNode.clearEvents === "function") {
        try {
          this.wamAudioNode.clearEvents();
        } catch (_e) {}
      }
      this.wamPlaying = false;
    }

    unloadWam2() {
      this.stopWam2Stream();
      if (this.wamAudioNode) {
        try {
          this.wamAudioNode.disconnect();
        } catch (_e) {}
        try {
          if (typeof this.wamAudioNode.destroy === "function") this.wamAudioNode.destroy();
        } catch (_e) {}
      }
      this.wamAudioNode = null;
      this.wamInstance = null;
      this.wamUrl = "";
      this.onExternalStatus({ kind: "wam2", active: false, label: "" });
    }
  }

  window.MaacExternalPlugins = MaacExternalPlugins;
})();
