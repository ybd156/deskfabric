// Runtime capability detection for the iOS/Safari PWA controller.
// Everything here is read-only feature sniffing: no dependency on UA-specific
// behavior except for labels shown in the capability report.

const SAFARI_ONLY_RE = /^((?!chrome|android|crios|fxios|edg|opr|samsungbrowser).)*safari/i;

export function detectFeatures(win = window) {
  const nav = win.navigator || {};
  const ua = nav.userAgent || '';
  const doc = win.document;
  const docEl = doc.documentElement;
  const touchPoints = nav.maxTouchPoints || 0;
  const iPadOS = /Macintosh/.test(ua) && touchPoints > 1;
  const isIOS = /iPad|iPhone|iPod/.test(ua) || iPadOS;
  const isAndroid = /Android/i.test(ua);
  const isChromeIOS = /CriOS/i.test(ua);
  const isFirefoxIOS = /FxiOS/i.test(ua);
  const isSafari = SAFARI_ONLY_RE.test(ua) && !isChromeIOS && !isFirefoxIOS;
  const mq = (q) => (typeof win.matchMedia === 'function' ? win.matchMedia(q) : { matches: false });
  const standalone =
    nav.standalone === true ||
    mq('(display-mode: standalone)').matches ||
    mq('(display-mode: fullscreen)').matches ||
    mq('(display-mode: minimal-ui)').matches ||
    false;

  return {
    userAgent: ua,
    platform: nav.platform || '',
    isIOS,
    isIPadOS: iPadOS,
    isAndroid,
    isSafari,
    isChromeIOS,
    isFirefoxIOS,
    standalone,
    displayMode: mq('(display-mode: standalone)').matches
      ? 'standalone'
      : mq('(display-mode: fullscreen)').matches
        ? 'fullscreen'
        : mq('(display-mode: minimal-ui)').matches
          ? 'minimal-ui'
          : 'browser',

    // Transport
    isSecureContext: win.isSecureContext === true,
    hasWebSocket: typeof win.WebSocket === 'function',
    hasBroadcastChannel: typeof win.BroadcastChannel === 'function',

    // Rendering
    hasBlob: typeof win.Blob === 'function',
    hasCreateImageBitmap: typeof win.createImageBitmap === 'function',
    hasImageDecode: (() => {
      try {
        return typeof new win.Image().decode === 'function';
      } catch {
        return false;
      }
    })(),
    hasOffscreenCanvas: typeof win.OffscreenCanvas === 'function',
    hasResizeObserver: typeof win.ResizeObserver === 'function',
    hasVibrationApi: typeof nav.vibrate === 'function',

    // Input
    hasPointerEvent: 'PointerEvent' in win,
    hasTouch: 'ontouchstart' in win || touchPoints > 0,
    maxTouchPoints: touchPoints,
    pointerCoarse: mq('(pointer: coarse)').matches,
    pointerFine: mq('(pointer: fine)').matches,
    hoverHover: mq('(hover: hover)').matches,
    hasVisualViewport: !!win.visualViewport,
    hasKeyboardLock: !!(nav.keyboard && typeof nav.keyboard.lock === 'function'),
    hasGamepad: typeof nav.getGamepads === 'function',

    // Screen / lifecycle
    hasRequestFullscreen:
      typeof docEl.requestFullscreen === 'function' ||
      typeof docEl.webkitRequestFullscreen === 'function',
    fullscreenEnabled: doc.fullscreenEnabled === true || doc.webkitFullscreenEnabled === true,
    hasWakeLock: !!(nav.wakeLock && typeof nav.wakeLock.request === 'function'),
    hasServiceWorker: !!(nav.serviceWorker && typeof nav.serviceWorker.register === 'function'),
    hasClipboard: !!(nav.clipboard && typeof nav.clipboard.readText === 'function'),
    hasShare: typeof nav.share === 'function',

    dpr: win.devicePixelRatio || 1,
    screen: {
      width: (win.screen && win.screen.width) || 0,
      height: (win.screen && win.screen.height) || 0,
    },
    viewport: {
      width: win.innerWidth || 0,
      height: win.innerHeight || 0,
    },
  };
}

