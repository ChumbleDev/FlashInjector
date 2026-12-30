/**
 * Runs in the page, and only while Silverlight is installed (background.js
 * registers it). Lists the plugin in navigator.plugins, which is where
 * Silverlight.js and site scripts look before writing their <object>.
 */
"use strict";

(function () {
  const NAME = "Silverlight Plug-In";
  if (navigator.plugins.namedItem(NAME)) return;

  // The 5.1 release every newer 5.1 build also satisfies.
  const VERSION = "5.1.20513.0";

  const entry = (prototype, fields) =>
    Object.create(prototype, Object.fromEntries(
      Object.entries(fields).map(([key, value]) => [key, { value, enumerable: true }])));

  const plugin = entry(Plugin.prototype, {
    name: NAME, description: VERSION, filename: "npctrl.dll", length: 2,
  });
  const types = ["application/x-silverlight-2", "application/x-silverlight"].map((type) =>
    entry(MimeType.prototype, { type, description: NAME, suffixes: "", enabledPlugin: plugin }));

  // Add to a PluginArray or MimeTypeArray, after whatever is already there.
  function add(list, prototype, items) {
    const properties = {
      length: { value: list.length + items.length, configurable: true },
    };
    items.forEach(([name, item], i) => {
      properties[list.length + i] = { value: item, enumerable: true };
      Object.defineProperty(list, name, { value: item, configurable: true });
    });
    Object.defineProperties(prototype, properties);

    const namedItem = prototype.namedItem;
    prototype.namedItem = function (name) {
      const found = items.find((item) => item[0] === name);
      return found ? found[1] : namedItem.call(this, name);
    };
  }

  types.forEach((type, i) => Object.defineProperty(plugin, i, { value: type, enumerable: true }));
  add(navigator.plugins, PluginArray.prototype, [[NAME, plugin]]);
  add(navigator.mimeTypes, MimeTypeArray.prototype, types.map((t) => [t.type, t]));
})();
