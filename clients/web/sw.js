// Service worker: caches ONLY the static app shell (SECURITY.md §9.1).
// Never caches /api/, /ws, /healthz, non-GET requests, cross-origin requests,
// or anything carrying screen frames. Frames live in memory only.

const CACHE = 'rd-shell-v2';

// Static shell files only (same-origin, relative to the SW scope).
const SHELL = [
  './',
  './index.html',
  './app.js',
  './styles.css',
  './manifest.webmanifest',
  './icons/icon-180.png',
  './icons/icon-192.png',
  './icons/icon-512.png',
  './src/protocol.js',
  './src/input.js',
  './src/frame.js',
  './src/state.js',
  './src/stats.js',
  './src/reconnect.js',
  './src/features.js',
  './src/api.js',
  './src/ws.js',
];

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

  // Static shell: cache-first for precached files, network otherwise (no cache write).
  event.respondWith(
    caches.match(req, { ignoreSearch: true }).then((hit) => {
      if (hit) return hit;
      return fetch(req).catch(() => {
        if (req.mode === 'navigate') return caches.match('./index.html');
        return new Response('offline', { status: 503, statusText: 'offline' });
      });
    }),
  );
});
