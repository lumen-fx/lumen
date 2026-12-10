// The web half of the `lumen-keyring` module. A browser has no credential
// store a page can trust with a secret: local storage, IndexedDB and cookies
// are readable by any script on the page and kept in plain text. Keeping a
// secret there would quietly break the promise the desktop half makes, so
// every function raises instead.

function desktopOnly(name) {
  throw new Error(`keyring::${name} runs only on the desktop`);
}

export function set(_account, _secret) {
  desktopOnly("set");
}

export function get(_account) {
  desktopOnly("get");
}

// `delete` is a reserved word, so the export is renamed.
function remove(_account) {
  desktopOnly("delete");
}
export { remove as delete };
