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
docker exec 1Panel-openresty-vb9a nginx -t 2>&1 | tail -2
docker exec 1Panel-openresty-vb9a nginx -s reload
sleep 1
echo '--- healthz via nginx (self-signed) ---'
curl -sk --resolve relay.683868.xyz:443:127.0.0.1 https://relay.683868.xyz/healthz -o /dev/null -w '%{http_code}\n' || true
curl -sk --resolve relay.683868.xyz:443:127.0.0.1 https://relay.683868.xyz/healthz
echo
echo '--- direct ---'
curl -s http://127.0.0.1:27183/healthz
echo
