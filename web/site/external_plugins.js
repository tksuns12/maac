// MaaC Browser External Plugin Bridge
// Supports 3 genuine client-side external-instrument paths in the browser:
//   1. Pure-Rust .sf2 SoundFont Loader (100% local WebAssembly synthesis + WAV/OGG export)
//   2. Live Web MIDI Out (streams exact .maac tracks to IAC Driver / loopMIDI -> DAW VST3/CLAP/AUv2)
//   3. WebAudio Module (WAM2) Plugin URL Loader (runs open-standard WAM2 JS/WASM plugins in AudioContext)

(() => {
  const WAKE_GAP_THRESHOLD_SEC = 0.25;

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
      this.onMidiPortsChanged = opts.onMidiPortsChanged || (() => {});
      this.onError = opts.onError || ((m) => console.error("[MaacExternalPlugins]", m));

      // State: .sf2 (cached inside worker by upload token to avoid re-cloning 30-150 MB buffers)
      this.sf2Token = null;
      this.sf2Bytes = null;
      this.sf2FileName = "";
      this.sf2Presets = [];
      this.activeSf2Label = null;
      this.nodesRefreshGen = 0;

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
      this.midiGen = 0;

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
      this.wamLoadGen = 0;
      this.wamStreamGen = 0;
      this.wamFallbackTimers = new Set();
      this.wamHostCtx = null;
      this.wamHostGroupId = null;
    }

    async refreshNodes(nodeSelectEl) {
      if (!nodeSelectEl) return [];
      const src = this.getSource();
      if (!src || !src.trim()) return [];
      const gen = ++this.nodesRefreshGen;
      try {
        const res = await this.workerCall("list_instrument_nodes", { source: src });
        if (gen !== this.nodesRefreshGen) return null;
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
        return gen === this.nodesRefreshGen ? [] : null;
      }
    }

    async loadSf2File(file) {
      if (!file) throw new Error("No .sf2 file selected");
      const buf = await file.arrayBuffer();
      const byteLength = buf.byteLength;
      const res = await this.workerCall("sf2_load", { bytes: buf }, [buf]);
      if (!res || !res.ok || !Array.isArray(res.presets) || res.presets.length === 0) {
        throw new Error("No presets found in SoundFont (.sf2)");
      }
      this.sf2Token = res.token;
      this.sf2Bytes = { token: res.token, byteLength };
      this.sf2FileName = file.name;
      this.sf2Presets = res.presets;
      return { fileName: file.name, sizeKB: Math.round(byteLength / 1024), presets: res.presets };
    }

    async applySf2Override({ bank, program, targetNode, presetName, source, loopWrap, onProgress, reportProgress, ...extra }) {
      if (!this.sf2Token) throw new Error("Load a local .sf2 SoundFont file first");
      const snapSource = source !== undefined ? source : this.getSource();
      if (!snapSource || !snapSource.trim()) throw new Error("No active .maac score to render");
      const snapLoopWrap = loopWrap !== undefined ? Boolean(loopWrap) : Boolean(this.getLoopWrap());
      const res = await this.workerCall(
        "sf2_render_override",
        {
          source: snapSource,
          sf2Token: this.sf2Token,
          bank: Number(bank) || 0,
          program: Number(program) || 0,
          targetNode: targetNode || "",
          loopWrap: snapLoopWrap,
          analyze: Boolean(this.getAnalyze()),
          reportProgress: Boolean(reportProgress || onProgress),
        },
        [],
        onProgress
      );
      const label = `${this.sf2FileName} · ${presetName || `B${bank}:P${program}`} → ${targetNode || "auto"}`;
      const accepted = this.onSf2Rendered(res.meta, res.pcm, {
        ...extra,
        elapsedMs: res.elapsedMs,
        label,
        targetNode,
        presetName,
        fileName: this.sf2FileName,
        source: snapSource,
        loopWrap: snapLoopWrap,
      });
      if (accepted === false) {
        return null;
      }
      this.activeSf2Label = label;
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
    _refreshMidiOutputs() {
      if (!this.midiAccess) return [];
      this.midiOutputs = Array.from(this.midiAccess.outputs.values());
      if (this.midiStreaming) {
        const activePort = this.midiOutputs.find((o) => o.id === this.midiPortId);
        if (!activePort || activePort.state === "disconnected") {
          this.stopMidiStream();
        }
      }
      return this.midiOutputs.map((o) => ({
        id: o.id,
        name: o.name || "Unnamed MIDI Output",
        manufacturer: o.manufacturer || "",
      }));
    }

    _sendMidiAllNotesOff(port, channels) {
      if (!port) return;
      const list = channels && channels.length > 0
        ? channels
        : [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
      for (const ch of list) {
        try {
          port.send([0xb0 | (ch & 0x0f), 123, 0]);
        } catch (_e) {}
      }
    }

    async connectWebMidi() {
      if (!navigator.requestMIDIAccess) {
        throw new Error(
          "Web MIDI API is not available in this browser (use Chrome, Edge, or Firefox with Web MIDI enabled)."
        );
      }
      this.midiAccess = await navigator.requestMIDIAccess({ sysex: false });
      this.midiAccess.onstatechange = () => {
        const ports = this._refreshMidiOutputs();
        this.onMidiPortsChanged(ports);
      };
      return this._refreshMidiOutputs();
    }

    async startMidiStream(portId, targetNode = "__all__") {
      this.stopMidiStream();
      const gen = ++this.midiGen;
      if (!this.midiAccess) await this.connectWebMidi();
      if (gen !== this.midiGen) return null;

      this._refreshMidiOutputs();
      const port = this.midiOutputs.find((o) => o.id === portId) || this.midiOutputs[0];
      if (!port) {
        throw new Error(
          "No MIDI output ports found. On macOS enable Audio MIDI Setup → IAC Driver; on Windows run loopMIDI."
        );
      }
      const source = this.getSource();
      const sched = await this.workerCall("midi_schedule", { source });
      if (gen !== this.midiGen) return null;
      if (!sched || !sched.ok || !sched.tracks || sched.tracks.length === 0) {
        throw new Error("No MIDI notes found in current .maac score");
      }

      const loopSec = Math.max(0.25, Number(sched.loop_seconds) || 8.0);
      const selectedTracks =
        targetNode === "__all__"
          ? sched.tracks
          : sched.tracks.filter((t) => t.node === targetNode);
      if (selectedTracks.length === 0) {
        throw new Error(`No MIDI events found for track "${targetNode}"`);
      }
      const activeChannels = Array.from(
        new Set(selectedTracks.map((t) => (t.channel | 0) & 0x0f))
      );

      this.midiPortId = port.id;
      this.midiTargetNode = targetNode;
      this.midiSchedule = sched;
      this.midiStreaming = true;
      this.midiLoopStartPerfMs = performance.now() + 40;
      this.midiLastSchedSec = -0.001;

      const tick = () => {
        if (!this.midiStreaming || gen !== this.midiGen) return;
        const nowMs = performance.now();
        const elapsedSec = (nowMs - this.midiLoopStartPerfMs) / 1000;
        const lookaheadSec = 0.14;

        // If the browser throttled/suspended this tab for > 0.25s, silence active
        // channels and advance the scheduler cursor instead of bursting stale notes.
        if (
          this.midiLastSchedSec >= 0 &&
          elapsedSec - this.midiLastSchedSec > WAKE_GAP_THRESHOLD_SEC
        ) {
          this._sendMidiAllNotesOff(port, activeChannels);
          this.midiLastSchedSec = elapsedSec;
        }

        const winStart = Math.max(0, this.midiLastSchedSec);
        const winEnd = elapsedSec + lookaheadSec;
        if (winEnd < 0) return;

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
      this.midiGen++;
      if (this.midiTimer) {
        clearInterval(this.midiTimer);
        this.midiTimer = null;
      }
      const wasStreaming = this.midiStreaming;
      this.midiStreaming = false;
      if (wasStreaming && this.midiOutputs.length > 0) {
        const port = this.midiOutputs.find((o) => o.id === this.midiPortId);
        this._sendMidiAllNotesOff(port);
      }
      this.onExternalStatus({ kind: "midi", active: false, label: "" });
    }

    // -------------------------------------------------------------------------
    // 3. WebAudio Module (WAM2) Open-Standard Browser Plugin URL Loader
    // -------------------------------------------------------------------------
    _clearWamFallbackTimers() {
      for (const tid of this.wamFallbackTimers) {
        clearTimeout(tid);
      }
      this.wamFallbackTimers.clear();
    }

    _sendWamAllNotesOff(node) {
      if (!node) return;
      const ctx = this.getAudioContext();
      const now = ctx ? ctx.currentTime : 0;
      if (typeof node.scheduleEvents === "function") {
        try {
          node.scheduleEvents({
            type: "wam-midi",
            time: now,
            data: { bytes: [0xb0, 123, 0] },
          });
        } catch (_e) {}
      } else if (typeof node.onMidi === "function") {
        try {
          node.onMidi([0xb0, 123, 0]);
        } catch (_e) {}
      }
    }

    async _ensureWamHost(ctx, mod) {
      if (this.wamHostCtx === ctx && this.wamHostGroupId) {
        return { hostGroupId: this.wamHostGroupId, initializedSdk: true };
      }
      const initFn =
        (mod && typeof mod.initializeWamHost === "function" && mod.initializeWamHost) ||
        (typeof globalThis.initializeWamHost === "function" && globalThis.initializeWamHost) ||
        (globalThis.WamSdk &&
          typeof globalThis.WamSdk.initializeWamHost === "function" &&
          globalThis.WamSdk.initializeWamHost) ||
        null;
      if (initFn) {
        const res = await initFn(ctx);
        const groupId = Array.isArray(res)
          ? res[0]
          : typeof res === "string"
          ? res
          : "maac-wam2-host";
        this.wamHostCtx = ctx;
        this.wamHostGroupId = groupId || "maac-wam2-host";
        return { hostGroupId: this.wamHostGroupId, initializedSdk: true };
      }
      // Graceful fallback when @webaudiomodules/sdk's initializeWamHost is not loaded:
      // ensure WAMExtensions exists and use a stable host group ID for standalone WAM2 modules.
      try {
        if (typeof globalThis.WAMExtensions === "undefined") {
          globalThis.WAMExtensions = {};
        }
      } catch (_e) {}
      this.wamHostCtx = ctx;
      this.wamHostGroupId = "maac-wam2-host";
      return { hostGroupId: this.wamHostGroupId, initializedSdk: false };
    }

    async loadWam2Url(url) {
      const cleanUrl = String(url || "").trim();
      let parsed;
      try {
        parsed = new URL(cleanUrl);
      } catch (_e) {
        throw new Error(
          "Enter a valid WAM2 plugin URL (https://.../index.js or http://localhost/... for local dev)"
        );
      }
      const isHttps = parsed.protocol === "https:";
      const isLocalHttp =
        parsed.protocol === "http:" &&
        (parsed.hostname === "localhost" || parsed.hostname === "127.0.0.1");
      if (!isHttps && !isLocalHttp) {
        throw new Error(
          "WAM2 plugin URL must use https:// (or http://localhost / http://127.0.0.1 for local dev)"
        );
      }

      this.unloadWam2();
      const loadGen = ++this.wamLoadGen;
      const ctx = this.getAudioContext();
      if (ctx.state === "suspended") await ctx.resume();
      if (loadGen !== this.wamLoadGen) return null;

      const mod = await import(/* @vite-ignore */ cleanUrl);
      if (loadGen !== this.wamLoadGen) return null;

      const PluginClass = mod.default || mod.WebAudioModule;
      if (!PluginClass || typeof PluginClass.createInstance !== "function") {
        throw new Error("Module does not export a valid WAM2 WebAudioModule class with createInstance()");
      }

      const { hostGroupId, initializedSdk } = await this._ensureWamHost(ctx, mod);
      if (loadGen !== this.wamLoadGen) return null;

      let instance;
      try {
        instance = await PluginClass.createInstance(hostGroupId, ctx);
      } catch (err) {
        if (!initializedSdk) {
          throw new Error(
            `${err && err.message ? err.message : String(err)} (this plugin may require @webaudiomodules/sdk initializeWamHost on the page)`
          );
        }
        throw err;
      }

      if (loadGen !== this.wamLoadGen) {
        try {
          if (instance && instance.audioNode) {
            if (typeof instance.audioNode.disconnect === "function") instance.audioNode.disconnect();
            if (typeof instance.audioNode.destroy === "function") instance.audioNode.destroy();
          }
        } catch (_e) {}
        return null;
      }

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
      const streamGen = ++this.wamStreamGen;
      const loadGen = this.wamLoadGen;
      const audioNode = this.wamAudioNode;
      if (!audioNode) throw new Error("Load a WAM2 plugin URL first");
      const ctx = this.getAudioContext();
      if (ctx.state === "suspended") await ctx.resume();
      if (
        streamGen !== this.wamStreamGen ||
        loadGen !== this.wamLoadGen ||
        this.wamAudioNode !== audioNode
      ) {
        return null;
      }

      const source = this.getSource();
      const sched = await this.workerCall("midi_schedule", { source });
      if (
        streamGen !== this.wamStreamGen ||
        loadGen !== this.wamLoadGen ||
        this.wamAudioNode !== audioNode
      ) {
        return null;
      }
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
        if (typeof audioNode.scheduleEvents === "function") {
          audioNode.scheduleEvents({
            type: "wam-midi",
            time: Math.max(ctx.currentTime, absCtxTime),
            data: { bytes: [st, d1 | 0, d2 | 0] },
          });
        } else if (typeof audioNode.onMidi === "function") {
          const delayMs = Math.max(0, (absCtxTime - ctx.currentTime) * 1000);
          const tid = setTimeout(() => {
            this.wamFallbackTimers.delete(tid);
            if (
              this.wamPlaying &&
              streamGen === this.wamStreamGen &&
              this.wamAudioNode === audioNode
            ) {
              try {
                audioNode.onMidi([st, d1 | 0, d2 | 0]);
              } catch (_e) {}
            }
          }, delayMs);
          this.wamFallbackTimers.add(tid);
        }
      };

      const tick = () => {
        if (
          !this.wamPlaying ||
          streamGen !== this.wamStreamGen ||
          this.wamAudioNode !== audioNode
        ) {
          return;
        }
        const elapsed = ctx.currentTime - this.wamLoopStartCtx;
        if (
          this.wamLastSchedSec >= 0 &&
          elapsed - this.wamLastSchedSec > WAKE_GAP_THRESHOLD_SEC
        ) {
          this._clearWamFallbackTimers();
          this._sendWamAllNotesOff(audioNode);
          this.wamLastSchedSec = elapsed;
        }

        const winStart = Math.max(0, this.wamLastSchedSec);
        const winEnd = elapsed + 0.16;
        if (winEnd < 0) return;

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
      this.wamStreamGen++;
      if (this.wamTimer) {
        clearInterval(this.wamTimer);
        this.wamTimer = null;
      }
      this._clearWamFallbackTimers();
      const wasPlaying = this.wamPlaying;
      this.wamPlaying = false;
      if (wasPlaying && this.wamAudioNode) {
        this._sendWamAllNotesOff(this.wamAudioNode);
        if (typeof this.wamAudioNode.clearEvents === "function") {
          try {
            this.wamAudioNode.clearEvents();
          } catch (_e) {}
        }
        this._sendWamAllNotesOff(this.wamAudioNode);
      }
    }

    unloadWam2() {
      this.wamLoadGen++;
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
