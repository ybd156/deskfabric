// Pure formatting helpers for the admin view (#viewAdmin). Safe in Node.

const pad2 = (n) => String(n).padStart(2, '0');

/** Format an ISO string or unix timestamp (seconds or ms) as YYYY-MM-DD HH:mm. */
export function formatAdminTime(value) {
  if (value === null || value === undefined || value === '') return '—';
  let d;
  if (typeof value === 'number' && Number.isFinite(value)) {
    d = new Date(value < 1e12 ? value * 1000 : value);
  } else {
    d = new Date(value);
  }
  if (!Number.isFinite(d.getTime())) return String(value);
  return `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())} ${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
}

export function formatOverview(o = {}) {
  const n = (v) => (typeof v === 'number' && Number.isFinite(v) ? v : 0);
  return [
    { key: 'users', label: '用户', value: n(o.users) },
    { key: 'devices', label: '设备', value: n(o.devices) },
    { key: 'online_devices', label: '在线设备', value: n(o.online_devices) },
    { key: 'controllers', label: '控制端', value: n(o.controllers) },
    { key: 'active_sessions', label: '活跃会话', value: n(o.active_sessions) },
  ];
}

export function adminRoleLabel(role) {
  return role === 'admin' ? '管理员' : '用户';
}

/** Decorate a raw admin user row for rendering. */
export function formatAdminUser(u, currentUserId = '') {
  const disabled = u && u.disabled === true;
  const isSelf = !!(u && currentUserId && u.user_id === currentUserId);
  return {
    user_id: u && typeof u.user_id === 'string' ? u.user_id : '',
    username: u && typeof u.username === 'string' ? u.username : '',
    role: u && typeof u.role === 'string' ? u.role : 'user',
    role_label: adminRoleLabel(u && u.role),
    disabled,
    status_label: disabled ? '已禁用' : '正常',
    created_at: u && u.created_at !== undefined ? u.created_at : null,
    created_label: formatAdminTime(u && u.created_at),
    devices: typeof (u && u.devices) === 'number' ? u.devices : 0,
    controllers: typeof (u && u.controllers) === 'number' ? u.controllers : 0,
    is_self: isSelf,
    can_toggle: !isSelf,
    can_delete: !isSelf,
  };
}

export function formatAdminUserList(users, currentUserId = '') {
  const list = Array.isArray(users) ? users : [];
  return list.filter((u) => u && typeof u.user_id === 'string').map((u) => formatAdminUser(u, currentUserId));
}

/** Decorate a raw admin device row for rendering. */
export function formatAdminDevice(d, currentUserId = '') {
  const online = !!(d && d.online === true);
  const ownerName = d && typeof d.owner_username === 'string' && d.owner_username ? d.owner_username : '';
  const ownerId = d && typeof d.owner_user_id === 'string' && d.owner_user_id ? d.owner_user_id : '';
  return {
    device_id: d && typeof d.device_id === 'string' ? d.device_id : '',
    name: d && typeof d.name === 'string' && d.name ? d.name : '未命名设备',
    platform: d && typeof d.platform === 'string' ? d.platform : '',
    client_version: d && typeof d.client_version === 'string' ? d.client_version : '',
    version_label: d && typeof d.client_version === 'string' && d.client_version ? d.client_version : '—',
    online,
    status_label: online ? '在线' : '离线',
    owner_user_id: ownerId || null,
    owner_username: ownerName || null,
    owner_label: ownerName || (ownerId ? ownerId : '未绑定'),
    owner_is_self: !!(ownerId && currentUserId && ownerId === currentUserId),
    last_seen_label: formatAdminTime(d && d.last_seen_at),
    created_label: formatAdminTime(d && d.created_at),
  };
}

export function formatAdminDeviceList(devices, currentUserId = '') {
  const list = Array.isArray(devices) ? devices : [];
  return list
    .filter((d) => d && typeof d.device_id === 'string')
    .map((d) => formatAdminDevice(d, currentUserId))
    .sort((a, b) => {
      if (a.online !== b.online) return a.online ? -1 : 1;
      return a.name.localeCompare(b.name, 'zh-CN') || a.device_id.localeCompare(b.device_id);
    });
}

/** Inline error text for admin operations: "{code}: {message}". */
export function formatAdminError(err) {
  if (!err) return { code: 'UNKNOWN', message: '操作失败' };
  const code = typeof err.code === 'string' && err.code ? err.code : 'UNKNOWN';
  const detail = typeof err.detail === 'string' && err.detail ? err.detail : '';
  const message = detail || (typeof err.message === 'string' && err.message ? err.message : '操作失败');
  return { code, message };
}
