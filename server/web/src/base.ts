/**
 * The URL base the server is mounted under (`LIBRISYNC_URL_BASE`, e.g. `/librisync`),
 * or `''` at the root. The server writes it into `index.html` as
 * `<meta name="librisync-base">`; the Vite dev server serves the page without it.
 *
 * Everything that builds a URL goes through this: the router's basename, the API
 * client, the event stream, cover images and the app's own static files.
 */
function readBase(): string {
  const meta = document.querySelector('meta[name="librisync-base"]')?.getAttribute('content') ?? '';
  return meta.replace(/\/+$/, '');
}

export const BASE = readBase();

/** A static file shipped with the UI (`public/`), e.g. `asset('favicon.svg')`. */
export function asset(name: string): string {
  return `${BASE}/${name}`;
}