/** Reads CSS env(safe-area-inset-*) through a hidden probe element. */
export function readSafeAreaInsets(doc = document) {
  const probe = doc.createElement('div');
  // Individual CSSOM property assignments (not cssText / setAttribute('style'))
  // so the strict `style-src 'self'` CSP never treats this as inline style.
  probe.style.position = 'fixed';
  probe.style.left = '0';
  probe.style.top = '0';
  probe.style.width = '0';
  probe.style.height = '0';
  probe.style.visibility = 'hidden';
  probe.style.pointerEvents = 'none';
  probe.style.paddingTop = 'env(safe-area-inset-top, 0px)';
  probe.style.paddingRight = 'env(safe-area-inset-right, 0px)';
  probe.style.paddingBottom = 'env(safe-area-inset-bottom, 0px)';
  probe.style.paddingLeft = 'env(safe-area-inset-left, 0px)';
  doc.body.appendChild(probe);
  const cs = getComputedStyle(probe);
  const px = (v) => Math.round(parseFloat(v) || 0);
  const out = {
    top: px(cs.paddingTop),
    right: px(cs.paddingRight),
    bottom: px(cs.paddingBottom),
    left: px(cs.paddingLeft),
  };
  probe.remove();
  return out;
}

/**
 * The bits of runtime state that can be probed once the page is alive.
 * Used by the capability report; never throws.
 */
export async function probeRuntime(features = detectFeatures()) {
  const out = {
    websocket: 'untested',
    createImageBitmap: 'untested',
    imageDecode: 'untested',
    fullscreen: 'untested',
    wakeLock: 'untested',
    serviceWorker: 'untested',
  };

  out.websocket = features.hasWebSocket ? 'available' : 'missing';
  out.createImageBitmap = await testCreateImageBitmap();
  out.imageDecode = await testImageDecode();

  try {
    out.fullscreen = getFullscreenSupport(features);
  } catch {
    out.fullscreen = 'unknown';
  }

  out.wakeLock = features.hasWakeLock ? 'available (granted on request)' : 'missing';

  if (!features.hasServiceWorker) out.serviceWorker = 'missing';
  else if (!window.isSecureContext && !/^(localhost|127\.0\.0\.1)$/.test(location.hostname))
    out.serviceWorker = 'requires HTTPS';
  else out.serviceWorker = 'available';

  return out;
}

export function getFullscreenSupport(features) {
  const docEl = document.documentElement;
  if (typeof docEl.requestFullscreen === 'function') {
    return doc.fullscreenEnabled === false ? 'present but disabled' : 'standard requestFullscreen';
  }
  if (typeof docEl.webkitRequestFullscreen === 'function') {
    return doc.webkitFullscreenEnabled === false ? 'webkit present but disabled' : 'webkitRequestFullscreen';
  }
  return 'missing (iPhone Safari has no element fullscreen; use PWA standalone)';
}

/** Asynchronous probe: can this browser decode a tiny JPEG via createImageBitmap? */
export async function testCreateImageBitmap() {
  if (typeof createImageBitmap !== 'function') return 'missing';
  try {
    const c = document.createElement('canvas');
    c.width = 8;
    c.height = 8;
    const ctx = c.getContext('2d');
    ctx.fillStyle = '#f00';
    ctx.fillRect(0, 0, 8, 8);
    const blob = await new Promise((res) => c.toBlob(res, 'image/jpeg', 0.8));
    if (!blob) return 'failed (canvas.toBlob unavailable)';
    const bmp = await createImageBitmap(blob);
    const ok = bmp.width === 8 && bmp.height === 8;
    bmp.close?.();
    return ok ? 'ok' : 'failed (wrong dimensions)';
  } catch (err) {
    return 'failed: ' + (err && err.message ? err.message : String(err));
  }
}

/** Asynchronous probe: <img> + blob: URL + img.decode() path. */
export async function testImageDecode() {
  try {
    const c = document.createElement('canvas');
    c.width = 8;
    c.height = 8;
    const ctx = c.getContext('2d');
    ctx.fillStyle = '#0f0';
    ctx.fillRect(0, 0, 8, 8);
    const blob = await new Promise((res) => c.toBlob(res, 'image/jpeg', 0.8));
    if (!blob) return 'failed (canvas.toBlob unavailable)';
    const url = URL.createObjectURL(blob);
    try {
      const img = new Image();
      img.src = url;
      if (typeof img.decode === 'function') await img.decode();
      else
        await new Promise((res, rej) => {
          img.onload = res;
          img.onerror = () => rej(new Error('decode error'));
        });
      return img.naturalWidth === 8 ? 'ok' : 'failed (wrong dimensions)';
    } finally {
      URL.revokeObjectURL(url);
    }
  } catch (err) {
    return 'failed: ' + (err && err.message ? err.message : String(err));
  }
}

/**
 * Rows for the in-page capability panel.
 * `state` is 'ok' | 'warn' | 'missing' | 'info' and only drives the colour dot.
 */
