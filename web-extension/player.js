/** The built-in player: turns ?src= into an <embed> for content.js to pick up. */

"use strict";

(function () {
  const form = document.getElementById("open");
  const input = document.getElementById("src");
  const picker = document.getElementById("file");
  const hint = document.getElementById("hint");
  const params = new URLSearchParams(location.search);

  // The settings panel shows the player without its toolbar.
  if (params.has("embed")) form.hidden = true;

  // A fresh page per file gives each one a clean host process.
  const open = (source) => { location.search = "?src=" + encodeURIComponent(source); };

  form.addEventListener("submit", (e) => {
    e.preventDefault();
    if (toSwfUrl(input.value)) open(input.value.trim());
    else input.select();
  });

  document.getElementById("browse").addEventListener("click", () => {
    picker.value = "";
    picker.click();
  });
  picker.addEventListener("change", async () => {
    if (!picker.files[0]) return;
    try {
      open(await stashSwf(picker.files[0]));
    } catch (e) {
      alert("Could not load the file: " + e.message);
    }
  });

  const src = params.get("src");
  if (!src) return;
  input.value = src;

  const url = toSwfUrl(src);
  if (!url) {
    hint.textContent = "That is not a link or a full file path: " + src;
    return;
  }
  // A movie opened here expects its other files next to it, not next to this page.
  window.flashInjectorBase = new URL(".", url).href;
  const embed = document.createElement("embed");
  embed.type = "application/x-shockwave-flash";
  embed.setAttribute("src", url);
  embed.setAttribute("width", "100%");
  embed.setAttribute("height", "100%");
  document.getElementById("stage").replaceChildren(embed);
})();
