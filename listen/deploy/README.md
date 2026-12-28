# listen.sc on a server

Node 22 or later, nginx and certbot. The service has no dependencies to install.

1. Copy `src/`, `home/` (the homepage) and `package.json` to `/opt/listen-sc`, `listen-sc.service` to
   `/etc/systemd/system/`, then `systemctl enable --now listen-sc`.
2. Point listen.sc at the server; `certbot certonly --webroot` for its certificate.
3. Install `nginx.conf` as a site; `nginx -t && systemctl reload nginx`.

An update is step 1 again with `systemctl restart listen-sc`: the homepage is read once, at start.
