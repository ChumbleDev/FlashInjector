/** Where a SWF comes from: a typed link or a file picked from disk. */

"use strict";

/** Turn a link or Windows path into a URL. Returns null if it is neither. */
function toSwfUrl(text) {
  const value = text.trim().replace(/^"|"$/g, "");
  if (/^[a-z]:[\\/]/i.test(value)) {
    const parts = value.replace(/\\/g, "/").split("/");
    return "file:///" + parts[0] + "/" + parts.slice(1).map(encodeURIComponent).join("/");
  }
  if (/\s/.test(value)) return null;
  // Accept "example.com/game.swf" as https.
  const url = /^(https?|file):\/\//i.test(value) ? value
    : /^[\w-]+(\.[\w-]+)+(:\d+)?\//.test(value) ? "https://" + value : null;
  return url && URL.canParse(url) ? url : null;
}

/**
 * Extensions are not told where a picked file lives, so hand its bytes to
 * the native host, which saves a copy and returns that copy's path.
 */
async function stashSwf(file) {
  const CHUNK = 256 * 1024;
  const host = chrome.runtime.connectNative("org.flashinjector.host");
  const request = (msg) => new Promise((resolve, reject) => {
    const onDisconnect = () =>
      reject(new Error(chrome.runtime.lastError?.message || "Native host exited"));
    const onMessage = (reply) => {
      // The host also sends its own status messages; skip those.
      if (!reply.path && !reply.error) return;
      host.onDisconnect.removeListener(onDisconnect);
      host.onMessage.removeListener(onMessage);
      if (reply.path) resolve(reply.path);
      else reject(new Error(reply.error));
    };
    host.onMessage.addListener(onMessage);
    host.onDisconnect.addListener(onDisconnect);
    host.postMessage(msg);
  });
  try {
    const id = Date.now().toString(36);
    let offset = 0;
    let path;
    do {
      const bytes = new Uint8Array(await file.slice(offset, offset + CHUNK).arrayBuffer());
      let binary = "";
      for (let i = 0; i < bytes.length; i += 0x8000) {
        binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
      }
      path = await request({ type: "stashFile", id, name: file.name, offset, data: btoa(binary) });
      offset += bytes.length;
    } while (offset < file.size);
    return path;
  } finally {
    host.disconnect();
  }
}
