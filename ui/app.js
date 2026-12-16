(() => {
  "use strict";

  const F = window.FederFormat;
  const $ = (id) => document.getElementById(id);
  const invoke = window.__TAURI__?.core.invoke;
  const titles = { dictation: "Dictation", journal: "Journal", dictionary: "Dictionary", settings: "Settings" };
  const configurationActions = [
    "save",
    "configure-hold",
    "kde-shortcuts",
    "refresh",
    "recheck-setup",
  ];

  const pending = new Set();
  const audioRegistry = F.createAudioUrlRegistry();
  const dictionary = window.FederDictionary(call);
  const wave = window.FederWaveform($("dictation-waveform"));

  let busy = false;
  let initialized = false;
  let binding = null;
  let savedSettings = null;
  let selectedModelProfile = "large_v3_turbo_q8_0";
  let modelDownloadRunning = false;
  let inputCatalog = null;
  let journalRefresh = null;
  let journalDirty = false;
  let snapshotSeq = 0;
  let allRecordings = [];
  let journalFilter = "all";
  let journalSearch = "";
  let pendingRecoveryId = null;
  let latestSetupStatus = null;
  let setupCheckSeq = 0;
  let setupCheckTimer = null;
  let currentPlatform = null;

  let latestSnapshot = {
    phase: "Starting",
    detail: "Connecting to the desktop.",
    recording: false,
    busy: false,
    error: false,
    recording_started_at_ms: null,
  };

  let timerIntervalId = null;
  let recordingFallbackStartMs = null;

  const lastTranscript = window.FederTranscript.mount(
    $("last-transcript"),
    call,
    feedback,
    "full"
  );

  function createIcon(name, className = "icon icon-sm") {
    const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    svg.setAttribute("class", className);
    svg.setAttribute("aria-hidden", "true");
    const use = document.createElementNS("http://www.w3.org/2000/svg", "use");
    use.setAttribute("href", `icons.svg#${name}`);
    svg.append(use);
    return svg;
  }

  function decodeBase64ToBytes(base64) {
    const binary = atob(base64);
    const bytes = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i += 1) {
      bytes[i] = binary.charCodeAt(i);
    }
    return bytes;
  }

  function updateElapsedDisplay() {
    const timer = $("elapsed-timer");
    if (!timer) return;
    if (!latestSnapshot.recording) {
      timer.textContent = "00:00";
      timer.classList.remove("is-live");
      return;
    }
    const startMs = latestSnapshot.recording_started_at_ms ?? recordingFallbackStartMs;
    const elapsedMs = F.computeElapsedMs(startMs, Date.now());
    timer.textContent = F.formatElapsedTimer(elapsedMs);
    timer.classList.add("is-live");
  }

  function canAnimateLiveVisuals() {
    const dictationView = $("view-dictation");
    return !document.hidden && Boolean(dictationView && !dictationView.hidden);
  }

  function syncLiveVisuals() {
    const active = latestSnapshot.recording && canAnimateLiveVisuals();
    wave.setActive(active);
    if (active && timerIntervalId === null) {
      timerIntervalId = setInterval(updateElapsedDisplay, 250);
    } else if (!active && timerIntervalId !== null) {
      clearInterval(timerIntervalId);
      timerIntervalId = null;
    }
    updateElapsedDisplay();
  }

  function navigate() {
    let [view, section] = location.hash.slice(1).split("/");
    if (!Object.hasOwn(titles, view)) {
      view = "dictation";
      history.replaceState(null, "", "#dictation");
    }
    for (const name of Object.keys(titles)) {
      $("view-" + name).hidden = name !== view;
    }
    for (const link of document.querySelectorAll(".nav-link")) {
      if (link.hash === "#" + view) link.setAttribute("aria-current", "page");
      else link.removeAttribute("aria-current");
    }
    $("view-title").textContent = titles[view];
    document.title = `${titles[view]} · Feder`;
    document.querySelector(".view-scroll").scrollTop = 0;
    if (view === "settings" && section) {
      const targets = {
        input: $("input"),
        profile: document.querySelector(".model-card.is-selected"),
        model: $("model"),
        runtime: $("runtime"),
        shortcut: $("hold"),
      };
      if (Object.hasOwn(targets, section) && targets[section]) {
        targets[section].scrollIntoView({ block: "center" });
        targets[section].focus({ preventScroll: true });
      }
    }
    syncLiveVisuals();
  }

  function feedback(message, error = false) {
    const node = $("feedback");
    node.hidden = !message;
    node.textContent = message;
    node.classList.toggle("error-detail", error);
    node.setAttribute("role", error ? "alert" : "status");
  }

  async function call(name, args = {}) {
    if (!invoke) {
      throw new Error("Open Feder in the desktop app to use native controls.");
    }
    return invoke(name, args);
  }

  function synchronizeControls() {
    const configurationPending = configurationActions.some((id) => pending.has(id));
    const fieldsDisabled = busy || configurationPending;
    $("settings-fields").disabled = fieldsDisabled;
    dictionary.setBusy(busy);
    for (const card of document.querySelectorAll("[data-model-card]")) {
      card.disabled = fieldsDisabled;
    }
    for (const id of configurationActions) {
      if ($(id)) $(id).disabled = fieldsDisabled;
    }
    $("retry-recovery").disabled = busy || pending.has("retry-recovery");
    $("cancel").disabled = !busy || pending.has("cancel");
    $("cancel").hidden = !busy;

    const rowsById = new Map(allRecordings.map((row) => [row.id, row]));
    for (const button of document.querySelectorAll("[data-recover-btn]")) {
      const row = rowsById.get(button.dataset.recordingId);
      const state = F.getRecoverActionState(row, {
        busy: busy || pending.has("retry-recovery"),
        pendingRecordingId: pendingRecoveryId,
      });
      button.disabled = state.disabled;
      button.textContent = state.label;
      button.title = state.title;
    }
  }

  function focusSettingsError(error) {
    const message = String(error).toLowerCase();
    const field = message.includes("model")
      ? $("model")
      : message.includes("runtime") || message.includes("librar")
        ? $("runtime")
        : message.includes("shortcut") || message.includes("hold")
          ? $("hold")
          : null;
    if (!field) return;
    if ($("view-settings").hidden) {
      location.hash = "#settings";
      navigate();
    }
    field.setAttribute("aria-invalid", "true");
    field.setAttribute("aria-errormessage", "feedback");
    field.focus();
  }

  async function action(id, task, success, settingsAction = false) {
    if (pending.has(id)) return;
    pending.add(id);
    synchronizeControls();
    const button = $(id);
    const originalLabel = button ? button.textContent : "";
    if (button && id === "save") button.textContent = "Saving…";
    if (button && id === "configure-hold") {
      button.textContent =
        currentPlatform === "windows" ? "Registering shortcut…" : "Waiting for KDE…";
    }
    let failure = null;
    try {
      await task();
      if (success) feedback(success);
    } catch (error) {
      failure = error;
      feedback(String(error), true);
    } finally {
      pending.delete(id);
      if (button && (id === "save" || id === "configure-hold")) {
        button.textContent = originalLabel;
      }
      synchronizeControls();
      if (failure && settingsAction) focusSettingsError(failure);
    }
  }

  function updatePrompt() {
    const prompt = $("hold-instruction");
    if (latestSnapshot.recording) {
      prompt.textContent = "Release to transcribe";
    } else if (latestSnapshot.busy) {
      prompt.textContent = "Processing dictation";
    } else if (binding) {
      const key = document.createElement("kbd");
      key.className = "keycap";
      key.textContent = binding;
      key.title = binding;
      prompt.replaceChildren("Hold ", key, " to dictate");
    } else {
      prompt.textContent = "Configure your Hold key";
    }
  }

  function applySnapshot(snapshot) {
    const wasBusy = busy;
    const wasRecording = Boolean(latestSnapshot.recording);
    latestSnapshot = snapshot;
    busy = Boolean(snapshot.busy);

    if (snapshot.recording && !wasRecording) {
      recordingFallbackStartMs = snapshot.recording_started_at_ms || Date.now();
    } else if (!snapshot.recording) {
      recordingFallbackStartMs = null;
    }

    $("phase").textContent = snapshot.phase;
    $("detail").textContent = snapshot.detail;
    $("detail").classList.toggle("error", Boolean(snapshot.error));

    const toneClass = snapshot.recording
      ? "recording"
      : busy
        ? "processing"
        : snapshot.error
          ? "error"
          : "ready";
    $("status-light").className = `status-light ${toneClass}`;

    const hero = $("dictation-hero");
    hero.classList.toggle("is-recording", Boolean(snapshot.recording));
    hero.classList.toggle("is-processing", Boolean(busy && !snapshot.recording));
    hero.classList.toggle("is-error", Boolean(snapshot.error && !busy));

    syncLiveVisuals();

    synchronizeControls();
    updatePrompt();
    updateLatestRecoveryCallout();

    if (wasBusy && !busy && initialized) {
      refreshJournal().catch((error) => feedback(String(error), true));
      scheduleSetupCheck(0);
    }
  }

  function updateRecognitionSummary() {
    const profileId = savedSettings?.model_profile || selectedModelProfile;
    const meta = F.getModelProfileMeta(profileId);
    $("recognition-summary").textContent = `${meta.shortLabel} · Auto language`;
    $("recognition-summary").title = meta.label;
  }

  function updateInputSummary() {
    if (!savedSettings || !inputCatalog) return;
    const name = savedSettings.input_name || inputCatalog.default_name;
    const device = inputCatalog.devices.find((input) => input.node_name === name);
    const label = savedSettings.input_name
      ? device?.description || `${name} (unavailable)`
      : `System default${device ? " · " + device.description : " (unavailable)"}`;
    $("input-summary").textContent = label;
    $("input-summary").title = label;
  }

  async function refreshInputs(selected) {
    const catalog = await call("list_inputs");
    inputCatalog = catalog;
    const previous = selected ?? $("input").value;
    $("input").replaceChildren(new Option("System default", ""));
    for (const input of catalog.devices) {
      const suffix = input.node_name === catalog.default_name ? " (current default)" : "";
      $("input").append(new Option(input.description + suffix, input.node_name));
    }
    if (previous && !catalog.devices.some((input) => input.node_name === previous)) {
      $("input").append(new Option(previous + " (unavailable)", previous));
    }
    $("input").value = previous;
    updateInputSummary();
  }

  function visibleModelProfiles() {
    if (currentPlatform !== "windows") return F.MODEL_PROFILES;
    return F.MODEL_PROFILES.filter((profile) => profile.id !== "parakeet_ultra_q8_0");
  }

  function applyPlatform(platform) {
    if (!platform || platform === currentPlatform) return;
    currentPlatform = platform;
    if (platform !== "windows") return;

    const kdeShortcuts = $("kde-shortcuts");
    if (kdeShortcuts) kdeShortcuts.hidden = true;
    const runtimeField = $("runtime-field");
    if (runtimeField) runtimeField.hidden = true;
    const runtimeInput = $("runtime");
    if (runtimeInput) runtimeInput.removeAttribute("required");

    const subtitle = $("input-hold-subtitle");
    if (subtitle) subtitle.textContent = "Choose your microphone and global Hold key.";
    const inputHelp = $("input-help");
    if (inputHelp) {
      inputHelp.textContent =
        "System default resolves your active microphone at the start of each recording.";
    }
    const holdHelp = $("hold-help");
    if (holdHelp) {
      holdHelp.textContent =
        "Feder registers the global Hold shortcut. Hold only this key while dictating.";
    }
    const modelDownloadHelp = $("model-download-help");
    if (modelDownloadHelp) {
      modelDownloadHelp.textContent =
        "No model is bundled with Feder. Downloads go to the models folder in Feder's local data directory (%LOCALAPPDATA%\\Feder\\data\\models) and are verified by size (and checksum when the source provides one). For custom models, download a file from Hugging Face yourself and enter its path above.";
    }
    const autostartHelp = $("autostart-help");
    if (autostartHelp) {
      autostartHelp.textContent =
        "Adds Feder to the Windows Run key (HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run) so it starts on login without opening the main window.";
    }
    const updateHelp = $("update-help");
    if (updateHelp) {
      updateHelp.textContent = "Automatic update checks are not available on Windows yet.";
    }

    if (selectedModelProfile === "parakeet_ultra_q8_0") {
      selectModelProfile("large_v3_turbo_q8_0");
    }
    renderModelCards();
  }

  function syncModelCardSelection() {
    for (const card of document.querySelectorAll("[data-model-card]")) {
      const selected = card.dataset.modelCard === selectedModelProfile;
      card.classList.toggle("is-selected", selected);
      card.setAttribute("aria-checked", String(selected));
    }
  }

  function selectModelProfile(profileId) {
    if (currentPlatform === "windows" && profileId === "parakeet_ultra_q8_0") return;
    const modelPath = F.modelPathForProfile($("model").value, profileId);
    if (selectedModelProfile === profileId && modelPath === $("model").value) return;
    selectedModelProfile = profileId;
    const profile = F.getModelProfileMeta(profileId);
    $("model").placeholder = `/path/to/${profile.defaultFilename}`;
    $("model").value = modelPath;
    syncModelCardSelection();
    synchronizeControls();
    scheduleSetupCheck(0);
    refreshModelDownloadInfo().catch(() => {});
  }

  function setModelDownloadRunning(running) {
    modelDownloadRunning = running;
    $("download-model").disabled = running;
    $("cancel-model-download").hidden = !running;
    $("model-download-progress").hidden = !running;
    if (!running) $("model-download-progress").value = 0;
  }

  async function refreshModelDownloadInfo() {
    if (modelDownloadRunning) return;
    const info = await call("get_model_download", { profile: selectedModelProfile });
    $("model-download-status").textContent = info.downloaded
      ? `Downloaded (${F.formatBytes(info.size_bytes)})`
      : `Not downloaded (${F.formatBytes(info.size_bytes)})`;
    $("download-model").textContent = info.downloaded ? "Re-check download" : "Download selected model";
  }

  function renderModelCards() {
    const container = $("model-cards");
    const cards = [];
    const profiles = visibleModelProfiles();
    for (const profile of profiles) {
      const selected = profile.id === selectedModelProfile;
      const button = document.createElement("button");
      button.type = "button";
      button.className = `model-card${selected ? " is-selected" : ""}`;
      button.setAttribute("role", "radio");
      button.setAttribute("aria-checked", String(selected));
      button.dataset.modelCard = profile.id;

      const top = document.createElement("div");
      top.className = "model-card-top";
      const title = document.createElement("span");
      title.className = "model-card-title";
      title.textContent = profile.shortLabel;
      const badge = document.createElement("span");
      badge.className = `status-pill ${profile.recommended ? "tone-success" : "tone-muted"}`;
      badge.textContent = profile.badge;
      top.append(title, badge);

      const metrics = document.createElement("p");
      metrics.className = "model-card-metrics";
      metrics.textContent = profile.metrics;

      const desc = document.createElement("p");
      desc.className = "model-card-desc";
      desc.textContent = profile.description;

      button.append(top, metrics, desc);
      button.addEventListener("click", () => {
        if (button.disabled) return;
        selectModelProfile(profile.id);
      });
      button.addEventListener("keydown", (event) => {
        if (button.disabled) return;
        const visibleProfiles = visibleModelProfiles();
        const idx = visibleProfiles.findIndex((item) => item.id === profile.id);
        let nextIdx = -1;
        if (event.key === "ArrowRight" || event.key === "ArrowDown") {
          nextIdx = (idx + 1) % visibleProfiles.length;
        } else if (event.key === "ArrowLeft" || event.key === "ArrowUp") {
          nextIdx = (idx - 1 + visibleProfiles.length) % visibleProfiles.length;
        }
        if (nextIdx >= 0) {
          event.preventDefault();
          const nextProfile = visibleProfiles[nextIdx];
          selectModelProfile(nextProfile.id);
          const nextCard = container.querySelector(`[data-model-card="${nextProfile.id}"]`);
          if (nextCard) nextCard.focus();
        }
      });
      cards.push(button);
    }
    container.replaceChildren(...cards);
  }

  function renderSetupStatus(setupStatus) {
    latestSetupStatus = setupStatus;
    applyPlatform(setupStatus?.platform);
    const summary = F.summarizeSetupStatus(
      setupStatus,
      { model_profile: selectedModelProfile },
      binding
    );

    const stripNodes = summary.items.map((item) => {
      const link = document.createElement("a");
      link.href = "#settings/" + item.id;
      link.className = `setup-strip-item tone-${item.status}`;
      link.title = item.detail;

      const top = document.createElement("span");
      top.className = "setup-strip-head";
      const dot = document.createElement("span");
      dot.className = `setup-dot tone-${item.status}`;
      dot.setAttribute("aria-hidden", "true");
      const label = document.createElement("span");
      label.className = "setup-strip-label";
      label.textContent = item.label;
      top.append(dot, label);

      const value = document.createElement("span");
      value.className = "setup-strip-value";
      value.textContent = item.summary;

      link.append(top, value);
      return link;
    });
    $("setup-strip-items").replaceChildren(...stripNodes);

    const overallBadge = $("setup-overall-badge");
    if (setupStatus) {
      overallBadge.textContent = summary.ready ? "Ready" : "Attention needed";
      overallBadge.className = `status-pill ${summary.ready ? "tone-success" : "tone-warning"}`;
    } else {
      overallBadge.textContent = "Checking";
      overallBadge.className = "status-pill tone-muted";
    }

    const checkRows = [...summary.items, summary.recovery].map((item) => {
      const row = document.createElement("div");
      row.className = `setup-check-row tone-${item.status}`;

      const left = document.createElement("div");
      left.className = "setup-check-left";
      const dot = document.createElement("span");
      dot.className = `setup-dot tone-${item.status}`;
      dot.setAttribute("aria-hidden", "true");
      const textWrap = document.createElement("div");
      textWrap.className = "setup-check-text";
      const label = document.createElement("span");
      label.className = "setup-check-label";
      label.textContent = item.label;
      const detail = document.createElement("span");
      detail.className = "setup-check-detail";
      detail.textContent = item.detail;
      textWrap.append(label, detail);
      left.append(dot, textWrap);

      const badge = document.createElement("span");
      badge.className = `status-pill ${
        item.status === "ok"
          ? "tone-success"
          : item.status === "error"
            ? "tone-danger"
            : item.status === "warn"
              ? "tone-warning"
              : "tone-muted"
      }`;
      badge.textContent = item.summary;

      row.append(left, badge);
      return row;
    });
    $("setup-check-rows").replaceChildren(...checkRows);

    $("retry-recovery").classList.toggle(
      "is-attention",
      Boolean(setupStatus?.recovery_unpersisted)
    );
  }

  async function runSetupCheck() {
    if (!invoke) return;
    const seq = ++setupCheckSeq;
    try {
      const modelInput = $("model");
      const runtimeInput = $("runtime");
      const modelPath = modelInput ? modelInput.value.trim() : null;
      const nativeLibDir = runtimeInput ? runtimeInput.value.trim() : null;
      const status = await call("check_setup_paths", {
        modelProfile: selectedModelProfile,
        modelPath,
        nativeLibDir,
      });
      if (seq !== setupCheckSeq) return;
      binding = status.effective_binding || null;
      updatePrompt();
      renderSetupStatus(status);
      const cleanupEl = $("cleanup-test-status");
      if (cleanupEl && !cleanupEl.textContent.startsWith("OK (")) {
        call("check_cleanup_health", { cleanup: readCleanupSettingsFromForm() })
          .then((msg) => {
            if (seq === setupCheckSeq) cleanupEl.textContent = msg;
          })
          .catch((err) => {
            if (seq === setupCheckSeq) cleanupEl.textContent = `Setup needed: ${String(err)}`;
          });
      }
    } catch (error) {
      if (seq !== setupCheckSeq) return;
      const fallback = {
        platform: currentPlatform,
        model_exists: false,
        model_size_bytes: null,
        runtime_exists: false,
        desktop_ready: false,
        desktop_error: String(error),
        effective_binding: binding,
        recovery_unpersisted: false,
        ready: false,
        issue: String(error),
      };
      renderSetupStatus(fallback);
    }
  }

  function scheduleSetupCheck(delayMs = 250) {
    if (setupCheckTimer !== null) {
      clearTimeout(setupCheckTimer);
      setupCheckTimer = null;
    }
    if (delayMs <= 0) {
      runSetupCheck();
      return;
    }
    setupCheckTimer = setTimeout(() => {
      setupCheckTimer = null;
      runSetupCheck();
    }, delayMs);
  }

  function updateLatestRecoveryCallout() {
    const prompt = F.getLatestRecoveryPrompt(allRecordings, latestSnapshot);
    const box = $("dictation-recovery");
    if (!prompt) {
      box.hidden = true;
      return;
    }
    box.hidden = false;
    box.classList.toggle("is-recoverable", prompt.kind === "recoverable");
    $("dictation-recovery-title").textContent = prompt.title;
    $("dictation-recovery-message").textContent = prompt.message;
    $("dictation-recovery-action").textContent = prompt.actionLabel;
    $("dictation-recovery-action").dataset.targetFilter =
      F.needsRecovery(prompt.recording) ? "recovery" : "all";
  }

  function setJournalFilter(filter) {
    journalFilter = filter;
    for (const chip of document.querySelectorAll("[data-journal-filter]")) {
      const active = chip.dataset.journalFilter === filter;
      chip.classList.toggle("is-active", active);
      chip.setAttribute("aria-pressed", String(active));
    }
    renderFilteredJournal();
  }

  function mountAudioPlayer(slot, recordingId, preview, onClose) {
    const bytes = decodeBase64ToBytes(preview.wav_base64);
    const blob = new Blob([bytes], { type: "audio/wav" });
    const url = URL.createObjectURL(blob);
    audioRegistry.register(recordingId, url);

    const wrap = document.createElement("div");
    wrap.className = "audio-player-box";

    const top = document.createElement("div");
    top.className = "audio-player-meta";

    const info = document.createElement("div");
    info.className = "audio-player-labels";
    const summary = document.createElement("span");
    summary.className = "audio-player-duration";
    summary.textContent = `${F.formatDuration(preview.duration_ms)} · ${Math.round((preview.sample_rate || 16000) / 1000)} kHz WAV`;
    info.append(summary);

    if (preview.recovered) {
      const pill = document.createElement("span");
      pill.className = "status-pill tone-recovered";
      pill.textContent = "Recovered";
      info.append(pill);
    }
    if (preview.truncated) {
      const pill = document.createElement("span");
      pill.className = "status-pill tone-warning";
      pill.textContent = "Truncated";
      info.append(pill);
    }

    const close = document.createElement("button");
    close.type = "button";
    close.className = "quiet-button compact-button";
    close.textContent = "Close audio";

    top.append(info, close);

    const audio = document.createElement("audio");
    audio.controls = true;
    audio.preload = "metadata";
    audio.className = "audio-element";
    audio.src = url;

    close.addEventListener("click", () => {
      audio.pause();
      audio.removeAttribute("src");
      audio.load();
      audioRegistry.revoke(recordingId);
      slot.replaceChildren();
      slot.hidden = true;
      if (typeof onClose === "function") onClose();
    });

    wrap.append(top, audio);
    slot.replaceChildren(wrap);
    slot.hidden = false;
  }

  function buildDisclosureSummary(text) {
    const summary = document.createElement("summary");
    const label = document.createElement("span");
    label.textContent = text;
    summary.append(label, createIcon("icon-chevron-down", "icon icon-xs disclosure-chevron"));
    return summary;
  }

  function buildDiagnosticsDisclosure(recording) {
    const diag = recording.capture_diagnostics;
    if (
      !diag &&
      !(recording.available_frames > 0) &&
      !(recording.accepted_frames > 0)
    ) {
      return null;
    }

    const details = document.createElement("details");
    details.className = "card-disclosure";
    details.append(buildDisclosureSummary("Capture diagnostics"));

    const grid = document.createElement("dl");
    grid.className = "diag-grid";

    const addMetric = (label, value, isError = false) => {
      if (value === null || value === undefined || value === "") return;
      const item = document.createElement("div");
      item.className = "diag-item";
      const dt = document.createElement("dt");
      dt.textContent = label;
      const dd = document.createElement("dd");
      if (isError) dd.className = "diag-error";
      dd.textContent = String(value);
      item.append(dt, dd);
      grid.append(item);
    };

    const durationMs = diag?.duration_ms || recording.duration_ms;
    addMetric("Duration", F.formatDuration(durationMs, recording.available_frames));
    addMetric(
      "Frames (avail / acc / sync)",
      `${F.formatFrames(recording.available_frames)} / ${F.formatFrames(recording.accepted_frames)} / ${F.formatFrames(recording.synced_frames)}`
    );
    addMetric("Availability", recording.availability);

    if (diag) {
      if (diag.ring_capacity_frames > 0) {
        addMetric(
          "Ring high-water",
          `${F.formatFrames(diag.ring_high_water_frames)} / ${F.formatFrames(diag.ring_capacity_frames)}`
        );
      }
      addMetric(
        currentPlatform === "windows" ? "Audio callbacks" : "PipeWire callbacks",
        `${F.formatFrames(diag.callbacks)} (${F.formatFrames(diag.empty_buffers)} empty)`
      );
      if (diag.negotiated_rate || diag.negotiated_channels) {
        addMetric(
          "Negotiated stream",
          `${diag.negotiated_rate ?? "?"} Hz · ${diag.negotiated_channels ?? "?"} ch`
        );
      }
      if (diag.first_frame_ms !== null && diag.first_frame_ms !== undefined) {
        addMetric("First audio frame", F.formatLatencyMs(diag.first_frame_ms));
      }
      if (Array.isArray(diag.stream_states) && diag.stream_states.length > 0) {
        addMetric("Stream states", diag.stream_states.join(" -> "));
      }
      addMetric("Discontinuity flags", String(diag.discontinuity_flags ?? 0));
      if (diag.pipewire_error) {
        addMetric(
          currentPlatform === "windows" ? "Capture error" : "PipeWire error",
          diag.pipewire_error,
          true
        );
      }
    }

    if (recording.release_to_result_ms !== null && recording.release_to_result_ms !== undefined) {
      addMetric("Release to result", F.formatLatencyMs(recording.release_to_result_ms));
    }

    details.append(grid);
    return details;
  }

  function buildAttemptsDisclosure(attempts) {
    if (!Array.isArray(attempts) || attempts.length === 0) return null;

    const details = document.createElement("details");
    details.className = "card-disclosure";
    details.append(buildDisclosureSummary(`Attempts (${attempts.length})`));

    const list = document.createElement("div");
    list.className = "attempts-list";

    attempts.forEach((attempt, idx) => {
      const item = document.createElement("div");
      item.className = "attempt-item";

      const head = document.createElement("div");
      head.className = "attempt-head";

      const num = document.createElement("span");
      num.className = "attempt-index";
      num.textContent = `#${attempts.length - idx}`;

      const statePill = document.createElement("span");
      const stateTone =
        attempt.state === "complete"
          ? "tone-success"
          : attempt.state === "failed"
            ? "tone-danger"
            : "tone-warning";
      statePill.className = `status-pill ${stateTone}`;
      statePill.textContent = String(attempt.state || "unknown").replace(/_/g, " ");

      head.append(num, statePill);

      if (attempt.retry_from_journal) {
        const recoveryTag = document.createElement("span");
        recoveryTag.className = "status-pill tone-recovered";
        recoveryTag.textContent = "Journal recovery";
        head.append(recoveryTag);
      }

      if (attempt.model_profile) {
        const modelTag = document.createElement("span");
        modelTag.className = "meta-tag";
        modelTag.textContent = F.getModelProfileMeta(attempt.model_profile).shortLabel;
        head.append(modelTag);
      }

      const prep = F.formatLatencyMs(attempt.preparation_ms);
      const inf = F.formatLatencyMs(attempt.inference_ms);
      if (prep || inf) {
        const timing = document.createElement("span");
        timing.className = "attempt-timing";
        timing.textContent = [prep ? `Prep ${prep}` : null, inf ? `Inference ${inf}` : null]
          .filter(Boolean)
          .join(" · ");
        head.append(timing);
      }

      item.append(head);

      if (attempt.raw_text) {
        const text = document.createElement("p");
        text.className = "attempt-text";
        if (attempt.processed_text) {
          const output = document.createElement("p");
          output.className = "attempt-text";
          output.textContent = attempt.processed_text;
          item.append(output);
          text.textContent = "Original: " + attempt.raw_text;
        } else {
          text.textContent = attempt.raw_text;
        }
        item.append(text);
      } else if (attempt.error) {
        const err = document.createElement("p");
        err.className = "attempt-error";
        err.textContent = attempt.error;
        item.append(err);
      }

      list.append(item);
    });

    details.append(list);
    return details;
  }

  function buildRecordingCard(recording) {
    const recovered = F.isRecoveredRecording(recording);
    const failure = F.getFailurePresentation(recording);
    const card = document.createElement("article");
    card.className = "journal-card";
    card.dataset.recordingId = recording.id;
    card.tabIndex = -1;
    if (recovered) card.classList.add("is-recovered");
    else if (failure) card.classList.add(`is-${failure.tone}`);

    const top = document.createElement("div");
    top.className = "journal-card-top";

    const metaBlock = document.createElement("div");
    metaBlock.className = "journal-card-meta";

    const ts = F.formatTimestamp(recording.started_at);
    const time = document.createElement("time");
    if (ts.iso) time.dateTime = ts.iso;
    if (ts.title) time.title = ts.title;
    time.textContent = ts.label;
    metaBlock.append(time);

    const subMeta = document.createElement("div");
    subMeta.className = "journal-submeta";

    const durationSpan = document.createElement("span");
    durationSpan.className = "meta-tag tabular";
    durationSpan.textContent = F.formatDuration(recording.duration_ms, recording.available_frames);
    subMeta.append(durationSpan);

    const frameSpan = document.createElement("span");
    frameSpan.className = "meta-tag tabular";
    frameSpan.textContent = F.formatFrameSummary(recording);
    subMeta.append(frameSpan);

    if (recording.model_profile) {
      const modelTag = document.createElement("span");
      modelTag.className = "meta-tag";
      modelTag.textContent = F.getModelProfileMeta(recording.model_profile).shortLabel;
      subMeta.append(modelTag);
    }

    const inferenceLabel = F.formatLatencyMs(recording.inference_ms);
    if (inferenceLabel) {
      const infTag = document.createElement("span");
      infTag.className = "meta-tag tabular";
      infTag.textContent = `Inference ${inferenceLabel}`;
      subMeta.append(infTag);
    }

    if (recording.input_device?.description) {
      const devTag = document.createElement("span");
      devTag.className = "meta-tag meta-device";
      devTag.textContent = recording.input_device.description;
      devTag.title = recording.input_device.name || recording.input_device.description;
      subMeta.append(devTag);
    }

    metaBlock.append(subMeta);

    const actions = document.createElement("div");
    actions.className = "journal-card-actions";

    const audioSlot = document.createElement("div");
    audioSlot.className = "audio-player-slot";
    audioSlot.hidden = true;

    if (recording.has_audio) {
      const listen = document.createElement("button");
      listen.type = "button";
      listen.className = "quiet-button compact-button listen-button";
      listen.append(createIcon("icon-play", "icon icon-xs"));
      const listenLabel = document.createElement("span");
      listenLabel.textContent = "Listen";
      listen.append(listenLabel);

      listen.addEventListener("click", async () => {
        if (!audioSlot.hidden && audioRegistry.has(recording.id)) {
          const existing = audioSlot.querySelector("audio");
          if (existing) {
            existing.pause();
            existing.removeAttribute("src");
            existing.load();
          }
          audioRegistry.revoke(recording.id);
          audioSlot.replaceChildren();
          audioSlot.hidden = true;
          listenLabel.textContent = "Listen";
          return;
        }
        if (listen.disabled) return;
        listen.disabled = true;
        listenLabel.textContent = "Loading…";
        try {
          const preview = await call("get_recording_audio", { recordingId: recording.id });
          if (!audioSlot.isConnected) return;
          mountAudioPlayer(audioSlot, recording.id, preview, () => {
            listenLabel.textContent = "Listen";
          });
          listenLabel.textContent = "Hide audio";
        } catch (error) {
          if (audioSlot.isConnected) {
            feedback(`Could not load audio preview: ${String(error)}`, true);
            listenLabel.textContent = "Listen";
          }
        } finally {
          if (audioSlot.isConnected) {
            listen.disabled = false;
          }
        }
      });
      actions.append(listen);
    }

    const hasTranscriptText =
      typeof recording.raw_text === "string" && recording.raw_text.trim().length > 0;
    const recoverState = F.getRecoverActionState(recording, {
      busy: busy || pending.has("retry-recovery"),
      pendingRecordingId: pendingRecoveryId,
    });
    if (recoverState.visible) {
      const recoverBtn = document.createElement("button");
      recoverBtn.type = "button";
      recoverBtn.className = hasTranscriptText
        ? "quiet-button compact-button"
        : "secondary-button compact-button recover-button";
      recoverBtn.dataset.recoverBtn = "true";
      recoverBtn.dataset.recordingId = recording.id;
      recoverBtn.textContent = recoverState.label;
      recoverBtn.disabled = recoverState.disabled;
      recoverBtn.title = recoverState.title;

      recoverBtn.addEventListener("click", async () => {
        if (recoverBtn.disabled || busy || pendingRecoveryId || pending.has("retry-recovery")) return;
        pendingRecoveryId = recording.id;
        synchronizeControls();
        feedback("Transcribing retained audio in Journal without touching clipboard…");
        try {
          await call("retry_recognition", { recordingId: recording.id });
          await refreshJournal();
          // A transcribed row leaves the Recovery filter; keep it in view.
          if (journalFilter === "recovery") setJournalFilter("all");
          document
            .querySelector(`.journal-card[data-recording-id="${CSS.escape(recording.id)}"]`)
            ?.focus();
          scheduleSetupCheck(0);
          feedback("Recording transcribed in Journal. Clipboard unchanged.");
        } catch (error) {
          await refreshJournal().catch(() => {});
          feedback(String(error), true);
        } finally {
          pendingRecoveryId = null;
          synchronizeControls();
        }
      });
      actions.append(recoverBtn);
    }

    if (hasTranscriptText) {
      const copy = document.createElement("button");
      copy.type = "button";
      copy.className = "secondary-button compact-button";
      copy.textContent = "Copy";
      copy.addEventListener("click", async () => {
        if (copy.disabled) return;
        copy.disabled = true;
        try {
          await call("copy_transcript", { recordingId: recording.id });
          feedback("Transcript copied.");
        } catch (error) {
          feedback(String(error), true);
        } finally {
          copy.disabled = false;
        }
      });
      actions.append(copy);
    }

    const menuWrap = document.createElement("div");
    menuWrap.className = "journal-menu-wrap";
    const menuBtn = document.createElement("button");
    menuBtn.type = "button";
    menuBtn.className = "quiet-button compact-button journal-menu-button";
    menuBtn.textContent = "⋯";
    menuBtn.setAttribute("aria-label", "More actions for this entry");
    menuBtn.setAttribute("aria-haspopup", "menu");
    menuBtn.setAttribute("aria-expanded", "false");
    const menu = document.createElement("div");
    menu.className = "journal-menu";
    menu.hidden = true;
    menu.setAttribute("role", "menu");

    const deleteBtn = document.createElement("button");
    deleteBtn.type = "button";
    deleteBtn.className = "journal-menu-item journal-menu-danger";
    deleteBtn.textContent = "Delete entry…";
    const resetMenu = () => menu.replaceChildren(deleteBtn);
    menuWrap._resetJournalMenu = resetMenu;

    function showDeleteConfirm() {
      const box = document.createElement("div");
      box.className = "journal-menu-confirm";
      const label = document.createElement("span");
      label.textContent = "Delete this entry permanently? Audio and transcript are removed.";
      const row = document.createElement("div");
      row.className = "journal-menu-confirm-row";
      const confirmBtn = document.createElement("button");
      confirmBtn.type = "button";
      confirmBtn.className = "secondary-button compact-button journal-menu-danger";
      confirmBtn.textContent = "Delete";
      const cancelBtn = document.createElement("button");
      cancelBtn.type = "button";
      cancelBtn.className = "quiet-button compact-button";
      cancelBtn.textContent = "Cancel";
      cancelBtn.addEventListener("click", (event) => {
        event.stopPropagation();
        resetMenu();
        menu.hidden = true;
        menuBtn.setAttribute("aria-expanded", "false");
        menuBtn.focus();
      });
      confirmBtn.addEventListener("click", async (event) => {
        event.stopPropagation();
        confirmBtn.disabled = true;
        cancelBtn.disabled = true;
        try {
          await call("delete_recording", { recordingId: recording.id });
          feedback("Entry deleted.");
          await refreshJournal();
        } catch (error) {
          feedback(String(error), true);
          resetMenu();
          menu.hidden = true;
          menuBtn.setAttribute("aria-expanded", "false");
        }
      });
      row.append(confirmBtn, cancelBtn);
      box.append(label, row);
      menu.replaceChildren(box);
      confirmBtn.focus();
    }

    deleteBtn.addEventListener("click", (event) => {
      event.stopPropagation();
      showDeleteConfirm();
    });
    menuBtn.addEventListener("click", (event) => {
      event.stopPropagation();
      const opening = menu.hidden;
      closeJournalMenus();
      menu.hidden = !opening;
      menuBtn.setAttribute("aria-expanded", String(opening));
      if (opening) deleteBtn.focus();
    });
    menu.append(deleteBtn);
    menuWrap.append(menuBtn, menu);
    actions.append(menuWrap);

    top.append(metaBlock, actions);
    card.append(top);

    const pillsRow = document.createElement("div");
    pillsRow.className = "pills-row";
    for (const pill of F.getRecordingPills(recording)) {
      const span = document.createElement("span");
      span.className = `status-pill tone-${pill.tone}`;
      span.textContent = pill.text;
      pillsRow.append(span);
    }
    card.append(pillsRow);

    if (failure) {
      const banner = document.createElement("div");
      banner.className = `failure-banner tone-${failure.tone}`;

      const badge = document.createElement("span");
      badge.className = `status-pill tone-${failure.tone}`;
      badge.textContent = failure.label;

      const hint = document.createElement("p");
      hint.className = "failure-hint";
      hint.textContent = failure.hint;

      banner.append(badge, hint);
      card.append(banner);
    }

    if (hasTranscriptText) {
      const transcript = document.createElement("p");
      transcript.className = "transcript";
      transcript.textContent = recording.processed_text ?? recording.raw_text;
      card.append(transcript);
      if (recording.processed_text) {
        const original = document.createElement("details");
        original.className = "card-disclosure";
        original.append(buildDisclosureSummary("Original before dictionary"));
        const raw = document.createElement("p");
        raw.className = "attempt-text";
        raw.textContent = recording.raw_text;
        original.append(raw);
        card.append(original);
      }
    }

    if (recording.detail && (!failure || recording.detail !== failure.hint)) {
      const detail = document.createElement("p");
      detail.className = "entry-detail";
      detail.textContent = recording.detail;
      card.append(detail);
    }

    card.append(audioSlot);

    const diagDisclosure = buildDiagnosticsDisclosure(recording);
    const attemptsDisclosure = buildAttemptsDisclosure(recording.attempts);
    if (diagDisclosure || attemptsDisclosure) {
      const disclosures = document.createElement("div");
      disclosures.className = "card-disclosures";
      if (diagDisclosure) disclosures.append(diagDisclosure);
      if (attemptsDisclosure) disclosures.append(attemptsDisclosure);
      card.append(disclosures);
    }

    return card;
  }

  function renderFilteredJournal() {
    const root = $("journal");
    if (root) {
      for (const audio of root.querySelectorAll("audio")) {
        audio.pause();
        audio.removeAttribute("src");
        audio.load();
      }
    }
    audioRegistry.revokeAll();

    const recoveryCount = allRecordings.filter((row) => F.needsRecovery(row)).length;
    const completedCount = allRecordings.filter((row) => F.isCompletedRecording(row)).length;

    $("filter-count-all").textContent = String(allRecordings.length);
    $("filter-count-recovery").textContent = String(recoveryCount);
    $("filter-count-completed").textContent = String(completedCount);

    const navBadge = $("nav-recovery-badge");
    navBadge.textContent = String(recoveryCount);
    navBadge.hidden = recoveryCount === 0;

    const filtered = F.filterJournalRecordings(allRecordings, {
      filter: journalFilter,
      query: journalSearch,
    });

    const isFiltered = journalFilter !== "all" || journalSearch.trim().length > 0;
    $("journal-count").textContent = isFiltered
      ? `Showing ${filtered.length} of ${allRecordings.length} recording${allRecordings.length === 1 ? "" : "s"}`
      : `${allRecordings.length} recent recording${allRecordings.length === 1 ? "" : "s"}`;

    if (!allRecordings.length) {
      const empty = document.createElement("div");
      empty.className = "empty";
      const message = document.createElement("p");
      message.textContent = "No recordings yet. Hold your configured key in any text field to dictate.";
      const link = document.createElement("a");
      link.href = "#dictation";
      link.className = "text-link empty-action";
      link.textContent = "Go to Dictation";
      empty.append(message, link);
      root.replaceChildren(empty);
      return;
    }

    if (!filtered.length) {
      const empty = document.createElement("div");
      empty.className = "empty";
      const message = document.createElement("p");
      message.textContent = "No recordings match your current filter or search.";
      const reset = document.createElement("button");
      reset.type = "button";
      reset.className = "secondary-button empty-action";
      reset.textContent = "Clear filters";
      reset.addEventListener("click", () => {
        journalSearch = "";
        $("journal-search").value = "";
        setJournalFilter("all");
      });
      empty.append(message, reset);
      root.replaceChildren(empty);
      return;
    }

    // Rebuilding replaces every card; keep focus on the same recording.
    const focusedId = document.activeElement?.closest?.(".journal-card")?.dataset.recordingId;
    const cards = filtered.map((recording) => buildRecordingCard(recording));
    root.replaceChildren(...cards);
    if (focusedId) cards.find((card) => card.dataset.recordingId === focusedId)?.focus();
  }

  function renderJournal(recordings) {
    allRecordings = Array.isArray(recordings) ? recordings : [];
    lastTranscript.update(allRecordings);
    updateLatestRecoveryCallout();
    renderFilteredJournal();
  }

  // Callers share one in-flight refresh and resolve only after its final
  // render, including reruns requested while it was loading.
  function refreshJournal() {
    journalDirty = true;
    journalRefresh ??= drainJournalRefresh().finally(() => {
      journalRefresh = null;
    });
    return journalRefresh;
  }

  async function drainJournalRefresh() {
    $("journal").setAttribute("aria-busy", "true");
    try {
      while (journalDirty) {
        journalDirty = false;
        renderJournal(await call("recent_recordings"));
      }
    } catch (error) {
      allRecordings = [];
      lastTranscript.unavailable("Open Journal and retry loading.");
      updateLatestRecoveryCallout();
      $("journal-count").textContent = "Recordings unavailable";
      const message = document.createElement("p");
      message.className = "empty";
      message.textContent = `Could not load recordings: ${String(error)}`;
      const retry = document.createElement("button");
      retry.className = "secondary-button";
      retry.textContent = "Retry loading";
      retry.type = "button";
      retry.addEventListener("click", () =>
        refreshJournal()
          .then(() => feedback("Recordings loaded."))
          .catch((failure) => feedback(String(failure), true))
      );
      $("journal").replaceChildren(message, retry);
      throw error;
    } finally {
      $("journal").setAttribute("aria-busy", "false");
    }
  }

  window.addEventListener("hashchange", navigate);
  navigate();
  renderModelCards();
  renderSetupStatus(null);

  document.querySelector(".skip-link").addEventListener("click", (event) => {
    event.preventDefault();
    $("main-content").focus();
  });

  function closeJournalMenus() {
    for (const wrap of document.querySelectorAll(".journal-menu-wrap")) {
      const menu = wrap.querySelector(".journal-menu");
      if (menu && !menu.hidden) {
        menu.hidden = true;
        wrap.querySelector(".journal-menu-button")?.setAttribute("aria-expanded", "false");
        wrap._resetJournalMenu?.();
      }
    }
  }
  document.addEventListener("click", (event) => {
    if (!event.target.closest(".journal-menu-wrap")) closeJournalMenus();
  });
  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape") closeJournalMenus();
  });

  for (const chip of document.querySelectorAll("[data-journal-filter]")) {
    chip.addEventListener("click", () => {
      setJournalFilter(chip.dataset.journalFilter);
    });
  }

  $("journal-search").addEventListener("input", (event) => {
    journalSearch = event.target.value;
    renderFilteredJournal();
  });

  $("dictation-recovery-action").addEventListener("click", () => {
    const targetFilter = $("dictation-recovery-action").dataset.targetFilter || "recovery";
    journalSearch = "";
    $("journal-search").value = "";
    setJournalFilter(targetFilter);
    location.hash = "#journal";
  });

  $("retry-recovery").addEventListener("click", () =>
    action(
      "retry-recovery",
      async () => {
        await call("retry_recovery");
        await refreshJournal();
        await runSetupCheck();
      },
      "Storage reconciled. No text was inserted."
    )
  );

  $("cancel").addEventListener("click", () => action("cancel", () => call("cancel_dictation")));

  $("refresh").addEventListener("click", () =>
    action("refresh", () => refreshInputs(), "Input devices refreshed.")
  );

  $("recheck-setup").addEventListener("click", () =>
    action("recheck-setup", () => runSetupCheck(), "Setup paths checked.")
  );

  $("model").addEventListener("input", () => {
    $("model").removeAttribute("aria-invalid");
    $("model").removeAttribute("aria-errormessage");
    scheduleSetupCheck(250);
  });
  $("model").addEventListener("change", () => scheduleSetupCheck(0));
  $("runtime").addEventListener("input", () => {
    $("runtime").removeAttribute("aria-invalid");
    $("runtime").removeAttribute("aria-errormessage");
    scheduleSetupCheck(250);
  });
  $("runtime").addEventListener("change", () => scheduleSetupCheck(0));
  $("hold").addEventListener("input", () => {
    $("hold").removeAttribute("aria-invalid");
    $("hold").removeAttribute("aria-errormessage");
  });

  $("settings").addEventListener("submit", (event) => {
    event.preventDefault();
    if (busy || configurationActions.some((id) => pending.has(id))) return;
    for (const input of $("settings").querySelectorAll("input")) {
      input.removeAttribute("aria-invalid");
      input.removeAttribute("aria-errormessage");
    }
    const invalid = [...$("settings").querySelectorAll("input")].find(
      (input) => !input.checkValidity()
    );
    if (invalid) {
      invalid.setAttribute("aria-invalid", "true");
      invalid.setAttribute("aria-errormessage", "feedback");
      feedback(
        `Enter ${invalid.labels[0].textContent.toLowerCase()}${invalid.validity.patternMismatch ? " as an absolute path" : ""}.`,
        true
      );
      invalid.reportValidity();
      invalid.focus();
      return;
    }
    const settings = {
      input_name: $("input").value || null,
      model_profile: selectedModelProfile,
      model_path: $("model").value.trim(),
      native_lib_dir: $("runtime").value.trim(),
      preferred_hold: $("hold").value.trim(),
      cleanup: readCleanupSettingsFromForm(),
    };
    action(
      "save",
      async () => {
        await call("save_settings", { settings });
        savedSettings = settings;
        updateInputSummary();
        updateRecognitionSummary();
        await runSetupCheck();
      },
      "Settings saved. Changes apply to the next dictation.",
      true
    );
  });

  $("configure-hold").addEventListener("click", () => {
    $("hold").removeAttribute("aria-invalid");
    $("hold").removeAttribute("aria-errormessage");
    action(
      "configure-hold",
      async () => {
        binding = await call("configure_hold", { preferred: $("hold").value.trim() });
        updatePrompt();
        await runSetupCheck();
      },
      "Hold shortcut configured.",
      true
    );
  });

  $("kde-shortcuts").addEventListener("click", () =>
    action("kde-shortcuts", () => call("open_shortcut_settings"))
  );

  $("download-model").addEventListener("click", async () => {
    if (modelDownloadRunning) return;
    setModelDownloadRunning(true);
    $("model-download-status").textContent = "Downloading…";
    try {
      const path = await call("download_model", { profile: selectedModelProfile });
      $("model").value = path;
      feedback("Model downloaded. Save settings to use it.", false);
      scheduleSetupCheck(0);
    } catch (error) {
      feedback(String(error), true);
    } finally {
      setModelDownloadRunning(false);
      refreshModelDownloadInfo().catch(() => {});
    }
  });

  $("cancel-model-download").addEventListener("click", () =>
    call("cancel_model_download").catch(() => {})
  );

  function renderUpdateState(state) {
    const statusEl = $("update-status");
    const checkBtn = $("check-updates");
    const restartBtn = $("restart-to-update");
    if (!statusEl || !checkBtn || !restartBtn || !state) return;
    checkBtn.disabled = state.status === "checking" || state.status === "downloading";
    restartBtn.hidden = state.status !== "ready";
    statusEl.textContent = state.message || `Current version: v${state.current_version}`;
  }

  $("autostart-toggle")?.addEventListener("change", async (event) => {
    const checkbox = event.currentTarget;
    try {
      const enabled = await call("set_autostart", { enabled: checkbox.checked });
      checkbox.checked = Boolean(enabled);
      feedback(enabled ? "Autostart enabled." : "Autostart disabled.", false);
    } catch (error) {
      checkbox.checked = !checkbox.checked;
      feedback(String(error), true);
    }
  });

  $("check-updates")?.addEventListener("click", async () => {
    try {
      const state = await call("check_for_updates");
      renderUpdateState(state);
    } catch (error) {
      feedback(String(error), true);
    }
  });

  $("restart-to-update")?.addEventListener("click", async () => {
    try {
      await call("restart_to_update");
    } catch (error) {
      feedback(String(error), true);
    }
  });

  async function initialize() {
    await window.__TAURI__?.event.listen("navigate-view", (event) => {
      if (Object.hasOwn(titles, event.payload)) {
        location.hash = event.payload;
      }
    });
    await window.__TAURI__?.event.listen("dictation-state", (event) => {
      snapshotSeq += 1;
      applySnapshot(event.payload);
    });
    await window.__TAURI__?.event.listen("dictation-level", (event) => {
      wave.setLevel(Number(event.payload));
    });
    await window.__TAURI__?.event.listen("model-download-progress", (event) => {
      const { downloaded, total } = event.payload || {};
      const bar = $("model-download-progress");
      if (!bar || !total) return;
      bar.hidden = false;
      bar.value = Math.min(1000, Math.round((downloaded / total) * 1000));
      $("model-download-status").textContent = `${F.formatBytes(downloaded)} / ${F.formatBytes(total)}`;
    });
    await window.__TAURI__?.event.listen("feder:update", (event) => {
      renderUpdateState(event.payload);
    });
    call("get_autostart").then((enabled) => {
      const checkbox = $("autostart-toggle");
      if (checkbox) checkbox.checked = Boolean(enabled);
    }).catch(() => {});
    call("get_update_status").then(renderUpdateState).catch(() => {});

    savedSettings = await call("get_settings");
    selectedModelProfile = savedSettings.model_profile || "large_v3_turbo_q8_0";
    renderModelCards();
    updateRecognitionSummary();
    refreshModelDownloadInfo().catch(() => {});

    const profileMeta = F.getModelProfileMeta(selectedModelProfile);
    $("model").placeholder = `/path/to/${profileMeta.defaultFilename}`;
    $("model").value = savedSettings.model_path || "";
    $("runtime").value = savedSettings.native_lib_dir || "";
    $("hold").value = savedSettings.preferred_hold || "F2";
    applyCleanupSettingsToForm(savedSettings.cleanup);
    refreshCleanupModelStatus().catch(() => {});

    await refreshInputs(savedSettings.input_name ?? "").catch((error) => {
      $("input-summary").textContent = "Input devices unavailable. Refresh in Settings.";
      if (savedSettings.input_name) {
        $("input").append(
          new Option(savedSettings.input_name + " (availability unknown)", savedSettings.input_name)
        );
        $("input").value = savedSettings.input_name;
      }
      feedback(`Could not list input devices: ${String(error)}. Use Refresh devices to retry.`, true);
    });

    binding = await call("effective_binding");
    const initSeq = snapshotSeq;
    const initialSnapshot = await call("get_snapshot");
    if (initSeq === snapshotSeq) {
      applySnapshot(initialSnapshot);
    }
    initialized = true;

    await Promise.all([
      refreshJournal().catch((error) => feedback(String(error), true)),
      runSetupCheck(),
    ]);
  }

  function updateCleanupProviderPanels() {
    const provider = $("cleanup-provider")?.value || "managed_federfine";
    const panels = {
      managed_federfine: "cleanup-panel-managed",
      ollama: "cleanup-panel-ollama",
      custom_gguf: "cleanup-panel-custom-gguf",
      open_ai_compat: "cleanup-panel-openai",
    };
    for (const [key, id] of Object.entries(panels)) {
      const el = $(id);
      if (el) el.hidden = key !== provider;
    }
  }

  function applyCleanupSettingsToForm(cleanup) {
    const c = cleanup || {};
    if ($("cleanup-enabled")) $("cleanup-enabled").checked = Boolean(c.enabled);
    if ($("cleanup-provider")) $("cleanup-provider").value = c.provider || "managed_federfine";
    if ($("cleanup-managed-variant")) $("cleanup-managed-variant").value = c.managed?.variant || "q4_k_m";
    if ($("cleanup-ollama-url")) $("cleanup-ollama-url").value = c.ollama?.base_url || "http://127.0.0.1:11434";
    if ($("cleanup-ollama-contract")) $("cleanup-ollama-contract").value = c.ollama?.contract || "standard_chat";
    const ollamaModel = c.ollama?.model || "";
    const ollamaSelect = $("cleanup-ollama-model");
    if (ollamaSelect && ollamaModel) {
      if (!Array.from(ollamaSelect.options).some((o) => o.value === ollamaModel)) {
        ollamaSelect.append(new Option(ollamaModel, ollamaModel));
      }
      ollamaSelect.value = ollamaModel;
    }
    if ($("cleanup-custom-path")) $("cleanup-custom-path").value = c.custom_gguf?.model_path || "";
    if ($("cleanup-custom-contract")) $("cleanup-custom-contract").value = c.custom_gguf?.contract || "federfine_json";
    if ($("cleanup-openai-url")) $("cleanup-openai-url").value = c.openai_compat?.base_url || "";
    if ($("cleanup-openai-model")) $("cleanup-openai-model").value = c.openai_compat?.model || "";
    if ($("cleanup-openai-key-env")) $("cleanup-openai-key-env").value = c.openai_compat?.api_key_env || "";
    updateCleanupProviderPanels();
  }

  function readCleanupSettingsFromForm() {
    const existing = savedSettings?.cleanup || {};
    const customPath = $("cleanup-custom-path")?.value.trim() || "";
    const keyEnv = $("cleanup-openai-key-env")?.value.trim() || "";
    return {
      enabled: Boolean($("cleanup-enabled")?.checked),
      provider: $("cleanup-provider")?.value || "managed_federfine",
      timeout_ms: existing.timeout_ms || 8000,
      managed: {
        variant: $("cleanup-managed-variant")?.value || "q4_k_m",
        auto_check_updates: existing.managed?.auto_check_updates ?? true,
        runtime_bin: existing.managed?.runtime_bin || null,
      },
      ollama: {
        base_url: $("cleanup-ollama-url")?.value.trim() || "http://127.0.0.1:11434",
        model: $("cleanup-ollama-model")?.value || "",
        contract: $("cleanup-ollama-contract")?.value || "standard_chat",
      },
      custom_gguf: {
        model_path: customPath || null,
        contract: $("cleanup-custom-contract")?.value || "federfine_json",
      },
      openai_compat: {
        base_url: $("cleanup-openai-url")?.value.trim() || "",
        model: $("cleanup-openai-model")?.value.trim() || "",
        contract: existing.openai_compat?.contract || "standard_chat",
        api_key_env: keyEnv || null,
      },
    };
  }

  async function refreshCleanupModelStatus() {
    const variant = $("cleanup-managed-variant")?.value || "q4_k_m";
    const statusEl = $("cleanup-download-status");
    if (!statusEl) return;
    const info = await call("get_cleanup_model_status", { variant });
    if (info.downloaded) {
      const tag = info.installed_tag ? ` (${info.installed_tag})` : "";
      statusEl.textContent = `Installed: ${info.file_name}${tag}`;
    } else {
      statusEl.textContent = `Not downloaded (${info.file_name})`;
    }
  }

  $("cleanup-provider")?.addEventListener("change", updateCleanupProviderPanels);
  $("cleanup-managed-variant")?.addEventListener("change", () => {
    refreshCleanupModelStatus().catch(() => {});
  });

  $("cleanup-check-update")?.addEventListener("click", async () => {
    const variant = $("cleanup-managed-variant")?.value || "q4_k_m";
    const statusEl = $("cleanup-download-status");
    if (statusEl) statusEl.textContent = "Checking Hugging Face releases…";
    try {
      const info = await call("check_cleanup_model_update", { variant });
      if (statusEl) {
        statusEl.textContent = info.update_available
          ? `Update available: ${info.latest_tag} (installed: ${info.installed_tag || "none"})`
          : `Up to date (${info.latest_tag})`;
      }
    } catch (error) {
      if (statusEl) statusEl.textContent = String(error);
    }
  });

  $("cleanup-download")?.addEventListener("click", async () => {
    const variant = $("cleanup-managed-variant")?.value || "q4_k_m";
    const statusEl = $("cleanup-download-status");
    const progressEl = $("cleanup-download-progress");
    const cancelBtn = $("cleanup-cancel-download");
    if (progressEl) {
      progressEl.hidden = false;
      progressEl.value = 0;
    }
    if (cancelBtn) cancelBtn.hidden = false;
    if (statusEl) statusEl.textContent = "Downloading and verifying SHA-256…";
    try {
      const manifest = await call("download_cleanup_model", { variant });
      if (statusEl) statusEl.textContent = `Installed ${manifest.file_name} (${manifest.tag}, SHA-256 verified)`;
    } catch (error) {
      if (statusEl) statusEl.textContent = String(error);
    } finally {
      if (progressEl) progressEl.hidden = true;
      if (cancelBtn) cancelBtn.hidden = true;
    }
  });

  $("cleanup-cancel-download")?.addEventListener("click", () => {
    call("cancel_cleanup_model_download").catch(() => {});
  });

  $("cleanup-ollama-model")?.addEventListener("change", (event) => {
    const model = String(event.target.value || "").toLowerCase();
    const contract = $("cleanup-ollama-contract");
    if (contract && model.includes("federfine")) {
      contract.value = "federfine_json";
    }
  });

  $("cleanup-ollama-refresh")?.addEventListener("click", async () => {
    const baseUrl = $("cleanup-ollama-url")?.value.trim() || "http://127.0.0.1:11434";
    const select = $("cleanup-ollama-model");
    const statusEl = $("cleanup-test-status");
    if (!select) return;
    const previous = select.value;
    try {
      const models = await call("list_ollama_models", { baseUrl });
      select.replaceChildren(new Option("Select a local Ollama model…", ""));
      for (const name of models) {
        select.append(new Option(name, name));
      }
      if (previous && models.includes(previous)) {
        select.value = previous;
      }
      if (statusEl) statusEl.textContent = `Found ${models.length} local Ollama model(s).`;
    } catch (error) {
      if (statusEl) statusEl.textContent = String(error);
    }
  });

  $("cleanup-test")?.addEventListener("click", async () => {
    const statusEl = $("cleanup-test-status");
    const cleanup = readCleanupSettingsFromForm();
    if (statusEl) statusEl.textContent = "Testing cleanup…";
    try {
      const res = await call("test_cleanup", {
        cleanup,
        text: "Wir brauchen 3, ach nee, doch 4 Instanzen",
      });
      if (statusEl) {
        statusEl.textContent = `OK (${res.elapsed_ms} ms): "${res.text}"`;
      }
    } catch (error) {
      if (statusEl) statusEl.textContent = `Error: ${String(error)}`;
    }
  });

  window.__TAURI__?.event?.listen("cleanup-model-download-progress", (event) => {
    const { downloaded, total } = event.payload || {};
    const progressEl = $("cleanup-download-progress");
    if (progressEl && total > 0) {
      progressEl.hidden = false;
      progressEl.value = Math.round((downloaded / total) * 1000);
    }
  });

  document.addEventListener("visibilitychange", syncLiveVisuals);

  initialize().catch((error) => {
    $("phase").textContent = "Setup needed";
    $("detail").textContent = String(error);
    feedback(String(error), true);
  });
  dictionary.load();
  window.__TAURI__?.event?.listen("config-reloaded", (event) => {
    const kind = event?.payload;
    if (kind === "dictionary") dictionary.load();
    if (kind === "settings" || kind === "models") {
      initialize().catch(() => {});
    }
  });

  window.addEventListener("feder-window-error", (event) => feedback(event.detail, true));
  window.addEventListener("pagehide", () => {
    audioRegistry.revokeAll();
    if (timerIntervalId !== null) clearInterval(timerIntervalId);
    wave.setActive(false);
  });

  // Read the packaged host version; do not maintain a separate frontend version.
  window.__TAURI__?.app
    .getVersion()
    .then((version) => {
      $("app-version").textContent = `v${version}`;
      $("app-version").setAttribute("aria-label", `Feder version ${version}`);
      $("app-version").title = `Feder ${version}`;
    })
    .catch(() => {
      $("app-version").textContent = "Version unavailable";
    });
})();
