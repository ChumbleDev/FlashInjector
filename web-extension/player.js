/** The built-in player: turns ?src= into an <embed> for content.js to pick up. */

"use strict";

(function () {
  const form = document.getElementById("open");
  const input = document.getElementById("src");

  /** Accept a URL or a Windows path and return a URL. */
  function toUrl(text) {
    const value = text.trim().replace(/^"|"$/g, "");
    if (/^[a-z]:[\\/]/i.test(value)) {
      const parts = value.replace(/\\/g, "/").split("/");
      return "file:///" + parts[0] + "/" + parts.slice(1).map(encodeURIComponent).join("/");
    }
    if (/^(https?|file):/i.test(value)) return value;
    return "https://" + value;
  }

  // A fresh page per file gives each one a clean host process.
  form.addEventListener("submit", (e) => {
    e.preventDefault();
    if (input.value.trim()) location.search = "?src=" + encodeURIComponent(input.value.trim());
  });

  const src = new URLSearchParams(location.search).get("src");
  if (!src) return;
  input.value = src;

  const embed = document.createElement("embed");
  embed.type = "application/x-shockwave-flash";
  embed.setAttribute("src", toUrl(src));
  embed.setAttribute("width", "100%");
  embed.setAttribute("height", "100%");
  document.getElementById("stage").replaceChildren(embed);
})();
