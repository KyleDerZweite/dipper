// Edits stay local to the form until the user explicitly saves.
window.FederDictionary = (call) => {
  const $ = (id) => document.getElementById(id);
  const rows = $("dictionary-rows");
  const fields = $("dictionary-fields");
  const status = $("dictionary-status");
  const save = $("save-dictionary");
  const suggestions = [...$("dictionary-suggestions").querySelectorAll("button")];
  let saved = null;
  let saving = false;
  let busy = false;

  function values() {
    return Array.from(rows.children, (row) => ({
      heard: row.querySelector("[name=heard]").value.trim(),
      replacement: row.querySelector("[name=replacement]").value.trim(),
    }));
  }

  function sync() {
    const rules = values();
    fields.disabled = saved === null || saving || busy;
    save.disabled = JSON.stringify(rules) === JSON.stringify(saved);
    $("dictionary-empty").hidden = rules.length > 0;
    $("dictionary-columns").hidden = !rules.length;
    for (const button of suggestions) {
      button.disabled = rules.some((rule) => rule.heard.toLowerCase() === button.dataset.heard);
    }
    $("dictionary-suggestions").hidden = suggestions.every((button) => button.disabled);
  }

  function edited() {
    sync();
    status.textContent = save.disabled ? "" : "Unsaved changes";
  }

  function append({ heard = "", replacement = "" } = {}) {
    const row = $("dictionary-row").content.firstElementChild.cloneNode(true);
    const input = row.querySelector("[name=heard]");
    input.value = heard;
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
    sync();
  }

  $("add-word").addEventListener("click", () => {
    const input = append();
    edited();
    input.focus();
  });
  rows.addEventListener("input", edited);
  for (const button of suggestions) {
    button.addEventListener("click", () => {
      const input = append(button.dataset);
      edited();
      input.focus();
    });
  }

  $("dictionary-form").addEventListener("submit", async (event) => {
    event.preventDefault();
    if (fields.disabled || save.disabled) return;
    const rules = values();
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
      render(await call("get_dictionary"));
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
