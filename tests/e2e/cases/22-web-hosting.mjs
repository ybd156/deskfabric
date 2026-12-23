// E2E-22 Web/PWA 可运行链路（HTTP 层）：
// relay 托管 clients/web 静态壳 → index.html/manifest/sw/app.js 可取；安全响应头齐全（CSP 等）；
// API 未鉴权返回 401 JSON；未知 API 路由 404 JSON；路径穿越不能读出仓库文件。
import assert from 'node:assert/strict';

export default [
  {
    id: 'E2E-22',
    name: 'web-pwa-hosting',
    title: 'relay 托管的 PWA 静态壳可加载 + 安全响应头（CSP/nosniff/X-Frame-Options 等）+ 路径穿越防护 + 未鉴权 401',
    async fn({ api }) {
      const get = (p) => fetch(api.base + p, { redirect: 'manual' });

      // 1) index.html
      const idx = await get('/');
      assert.equal(idx.status, 200, `GET / → ${idx.status}`);
      const html = await idx.text();
      assert.match(html, /<!doctype html>/i);
      assert.ok(html.includes('./app.js'), 'index.html should reference ./app.js');
      assert.ok(html.includes('manifest.webmanifest'), 'index.html should link manifest');
      const h = idx.headers;
      assert.equal(h.get('x-content-type-options'), 'nosniff');
      assert.equal(h.get('x-frame-options'), 'DENY');
      assert.equal(h.get('referrer-policy'), 'no-referrer');
      assert.match(h.get('permissions-policy') ?? '', /camera=\(\)/);
      const csp = h.get('content-security-policy') ?? '';
      assert.ok(csp.includes("default-src 'self'"), `CSP missing default-src 'self': ${csp}`);
      assert.ok(csp.includes("script-src 'self'"), `CSP missing script-src 'self': ${csp}`);
      assert.ok(csp.includes("object-src 'none'") || csp.includes("frame-ancestors 'none'") || csp.includes("base-uri"), 'CSP should lock down object/frame/base');

      // 2) manifest
      const man = await get('/manifest.webmanifest');
      assert.equal(man.status, 200);
      const mj = await man.json();
      assert.equal(mj.display, 'standalone');
      assert.ok(mj.name && mj.start_url && Array.isArray(mj.icons) && mj.icons.length >= 2);

      // 3) app shell assets
      for (const [p, type] of [
        ['/sw.js', 'javascript'],
        ['/app.js', 'javascript'],
        ['/styles.css', 'css'],
      ]) {
        const r = await get(p);
        assert.equal(r.status, 200, `${p} → ${r.status}`);
        const ct = r.headers.get('content-type') ?? '';
        assert.ok(ct.includes(type), `${p} content-type ${ct} should contain ${type}`);
        assert.ok((await r.text()).length > 20, `${p} should not be empty`);
      }
      // service worker must be revalidated by the browser (no long cache)
      const sw = await get('/sw.js');
      const swCc = sw.headers.get('cache-control') ?? '';
      assert.ok(!/max-age=31536000/.test(swCc), `sw.js must not be long-cached: ${swCc}`);

      // 4) protected API without token → 401 JSON {error:{code}}
      const unauth = await get('/api/v1/host/pairings');
      assert.equal(unauth.status, 401);
      const uj = await unauth.json();
      assert.equal(uj.error?.code, 'AUTH_REQUIRED');

      // 5) unknown API route → 404 JSON (no HTML fallback into the API namespace)
      const nf = await get('/api/v1/no-such-route');
      assert.equal(nf.status, 404);
      const nj = await nf.json();
      assert.ok(nj.error?.code, 'unknown API route should return JSON error');
      assert.match(nf.headers.get('content-type') ?? '', /json/);

      // 6) path traversal must not escape static_dir (clients/web).
      // tower-http ServeDir clamps `..` inside the root: traversal attempts resolve within clients/web
      // (either the app shell fallback or clients/web/README.md, which lives inside the static root)
      // and must never return repo-root files or relay/Cargo.toml.
      for (const p of ['/..%2f..%2fREADME.md', '/..%2f..%2frelay%2fCargo.toml', '/%2e%2e/%2e%2e/README.md', '/..%5c..%5cREADME.md', '/%2e%2e/%2e%2e/relay/Cargo.toml']) {
        const r = await get(p);
        const body = await r.text();
        const isShell = body.includes('./app.js') && body.includes('manifest.webmanifest');
        const isWebReadme = body.startsWith('# RD 控制端 PWA');
        assert.ok(r.status === 404 || r.status === 400 || (r.status === 200 && (isShell || isWebReadme)), `${p} → ${r.status} with unexpected body (len=${body.length})`);
        assert.ok(!body.includes('# 远程桌面 MVP（Remote Desktop MVP）'), `${p} leaked repo-root README.md`);
        assert.ok(!body.includes('name = "relay"') && !body.includes('[workspace]'), `${p} leaked relay/Cargo.toml`);
      }

      // 7) healthz stays JSON
      const hz = await get('/healthz');
      assert.equal(hz.status, 200);
      assert.equal((await hz.json()).proto, 1);
    },
  },
];