export function buildCapabilityRows(features, runtime) {
  const row = (label, value, state = 'info') => ({ label, value: String(value), state });
  const fromRuntime = (label, value) =>
    row(label, value, /^ok|available/.test(value) ? 'ok' : /missing/.test(value) ? 'missing' : 'warn');

  const rows = [
    row('运行环境', describeEnv(features)),
    row('显示模式', features.displayMode + (features.standalone ? '（已安装/独立窗口）' : '（浏览器标签页）')),
    row(
      '安全上下文',
      features.isSecureContext ? '是（HTTPS/localhost）' : '否 → wss/Service Worker 不可用',
      features.isSecureContext ? 'ok' : 'missing',
    ),
    row('WebSocket', features.hasWebSocket ? '可用' : '缺失', features.hasWebSocket ? 'ok' : 'missing'),
    row('Blob', features.hasBlob ? '可用' : '缺失', features.hasBlob ? 'ok' : 'missing'),
    fromRuntime('createImageBitmap', runtime.createImageBitmap),
    fromRuntime('img.decode()', runtime.imageDecode),
    row('PointerEvent', features.hasPointerEvent ? '可用' : '缺失（仅鼠标/触摸回退）', features.hasPointerEvent ? 'ok' : 'warn'),
    row('触摸点', `${features.maxTouchPoints}（coarse=${features.pointerCoarse}, hover=${features.hoverHover}）`),
    fromRuntime('元素全屏 API', runtime.fullscreen),
    fromRuntime('Screen Wake Lock', runtime.wakeLock),
    row('VisualViewport', features.hasVisualViewport ? '可用' : '缺失', features.hasVisualViewport ? 'ok' : 'warn'),
    row('Keyboard Lock', features.hasKeyboardLock ? '可用' : '缺失（软键盘/快捷键受系统拦截）', features.hasKeyboardLock ? 'ok' : 'warn'),
    fromRuntime('Service Worker', runtime.serviceWorker),
    row('Web Share', features.hasShare ? '可用' : '缺失', features.hasShare ? 'ok' : 'info'),
    row('剪贴板读取', features.hasClipboard ? '可用（需用户手势）' : '缺失', features.hasClipboard ? 'ok' : 'info'),
    row('设备像素比', String(features.dpr)),
    row('视口 / 屏幕', `${features.viewport.width}×${features.viewport.height} / ${features.screen.width}×${features.screen.height}`),
    row('安全区 inset', (() => {
      try {
        const i = readSafeAreaInsets();
        return `上 ${i.top} · 右 ${i.right} · 下 ${i.bottom} · 左 ${i.left}`;
      } catch {
        return '不可读';
      }
    })()),
  ];
  return rows;
}

function describeEnv(f) {
  if (f.isIOS) {
    const browser = f.isChromeIOS ? 'Chrome iOS (WebKit)' : f.isFirefoxIOS ? 'Firefox iOS (WebKit)' : f.isSafari ? 'Safari iOS' : 'iOS WebKit';
    return (f.isIPadOS ? 'iPadOS' : 'iOS') + ' · ' + browser;
  }
  if (f.isAndroid) return 'Android · ' + (f.isSafari ? 'Safari' : 'Chrome/WebView');
  if (/Edg\//.test(f.userAgent)) return '桌面 · Edge';
  if (/Firefox\//.test(f.userAgent)) return '桌面 · Firefox';
  if (/Chrome\//.test(f.userAgent) && !f.isSafari) return '桌面 · Chrome';
  if (f.isSafari) return '桌面 · Safari';
  return '其他浏览器';
}

/** Fullscreen helpers with the WebKit fallback. Returns 'native' | 'none'. */
export async function requestAppFullscreen(el = document.documentElement) {
  try {
    if (typeof el.requestFullscreen === 'function') {
      await el.requestFullscreen({ navigationUI: 'hide' });
      return 'native';
    }
    if (typeof el.webkitRequestFullscreen === 'function') {
      el.webkitRequestFullscreen();
      return 'native';
    }
  } catch {
    // iPhone Safari rejects requestFullscreen on non-video elements; let the
    // caller fall back to a PWA standalone window or a "distraction-free" CSS mode.
  }
  return 'none';
}

export async function exitAppFullscreen() {
  try {
    if (document.fullscreenElement && document.exitFullscreen) await document.exitFullscreen();
    else if (document.webkitFullscreenElement && document.webkitExitFullscreen) document.webkitExitFullscreen();
  } catch {
    /* ignore */
  }
}

export function isFullscreenNow() {
  return !!(document.fullscreenElement || document.webkitFullscreenElement);
}
