// Edits stay local to the form until the user explicitly saves.
window.FederDictionary = (call) => {
  const $ = (id) => document.getElementById(id);
  const rows = $("dictionary-rows");
  const fields = $("dictionary-fields");
  const status = $("dictionary-status");
  const save = $("save-dictionary");
  const sample = $("dictionary-sample");
  const result = $("dictionary-result");
  let suggestions = [];
  let previewTimer;
  let revision = 0;
  let saved = null;
  let saving = false;
  let busy = false;

  function values() {
    return Array.from(rows.children, (row) => ({
      heard: row.querySelector("[name=heard]").value.trim(),
      replacement: row.querySelector("[name=replacement]").value.trim(),
      examples: row.querySelector("[name=examples]").value.trim(),
      exceptions: row.querySelector("[name=exceptions]").value.trim(),
    }));
  }

  function preview() {
    clearTimeout(previewTimer);
    const current = ++revision;
    result.textContent = "";
    if (!sample.value || !rows.children.length) return;
    previewTimer = setTimeout(async () => {
      try {
        const output = await call("preview_dictionary", { rules: values(), text: sample.value });
        if (revision === current) result.textContent = output === sample.value ? "Unchanged" : output;
      } catch (error) {
        if (revision === current) result.textContent = String(error);
      }
    }, 160);
  }
  sample.addEventListener("input", preview);

  function sync() {
    const rules = values();
    fields.disabled = saved === null || saving || busy;
    save.disabled = JSON.stringify(rules) === JSON.stringify(saved);
    $("dictionary-test").hidden = !rules.length;
    $("dictionary-empty").hidden = rules.length > 0;
    $("dictionary-columns").hidden = !rules.length;
    for (const button of suggestions) {
      button.disabled = rules.some((rule) => rule.heard.toLowerCase() === button.dataset.heard);
    }
    $("dictionary-suggestions").hidden = suggestions.every((button) => button.disabled);
  }

  function edited() {
    sync();
    preview();
    status.textContent = save.disabled ? "" : "Unsaved changes";
  }

  function append({ heard = "", replacement = "", examples = "", exceptions = "" } = {}) {
    const row = $("dictionary-row").content.firstElementChild.cloneNode(true);
    const input = row.querySelector("[name=heard]");
    input.value = heard;
    row.querySelector("[name=examples]").value = examples;
    row.querySelector("[name=exceptions]").value = exceptions;
    row.querySelector("details").open = !examples;
    row.querySelector("[name=replacement]").value = replacement;
    row.querySelector("button").addEventListener("click", () => {
      const next = row.nextElementSibling || row.previousElementSibling;
      row.remove();
      edited();
      (next?.querySelector("input") || $("add-word")).focus();
    });
    rows.append(row);
    return input;
  }

  function render(rules) {
    if (!Array.isArray(rules)) throw new Error("Dictionary unavailable.");
    saved = rules;
    rows.replaceChildren();
    rules.forEach(append);
    preview();
    sync();
  }

  $("add-word").addEventListener("click", () => {
    const input = append();
    edited();
    input.focus();
  });
  rows.addEventListener("input", edited);
  function preset(rule) {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "secondary-button";
    button.dataset.heard = rule.heard;
    button.textContent = rule.heard + " → " + rule.replacement;
    button.addEventListener("click", () => {
      const input = append(rule);
      if (!sample.value) sample.value = rule.examples.split(";")[0] + ". " + rule.exceptions.split(";")[0] + ".";
      edited();
      input.focus();
    });
    return button;
  }

  $("dictionary-form").addEventListener("submit", async (event) => {
    event.preventDefault();
    if (fields.disabled || save.disabled) return;
    const rules = values();
    const missing = rules.findIndex((r) => !r.examples);
    if (missing >= 0) {
      const row = rows.children[missing];
      row.querySelector("details").open = true;
      row.querySelector("textarea").focus();
      status.textContent = "Add an example with the heard word.";
      return;
    }
    saving = true;
    sync();
    status.textContent = "Saving…";
    try {
      await call("save_dictionary", { rules });
      render(rules);
      status.textContent = "Saved for new transcriptions.";
    } catch (error) {
      status.textContent = String(error);
    } finally {
      saving = false;
      sync();
    }
  });

  async function load() {
    try {
      const [rules, presets] = await Promise.all([call("get_dictionary"), call("dictionary_suggestions")]);
      suggestions = presets.map(preset);
      $("dictionary-presets").replaceChildren(...suggestions);
      render(rules);
      status.textContent = "";
    } catch (error) {
      status.textContent = String(error);
      $("reload-dictionary").hidden = false;
    }
  }
  $("reload-dictionary").addEventListener("click", () => {
    $("reload-dictionary").hidden = true;
    load();
  });
  load();
  return {
    setBusy(value) {
      busy = value;
      fields.disabled = saved === null || saving || busy;
    },
  };
};
