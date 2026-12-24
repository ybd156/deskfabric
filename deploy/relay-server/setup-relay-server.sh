#!/usr/bin/env bash
set -euo pipefail
BASE=/opt/deskfabric-relay
cd "$BASE"
tar -xzf relay-linux.tar.gz
chmod +x "$BASE/relay"

cat > /etc/systemd/system/deskfabric-relay.service <<'EOF'
[Unit]
Description=DeskFabric relay (remote desktop signalling + relay)
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
WorkingDirectory=/opt/deskfabric-relay
Environment=RELAY_BIND=127.0.0.1
Environment=RELAY_PORT=27183
Environment=RELAY_DB_PATH=/opt/deskfabric-relay/relay.db
Environment=RELAY_PUBLIC_URL=https://relay.683868.xyz
Environment=RELAY_TRUST_PROXY=1
Environment=RELAY_STATIC_DIR=/opt/deskfabric-relay/web
Environment=RELAY_LOG_LEVEL=info
# 账号体系默认开启（RELAY_REQUIRE_ACCOUNT=1 / RELAY_ALLOW_REGISTRATION=1）。收紧时取消下一行注释并填邀请码：
# Environment=RELAY_SIGNUP_CODE=<invite-code>
# 或完全关闭自助注册：
# Environment=RELAY_ALLOW_REGISTRATION=0
ExecStart=/opt/deskfabric-relay/relay
Restart=always
RestartSec=2
LimitNOFILE=65535

[Install]
WantedBy=multi-user.target
EOF

SITE=/opt/1panel/www/sites/relay.683868.xyz
mkdir -p "$SITE/ssl" "$SITE/log" "$SITE/proxy" "$SITE/index"
if [ ! -f "$SITE/ssl/fullchain.pem" ]; then
  openssl req -x509 -newkey rsa:2048 -nodes \
    -keyout "$SITE/ssl/privkey.pem" -out "$SITE/ssl/fullchain.pem" \
    -days 90 -subj "/CN=relay.683868.xyz" \
    -addext "subjectAltName=DNS:relay.683868.xyz"
fi

cat > "$SITE/proxy/root.conf" <<'EOF'
location ^~ / {
    proxy_pass http://127.0.0.1:27183;
    proxy_set_header Host $host;
    proxy_set_header X-Real-IP $remote_addr;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection $http_connection;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_http_version 1.1;
    proxy_read_timeout 3600s;
    proxy_send_timeout 3600s;
    proxy_buffering off;
    client_max_body_size 8m;
}
EOF

cat > /opt/1panel/www/conf.d/relay.683868.xyz.conf <<'EOF'
server {
    listen 80;
    listen [::]:80;
    server_name relay.683868.xyz;
    access_log /www/sites/relay.683868.xyz/log/access.log main;
    error_log /www/sites/relay.683868.xyz/log/error.log;
    location ^~ /.well-known/acme-challenge {
        allow all;
        root /usr/share/nginx/html;
    }
    location / {
        return 301 https://$host$request_uri;
    }
}

