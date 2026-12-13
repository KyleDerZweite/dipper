// Edits stay local to the form until the user explicitly saves.
window.FederDictionary = (call) => {
  const $ = (id) => document.getElementById(id);
  const rows = $("dictionary-rows");
  const fields = $("dictionary-fields");
  const status = $("dictionary-status");
  const save = $("save-dictionary");
  let suggestions = [];
  let saved = null;
  let saving = false;
  let busy = false;

  function values() {
    return Array.from(rows.children, (row) => row.querySelector("[name=term]").value.trim());
  }

  function sync() {
    const terms = values();
    fields.disabled = saved === null || saving || busy;
    save.disabled = JSON.stringify(terms) === JSON.stringify(saved);
    $("dictionary-empty").hidden = terms.length > 0;
    for (const button of suggestions) {
      button.disabled = terms.some((t) => t.toLowerCase() === button.dataset.term.toLowerCase());
    }
    $("dictionary-suggestions").hidden = suggestions.every((button) => button.disabled);
  }

  function edited() {
    sync();
    status.textContent = save.disabled ? "" : "Unsaved changes";
  }

  function append(term = "") {
    const row = $("dictionary-row").content.firstElementChild.cloneNode(true);
    const input = row.querySelector("[name=term]");
    input.value = term;
    row.querySelector("button").addEventListener("click", () => {
      const next = row.nextElementSibling || row.previousElementSibling;
      row.remove();
      edited();
      (next?.querySelector("input") || $("add-word")).focus();
    });
    rows.append(row);
    return input;
  }

  function render(terms) {
    if (!Array.isArray(terms)) throw new Error("Dictionary unavailable.");
    saved = terms;
    rows.replaceChildren();
    terms.forEach(append);
    sync();
  }

  $("add-word").addEventListener("click", () => {
    const input = append();
    edited();
    input.focus();
  });
  rows.addEventListener("input", edited);

  function preset(term) {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "secondary-button";
    button.dataset.term = term;
    button.textContent = "+ " + term;
    button.addEventListener("click", () => {
      const input = append(term);
      edited();
      input.focus();
    });
    return button;
  }

  $("dictionary-form").addEventListener("submit", async (event) => {
    event.preventDefault();
    if (fields.disabled || save.disabled) return;
    const terms = values().filter((t) => t.length > 0);
    saving = true;
    sync();
    status.textContent = "Saving dictionary…";
    try {
      await call("save_dictionary", { terms });
      const reloaded = await call("get_dictionary");
      render(reloaded);
      status.textContent = "Dictionary saved. Terms apply to the next local cleanup.";
    } catch (error) {
      status.textContent = String(error);
    } finally {
      saving = false;
      sync();
    }
  });

  async function load() {
    $("reload-dictionary").hidden = true;
    status.textContent = "Loading dictionary…";
    try {
      const [terms, presetList] = await Promise.all([
        call("get_dictionary"),
        call("dictionary_suggestions"),
      ]);
      suggestions = presetList.map(preset);
      $("dictionary-presets").replaceChildren(...suggestions);
      render(terms);
      status.textContent = "";
    } catch (error) {
      saved = null;
      sync();
      status.textContent = String(error);
      $("reload-dictionary").hidden = false;
    }
  }

  $("reload-dictionary").addEventListener("click", load);
  return {
    load,
    setBusy(nextBusy) {
      busy = Boolean(nextBusy);
      sync();
    },
  };
};
