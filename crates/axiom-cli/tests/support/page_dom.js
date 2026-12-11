// The browser a page test runs the built page in: a minimal DOM under `root`,
// `localStorage`, and `fetch` serving `bytes` as `./app.wasm`. The script
// defines `bytes` before this, and loads `app.config.js`/`app.js` after it.
class Element {
  constructor(tagName) { this.tagName = tagName; this.children = []; this.listeners = {}; this.dataset = {}; this.value = ''; this.checked = false; this.hidden = true; this.textContent = ''; }
  append(...items) { this.children.push(...items); }
  replaceChildren() { this.children = []; }
  addEventListener(name, callback) { this.listeners[name] = callback; }
  dispatch(name) { this.listeners[name]?.({ target: this }); }
  click() { this.dispatch('click'); }
}
const root = new Element('main');
const error = new Element('div');
const __pageStorage = new Map();
global.window = {};
global.location = { reload() {} };
global.localStorage = {
  getItem(key) { return __pageStorage.get(key) ?? null; },
  setItem(key, value) { __pageStorage.set(key, String(value)); },
};
global.document = {
  querySelector(selector) { return selector === '#app' ? root : error; },
  createElement(tagName) { return new Element(tagName); },
};
global.setInterval = () => 0;
global.fetch = async (url) => url === './app.wasm'
  ? { ok: true, arrayBuffer: async () => bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) }
  : { ok: false, text: async () => '' };
