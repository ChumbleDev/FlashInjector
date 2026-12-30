/** The Flash Preview panel in the Manage Plugins tab. */

"use strict";

(function () {
  const stage = document.getElementById("previewStage");
  const input = document.getElementById("previewUrl");
  const picker = document.getElementById("previewFile");
  const status = document.getElementById("previewStatus");
  let current = "";

  function play(source) {
    current = source;
    status.textContent = "";
    // A new frame per file gives each one a clean host process.
    const frame = document.createElement("iframe");
    frame.src = "player.html?embed=1&src=" + encodeURIComponent(source);
    stage.replaceChildren(frame);
  }

  function load() {
    const text = input.value.trim();
    if (!text) {
      picker.value = "";
      picker.click();
    } else if (toSwfUrl(text)) {
      play(text);
    } else {
      status.textContent = "That is not a link or a full file path.";
    }
  }

  document.getElementById("previewLoad").addEventListener("click", load);
  input.addEventListener("keydown", (e) => { if (e.key === "Enter") load(); });

  picker.addEventListener("change", async () => {
    const file = picker.files[0];
    if (!file) return;
    status.textContent = "Loading " + file.name + "…";
    try {
      play(await stashSwf(file));
    } catch (e) {
      status.textContent = "Could not load the file: " + e.message;
    }
  });

  document.getElementById("previewOpenTab").addEventListener("click", () => {
    const source = toSwfUrl(input.value) ? input.value.trim() : current;
    const query = source ? "?src=" + encodeURIComponent(source) : "";
    chrome.tabs.create({ url: chrome.runtime.getURL("player.html" + query) });
  });
})();
