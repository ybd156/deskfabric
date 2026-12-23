// Service worker for the iOS controller spike.
// SECURITY §9.1 discipline: only same-origin static shell assets are cached.
// /api/*, /ws, /healthz and every non-GET request always go straight to the
// network and are never cached.

const CACHE = 'rd-ios-spike-v3';

// Same-origin shell only. Keep this list in sync with the files that make up
// the offline page; nothing fetched at runtime (frames, manifests, relay
// traffic) is ever added to the cache.
const SHELL = [
  './',
  './index.html',
  './styles.css',
  './manifest.webmanifest',
  './src/app.js',
  './src/input-map.js',
  './src/frame-renderer.js',
  './src/mock-host.js',
  './src/features.js',
  './src/protocol-lite.js',
  './icons/icon-180.png',
  './icons/icon-512.png',
];

const BYPASS_PREFIXES = ['/api/', '/ws', '/healthz'];

self.addEventListener('install', (event) => {
  event.waitUntil(
    (async () => {
      const cache = await caches.open(CACHE);
      // addAll is atomic: one 404 fails the install, which is what we want
      // (a half-cached shell would be worse than no offline support).
      await cache.addAll(SHELL.map((url) => new Request(url, { cache: 'reload' })));
      await self.skipWaiting();
    })(),
  );
});

self.addEventListener('activate', (event) => {
  event.waitUntil(
    (async () => {
      const keys = await caches.keys();
      await Promise.all(keys.filter((k) => k.startsWith('rd-ios-spike-') && k !== CACHE).map((k) => caches.delete(k)));
      await self.clients.claim();
    })(),
  );
});

self.addEventListener('fetch', (event) => {
  const req = event.request;
  if (req.method !== 'GET') return; // never intercept writes

  let url;
  try {
    url = new URL(req.url);
  } catch {
    return;
  }
  if (url.origin !== self.location.origin) return; // no cross-origin caching
  if (BYPASS_PREFIXES.some((p) => url.pathname.startsWith(p))) return;
  if (req.headers.has('range')) return;

  if (req.mode === 'navigate') {
    // Network-first for the document so updates land immediately; fall back to
    // the cached shell when offline.
    event.respondWith(
      (async () => {
        try {
          const fresh = await fetch(req);
          const cache = await caches.open(CACHE);
          cache.put('./index.html', fresh.clone());
          return fresh;
        } catch (err) {
          const cache = await caches.open(CACHE);
          const hit = (await cache.match('./index.html')) || (await cache.match('./'));
          if (hit) return hit;
          throw err;
        }
      })(),
    );
    return;
  }

  // Static shell assets: cache-first, refreshing the cache in the background.
  event.respondWith(
    (async () => {
      const cache = await caches.open(CACHE);
      const hit = await cache.match(req, { ignoreSearch: true });
      const network = fetch(req)
        .then((res) => {
          if (res && res.ok && res.type === 'basic') cache.put(req, res.clone());
          return res;
        })
        .catch(() => null);
      if (hit) return hit;
      const res = await network;
      if (res) return res;
      return new Response('offline', { status: 503, statusText: 'offline' });
    })(),
  );
});
