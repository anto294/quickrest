# Network and HTTPS

Who can reach the page, under which names, with which certificate, how to put QuickRest behind a
reverse proxy, and how it gets out through a proxy. All of this is set in `/etc/quickrest/env` (or
the container's environment) and takes effect at the next restart.

## The port

| Variable | Default | Meaning |
|---|---|---|
| `WEBUI_PORT` | `28470` | the port of the page and the API |
| `WEBUI_HOST` | `0.0.0.0` | the address the gateway listens on; `127.0.0.1` behind a reverse proxy on the same machine |

One port answers both HTTPS and plain HTTP: the gateway looks at the first byte of each
connection. With `FORCE_HTTPS=true`, as a new install has it, plain HTTP is moved to HTTPS
(except `/healthz`).

## Who may connect: WEBUI_ALLOW

By default only these networks reach the port; any other address is closed before a byte is
read:

```
127.0.0.0/8  10.0.0.0/8  172.16.0.0/12  192.168.0.0/16  169.254.0.0/16  100.64.0.0/10
::1/128  fc00::/7  fe80::/10
```

(loopback, private networks, link-local, carrier-grade NAT as used by Tailscale and other
VPNs, unique local IPv6).

```ini
WEBUI_ALLOW=192.168.1.0/24                 # this LAN only
WEBUI_ALLOW=private 2a02:1234:5678::/64    # the private networks, and a global IPv6 LAN
WEBUI_ALLOW=all                            # anyone: only behind a firewall or a proxy that filters
```

A value that is not valid falls back to the private networks, and the log says so. Each
address may open a limited number of connections, and slow clients are cut off.

## Which names: WEBUI_HOSTS

A browser may reach the page by an IP address, `localhost`, a name without a dot, or a name of
the LAN: `.local`, `.lan`, `.home.arpa`, `.internal`, `.localdomain`, `.fritz.box`, `.home`,
`.ts.net`. Any other name is refused: an Internet name can be pointed at your server by anyone
(DNS rebinding), and a page of theirs would then talk to QuickRest from the browser of someone
on your LAN.

Name the others in `WEBUI_HOSTS`, separated by spaces or commas; `*.example.com` allows every
name under it:

```ini
WEBUI_HOSTS=backup.example.com
```

## HTTPS

| Variable | Default | Meaning |
|---|---|---|
| `ENABLE_TLS` | `true` | HTTPS on the port |
| `TLS_CERT`, `TLS_KEY` | unset | your certificate (full chain) and key, PEM |
| `FORCE_HTTPS` | `false`; `true` in the env file and the compose file of a new install | plain HTTP gets a page that moves the browser to HTTPS, and no login or API call is taken over it |

`FORCE_HTTPS=true` is written in the env file of the packages and in the compose file, so a new
install takes no login over plain HTTP: `http://` gets a page that sends the browser to the
same address over `https://`, and the API answers 403 `https_required`. Without the line (an
install from before 0.3.3 keeps its own env file) plain HTTP is served, with a warning on the
login page: add `FORCE_HTTPS=true` and restart. It has no effect with `ENABLE_TLS=false`.

Without `TLS_CERT` and `TLS_KEY`, a self-signed certificate is made at the first start (in
`web/tls/` of the configuration folder) and kept. Browsers warn about it until you trust it.

To use your own certificate (from your CA, or Let's Encrypt through another tool):

```ini
TLS_CERT=/etc/quickrest/tls/cert.pem
TLS_KEY=/etc/quickrest/tls/key.pem
```

The files may stay root's alone: at each start the core copies them to `web-tls/` of the
configuration folder, readable by the gateway's group only. Restart after renewing them (a
Let's Encrypt deploy hook can run `systemctl restart quickrest`).

TLS is rustls only, TLS 1.2 and 1.3, with post-quantum key exchange where the browser offers it.

## Behind a reverse proxy

A reverse proxy (nginx, Caddy, Traefik, HAProxy) can give QuickRest a public name with a
certificate of its own. Three things matter:

1. **Trust the proxy**, so that the allowed networks, the limit of wrong logins and the audit
   see each person's address and not the proxy's: `WEBUI_TRUSTED_PROXIES` names the proxy's
   addresses or networks. For a request from one of them, the client is the last address in
   `X-Forwarded-For` that is not a trusted proxy's (a client cannot write its own). Without it
   the header is ignored and everybody shares the proxy's address and its limit of wrong
   logins.
2. **Pass the Host header** as the browser sent it, and add the name to `WEBUI_HOSTS`: changes
   are refused when the browser's `Origin` does not match the `Host` QuickRest sees.
3. **Tell it the scheme**: `X-Forwarded-Proto: https`, so the session cookie is marked Secure.
   A proxy that speaks plain HTTP to QuickRest needs it to get in at all with
   `FORCE_HTTPS=true`: without the header every page is one that says so.

Also set the redirect URL of [single sign-on](people-and-sign-in.md#single-sign-on-openid-connect)
to the address people open.

### nginx

```nginx
server {
    listen 443 ssl;
    server_name backup.example.com;
    # ssl_certificate …; ssl_certificate_key …;
    client_max_body_size 64m;

    location / {
        proxy_pass https://127.0.0.1:28470;
        proxy_ssl_verify off;            # quickrest's self-signed certificate, on this machine
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_read_timeout 1h;           # long downloads of folders
        proxy_buffering off;
        proxy_http_version 1.1;          # by itself from nginx 1.29.7 on
    }
}
```

```ini
# /etc/quickrest/env
WEBUI_HOST=127.0.0.1
WEBUI_TRUSTED_PROXIES=127.0.0.1
WEBUI_HOSTS=backup.example.com
```

Up to version 1.29.6 nginx speaks HTTP/1.0 with who is behind it, unless it is told otherwise. A folder that
is [downloaded at once](../guide/restore.md#download-at-once-or-prepared-first), and is cut off because QuickRest
was restarted, would then look whole in the browser.

### Caddy

```caddyfile
backup.example.com {
    reverse_proxy https://127.0.0.1:28470 {
        transport http {
            tls_insecure_skip_verify
        }
    }
}
```

Caddy passes `Host`, `X-Forwarded-For` and `X-Forwarded-Proto` by itself. Same environment as
for nginx.

### Traefik or a proxy in another container

Set `WEBUI_TRUSTED_PROXIES` to the proxy's Docker network (for example `172.18.0.0/16`), and
`WEBUI_HOSTS` to the public name. With rootless Docker or Docker Desktop every client has the
address of Docker's gateway: limit the published port to one address, or use a firewall.

> [!WARNING]
> QuickRest has not been audited: do not expose it to the Internet. If people need it from outside, prefer
> a VPN (WireGuard, Tailscale: their addresses are already allowed) to a public proxy.

## Getting out through a proxy

Where a machine reaches the Internet only through a proxy, say which one, with the names that
every program uses:

```ini
# /etc/quickrest/env
HTTPS_PROXY=http://proxy.example.com:3128
HTTP_PROXY=http://proxy.example.com:3128
NO_PROXY=nas.lan,.example.lan,10.0.0.0/8
```

`HTTPS_PROXY` is for the servers whose address starts with `https://`, `HTTP_PROXY` for those with
`http://`, and `NO_PROXY` names those that are reached straight. **Settings → System** (in advanced mode) and
`sudo quickrest system` say what is in force, and `sudo quickrest check-update` tries it.

**What goes through it**: the storages that are spoken to over HTTP (a REST server, WebDAV, S3 and the
other clouds), the notifications and the health checks, the search for new releases and an update from
the page, single sign-on, Vault. **What does not**: SFTP and FTP storages, which have a proxy of their
own among their options (`http_proxy`, `socks_proxy`), email, the audit to syslog, Wake-on-LAN.

- **The servers of your network** are asked of the proxy too, unless `NO_PROXY` names them. With commas
  between them: `nas.lan` is that name and those under it, `.example.lan` only those under it,
  `nas.lan:8000` that port alone, `10.0.0.7` and `10.0.0.0/8` the servers **that are written by their
  address** (a name is not looked up to see where it leads), `*` every one. This machine is always
  reached straight.
- **A login** goes in the address: `http://user:password@proxy.example.com:3128`, with `%40` for a `@`,
  `%3A` for a `:`, `%2F` for a `/` and `%25` for a `%`. The file is root's, and QuickRest shows the login
  nowhere.
- **The kinds of proxy** are `http://`, `https://` (the same, spoken to over TLS) and `socks5://`.
- **A proxy that opens the encrypted connections** to look into them signs them with an authority of the
  company's, which the machine has to trust: on Debian a `.crt` file in `/usr/local/share/ca-certificates`,
  then `sudo update-ca-certificates`, and a restart of QuickRest. In a container, mount the
  `/etc/ssl/certs/ca-certificates.crt` of such a machine over the one of the image, read only.
- **An address that is none** stops the service, and `journalctl -u quickrest` says which variable it is:
  whoever sets a proxy does not want the servers reached straight in its place.

The names in small letters (`https_proxy`) are read where those in capitals are not set. Docker gives
these variables to every new container by itself, when a proxy is set for its client
(`~/.docker/config.json`).

## Health check of the service

`GET /healthz` answers `ok` without a login, over HTTP or HTTPS, for a load balancer or a
container health check. The image has one of its own: `docker ps` says `healthy` while QuickRest answers, and
`unhealthy` when for three minutes it did not. On the machine `sudo quickrest health` says the same.
