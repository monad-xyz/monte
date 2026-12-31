"use strict";

function setupSources(dataDir) {
  const dialog = $("sources"), options = $("source-options"), message = $("source-message");
  const providers = {
    kalshi: ["Kalshi", "Event contracts and perpetuals", "KALSHI_API_KEY_ID"],
    pyth: ["Pyth Pro", "Crypto, currencies, equities and metals", "PYTH_PRO_API_KEY"],
    databento: ["Databento", "US equities · EQUS.MINI", "DATABENTO_API_KEY"]
  };
  function render(states, selected, notice) {
    options.replaceChildren();
    for (const [venue, [name, description, key]] of Object.entries(providers)) {
      const state = states[venue], saved = state.origin === "Saved locally";
      const details = document.createElement("details");
      details.name = "data-source";
      details.open = venue === selected;
      // Only static labels go into markup. Never populate a field from server data.
      details.innerHTML = `
        <summary><strong></strong><small></small></summary>
        <fieldset>
          <p class="description"></p>
          <label>${venue === "kalshi" ? "API key ID" : "API key"}
            <input type="password" autocomplete="off" spellcheck="false" maxlength="4096">
          </label>
          ${venue === "kalshi" ? '<label>Private key (PEM file)<input type="file"></label>' : ""}
          <label><input type="checkbox">Remember on this computer</label>
          <p class="storage"></p>
          <div class="source-actions">
            <button data-action="test">Test connection</button>
            <button data-action="toggle"></button>
            <button data-action="forget" class="bad">Forget</button>
            <button data-action="save" class="primary">Save &amp; enable</button>
          </div>
          <p class="response" role="status"></p>
        </fieldset>`;
      const find = selector => details.querySelector(selector);
      const input = find("[type=password]"), file = find("[type=file]"), remember = find("[type=checkbox]");
      const response = find(".response"), fieldset = find("fieldset");
      const toggle = find("[data-action=toggle]"), forget = find("[data-action=forget]");
      find("strong").textContent = name;
      find("small").textContent = state.origin ? (state.enabled ? "Enabled" : "Disabled") + " · " + state.origin : "Not configured";
      find("small").classList.toggle("good", state.enabled);
      find(".description").textContent = description + ". Test opens a production connection without subscribing.";
      input.placeholder = state.origin ? "Leave blank to test current credentials" : "Enter " + name + " key";
      toggle.hidden = !state.origin;
      toggle.textContent = state.enabled ? "Disable" : "Enable";
      forget.hidden = !state.origin || state.origin === "Environment";
      remember.checked = saved;
      remember.onchange = () => {
        find(".storage").textContent = remember.checked
          ? "Saves unencrypted credentials in an owner-only file at " + dataDir + "/data-sources.json."
          : "New keys last until Paper stops." + (saved ? " Saving removes the previous keys from disk." : "");
      };
      remember.onchange();
      function report(text, color = "") {
        response.textContent = text;
        response.className = "response " + color;
      }
      if (details.open) report(notice, "good");
      fieldset.oninput = () => report("");
      fieldset.onclick = async event => {
        let action = event.target.dataset.action;
        if (!action || fieldset.disabled) return;
        if (action === "toggle") action = state.enabled ? "disable" : "enable";
        if (action === "forget" && !confirm("Remove the credentials stored by Paper for " + name + " and disable this source?")) return;
        fieldset.disabled = true;
        report(action === "test" ? "Testing connection…" : "Updating…");
        try {
          const fields = {};
          if (action === "save" || (action === "test" && (input.value || file?.files.length))) {
            fields[key] = input.value.trim();
            if (!fields[key]) throw Error("Enter the API key" + (file ? " ID." : "."));
            if (file) {
              const pem = file.files[0];
              if (!pem || pem.size > 16384) throw Error("Choose a PEM file smaller than 16 KB.");
              fields.KALSHI_PRIVATE_KEY_PEM = await pem.text();
            }
          }
          const result = await api("/api/sources", JSON.stringify({venue, action, fields, remember: remember.checked}));
          if (!details.isConnected) return;
          if (action === "test") {
            report("Connected. Individual markets can require additional access.", "good");
            return;
          }
          render(result, venue, action === "forget" ? "Credentials removed." :
            result[venue].enabled ? "Enabled. Check Add market for available feeds." : "Disabled. Saved watchlists are unchanged.");
          await loadMarkets();
        } catch (error) {
          if (details.isConnected) report(error.message, "bad");
          else message.textContent = error.message;
        } finally {
          fieldset.disabled = false;
        }
      };
      options.append(details);
    }
  }
  $("settings").onclick = async () => {
    dialog.showModal();
    message.textContent = "Loading…";
    try {
      const states = await api("/api/sources");
      if (dialog.open) render(states);
      message.textContent = "";
    } catch (error) { message.textContent = error.message; }
  };
  $("sources-close").onclick = () => dialog.close();
  dialog.onclose = () => options.replaceChildren();
}
