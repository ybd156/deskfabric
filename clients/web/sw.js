// Service worker: caches ONLY the static app shell (SECURITY.md §9.1).
// Never caches /api/, /ws, /healthz, non-GET requests, cross-origin requests,
// or anything carrying screen frames. Frames live in memory only.
//
// Cache-busting: VER must match the ?v= query used by index.html, app.js and
// the ./src/*.js imports. A new query is a new URL for Cloudflare's 4h edge
// cache, and the CACHE name change retires the previous precache on activate.

const VER = '20261224e';
const CACHE = `rd-shell-v4-${VER}`;

// Static shell files only (same-origin, relative to the SW scope).
// Versioned assets carry the same ?v=VER so every layer agrees on one URL.
const SHELL = [
  './index.html?v=20261224e',
  './app.js?v=20261224e',
  './styles.css?v=20261224e',
  './manifest.webmanifest?v=20261224e',
  './icons/icon-180.png',
  './icons/icon-192.png',
  './icons/icon-512.png',
  './src/protocol.js?v=20261224e',
  './src/input.js?v=20261224e',
  './src/frame.js?v=20261224e',
  './src/state.js?v=20261224e',
  './src/stats.js?v=20261224e',
  './src/reconnect.js?v=20261224e',
  './src/features.js?v=20261224e',
  './src/api.js?v=20261224e',
  './src/ws.js?v=20261224e',
  './src/p2p.js?v=20261224e',
  './src/desktop.js?v=20261224e',
  './src/devices.js?v=20261224e',
  './src/admin.js?v=20261224e',
];

// Offline navigation fallback (a fresh URL, never an edge-cached root page).
const INDEX_URL = './index.html?v=20261224e';

// Pathnames of the shell assets; only these are ever written to the cache.
const SHELL_PATHS = new Set(SHELL.map((u) => new URL(u, self.location.href).pathname));

/** Cache a successful same-origin shell response; everything else is ignored. */
function storeShell(req, res) {
  if (!res || !res.ok || res.type !== 'basic') return;
  let url;
  try {
    url = new URL(req.url);
  } catch {
    return;
  }
  if (!SHELL_PATHS.has(url.pathname)) return;
  const copy = res.clone();
  caches.open(CACHE).then((cache) => cache.put(req, copy)).catch(() => {});
}

/** Offline: same URL first (query ignored), then the shell entry for navigations. */
function offlineFallback(req) {
  return caches.match(req, { ignoreSearch: true }).then((hit) => {
    if (hit) return hit;
    if (req.mode === 'navigate') {
      return caches.match(INDEX_URL).then((shell) => shell || new Response('offline', { status: 503, statusText: 'offline' }));
    }
    return new Response('offline', { status: 503, statusText: 'offline' });
  });
}

self.addEventListener('install', (event) => {
  event.waitUntil(
    caches
      .open(CACHE)
      .then((cache) => cache.addAll(SHELL))
      .then(() => self.skipWaiting()),
  );
});

self.addEventListener('activate', (event) => {
  event.waitUntil(
    caches
      .keys()
      .then((keys) => Promise.all(keys.filter((k) => k !== CACHE).map((k) => caches.delete(k))))
      .then(() => self.clients.claim()),
  );
});

self.addEventListener('fetch', (event) => {
  const req = event.request;
  if (req.method !== 'GET') return; // never intercept mutations
  let url;
  try {
    url = new URL(req.url);
  } catch {
    return;
  }
  if (url.origin !== self.location.origin) return; // no third-party caching
  // Live traffic is never cached or served from cache.
  if (url.pathname.startsWith('/api/') || url.pathname === '/api') return;
  if (url.pathname === '/ws' || url.pathname.startsWith('/ws/')) return;
  if (url.pathname === '/healthz') return;

  // Static shell: network-first so a new deploy is picked up on the next load,
  // refreshing the precache; fall back to the cache when offline.
  event.respondWith(
    fetch(req)
      .then((res) => {
        storeShell(req, res);
        return res;
      })
      .catch(() => offlineFallback(req)),
  );
});