server {
    listen 443 ssl;
    listen [::]:443 ssl;
    http2 on;
    server_name relay.683868.xyz;
    access_log /www/sites/relay.683868.xyz/log/access.log main;
    error_log /www/sites/relay.683868.xyz/log/error.log;
    ssl_certificate /www/sites/relay.683868.xyz/ssl/fullchain.pem;
    ssl_certificate_key /www/sites/relay.683868.xyz/ssl/privkey.pem;
    ssl_protocols TLSv1.3 TLSv1.2;
    ssl_ciphers ECDHE-ECDSA-AES256-GCM-SHA384:ECDHE-RSA-AES256-GCM-SHA384:ECDHE-ECDSA-CHACHA20-POLY1305:ECDHE-RSA-CHACHA20-POLY1305:ECDHE-ECDSA-AES128-GCM-SHA256:ECDHE-RSA-AES128-GCM-SHA256;
    ssl_prefer_server_ciphers off;
    ssl_session_cache shared:SSL:10m;
    ssl_session_timeout 10m;
    include /www/sites/relay.683868.xyz/proxy/*.conf;
}
EOF

systemctl daemon-reload
systemctl enable deskfabric-relay >/dev/null
systemctl restart deskfabric-relay
sleep 1
systemctl is-active deskfabric-relay
ss -ltnp | grep 27183 || true

# --- 1Panel 1PWAF：未登记的站点会被 lua 拦截为 403「网站不存在」---
# 真正的白名单是 1pwaf/data/conf/sites.json，读于 init 阶段并缓存到 shared dict，
# 因此新增站点后必须重启 OpenResty 容器（reload 不够）。
PWAF_DATA=/opt/1panel/apps/openresty/openresty/1pwaf/data
if [ -d "$PWAF_DATA" ]; then
  mkdir -p "$PWAF_DATA/sites/relay.683868.xyz/rules"
  if [ ! -f "$PWAF_DATA/sites/relay.683868.xyz/config.json" ] && [ -d "$PWAF_DATA/sites/music.683868.xyz" ]; then
    cp "$PWAF_DATA/sites/music.683868.xyz/config.json" "$PWAF_DATA/sites/relay.683868.xyz/config.json"
    # 新站点默认关闭 1PWAF 的 WAF/CC，避免误杀远程桌面长连接与 WebSocket
    sed -i 's/"state":"on"/"state":"off"/g' "$PWAF_DATA/sites/relay.683868.xyz/config.json"
  fi
  if [ -f "$PWAF_DATA/db/waf/websites.db" ]; then
    sqlite3 "$PWAF_DATA/db/waf/websites.db" \
      "INSERT INTO websites(value) SELECT 'relay.683868.xyz' WHERE NOT EXISTS (SELECT 1 FROM websites WHERE value='relay.683868.xyz');" || true
  fi
  SITES_JSON="$PWAF_DATA/conf/sites.json"
  RELAY_IN_SITES=$(python3 - "$SITES_JSON" <<'PY'
import json,sys
p=sys.argv[1]
try:
    d=json.load(open(p))
except Exception:
    d=[]
if any(s.get("key")=="relay.683868.xyz" for s in d):
    print("yes")
else:
    d.append({"key":"relay.683868.xyz","domains":["relay.683868.xyz"],"host":["relay.683868.xyz:80"]})
    json.dump(d,open(p,"w"),ensure_ascii=False)
    print("no")
PY
)
  if [ "$RELAY_IN_SITES" = "no" ]; then
    echo "1PWAF sites.json: registered relay.683868.xyz -> restarting OpenResty (brief downtime)"
    docker restart 1Panel-openresty-vb9a >/dev/null
    sleep 3
  fi
fi

docker exec 1Panel-openresty-vb9a nginx -t 2>&1 | tail -2
docker exec 1Panel-openresty-vb9a nginx -s reload
sleep 1

# --- 正式证书（acme.sh，HTTP-01 webroot）。DNS 生效后自动签发；证书失效不阻断脚本 ---
ACME=/root/.acme.sh/acme.sh
CERT_DIR=/root/.acme.sh/relay.683868.xyz_ecc
if [ -x "$ACME" ]; then
  if [ ! -f "$CERT_DIR/fullchain.cer" ]; then
    HOME=/root "$ACME" --issue -d relay.683868.xyz -w /opt/1panel/apps/openresty/openresty/root --keylength ec-256 || \
      echo "WARN: acme.sh issue failed (DNS not propagated yet?) - keeping current cert"
  fi
  if [ -f "$CERT_DIR/fullchain.cer" ] && ! grep -q ZeroSSL "$SITE/ssl/fullchain.pem" 2>/dev/null && ! openssl x509 -in "$SITE/ssl/fullchain.pem" -noout -issuer 2>/dev/null | grep -qiE 'ZeroSSL|Let.s Encrypt'; then
    HOME=/root "$ACME" --install-cert -d relay.683868.xyz --ecc \
      --fullchain-file "$SITE/ssl/fullchain.pem" --key-file "$SITE/ssl/privkey.pem" \
      --reloadcmd "docker exec 1Panel-openresty-vb9a nginx -s reload" || true
  fi
fi

echo '--- healthz via nginx ---'
curl -sk --resolve relay.683868.xyz:443:127.0.0.1 https://relay.683868.xyz/healthz -o /dev/null -w '%{http_code}\n' || true
curl -sk --resolve relay.683868.xyz:443:127.0.0.1 https://relay.683868.xyz/healthz
echo
echo '--- direct ---'
curl -s http://127.0.0.1:27183/healthz
echo
