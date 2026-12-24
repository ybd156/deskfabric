// Pure helpers for the "我的设备" (my devices) list: normalize, merge, sort,
// source badges and platform labels. Safe to import from Node tests.

export const PLATFORM_META = Object.freeze({
  windows: Object.freeze({ label: 'Windows', glyph: '⊞' }),
  android: Object.freeze({ label: 'Android', glyph: '▣' }),
  android_tv: Object.freeze({ label: 'Android TV', glyph: '▭' }),
  ios: Object.freeze({ label: 'iOS', glyph: '◎' }),
  web: Object.freeze({ label: 'Web', glyph: '◍' }),
});

export function platformMeta(platform) {
  const key = typeof platform === 'string' ? platform.toLowerCase() : '';
  if (PLATFORM_META[key]) return PLATFORM_META[key];
  return Object.freeze({ label: platform ? String(platform) : '未知设备', glyph: '▢' });
}

export function deviceSourceBadge(source) {
  if (source === 'account') return Object.freeze({ key: 'account', label: '同账号', className: 'badge-account' });
  return Object.freeze({ key: 'pairing', label: '已配对', className: 'badge-pairing' });
}

/** Normalize one raw host entry (controller/pairings response item). */
export function normalizeDevice(raw) {
  const source = raw && raw.source === 'account' ? 'account' : 'pairing';
  const pairedAt = raw && typeof raw.paired_at === 'number' && Number.isFinite(raw.paired_at) ? raw.paired_at : null;
  const platform = raw && typeof raw.platform === 'string' ? raw.platform : '';
  return {
    device_id: raw && typeof raw.device_id === 'string' ? raw.device_id : '',
    name: raw && typeof raw.name === 'string' && raw.name ? raw.name : '未命名主机',
    platform,
    platform_label: platformMeta(platform).label,
    platform_glyph: platformMeta(platform).glyph,
    paired_at: pairedAt,
    online: !!(raw && raw.online === true),
    source,
    badge: deviceSourceBadge(source),
  };
}

const SOURCE_ORDER = Object.freeze({ pairing: 0, account: 1 });

/**
 * Merge + dedupe + sort devices. Duplicate device ids keep one row,
 * preferring the explicit "pairing" source (it can be unpaired).
 * Sort: online first, then paired before account, then by name.
 */
export function formatDeviceList(hosts) {
  const byId = new Map();
  for (const raw of Array.isArray(hosts) ? hosts : []) {
    const d = normalizeDevice(raw);
    if (!d.device_id) continue;
    const prev = byId.get(d.device_id);
    if (!prev) {
      byId.set(d.device_id, d);
      continue;
    }
    // Prefer pairing source; otherwise keep the online one / newer fields.
    if (prev.source === 'account' && d.source === 'pairing') byId.set(d.device_id, d);
    else if (prev.source === d.source && d.online && !prev.online) byId.set(d.device_id, { ...d, paired_at: d.paired_at ?? prev.paired_at });
  }
  return [...byId.values()].sort((a, b) => {
    if (a.online !== b.online) return a.online ? -1 : 1;
    if (a.source !== b.source) return SOURCE_ORDER[a.source] - SOURCE_ORDER[b.source];
    const byName = a.name.localeCompare(b.name, 'zh-CN');
    if (byName !== 0) return byName;
    return a.device_id.localeCompare(b.device_id);
  });
}

/** Secondary line under the device name. */
export function deviceStatusText(device) {
  if (!device) return '';
  if (!device.online) return '离线 · 暂时无法连接';
  return device.source === 'account' ? '在线 · 点击即可连接（同账号）' : '在线 · 点击即可连接';
}

/** Whether the row can be clicked to connect right now. */
export function canConnectDevice(device) {
  return !!(device && device.online === true && device.device_id);
}

/** Whether "解除配对" applies (same-account devices are not unpaired). */
export function canUnpairDevice(device) {
  return !!(device && device.source === 'pairing' && device.device_id);
}
