# LibriSync Server

A self-hosted, Sonarr/Radarr-style service that keeps a local, DRM-free copy of every
audiobook you have bought on **Audible**, **Libro.fm** and **Chirp**, plus any
public-domain **LibriVox** books you put on its shelf.

- Syncs each account's library daily and downloads new purchases automatically.
- Back-fills the books you already own **slowly**, so it doesn't trip Audible's licence throttle.
- Writes one chaptered M4B per book, or one MP3 per chapter, in an Audiobookshelf-friendly
  layout with cover and metadata sidecars.
- Web UI covering the library, the download queue and history, missing books, accounts,
  settings, notifications and system status. There is also a REST API with an API key,
  plus webhook, Apprise and Audiobookshelf hooks.

It shares its Rust core with the [LibriSync](../README.md) Android app.

![LibriSync Server library view](docs/library.png)

## Quick start

**New to Docker?** Follow the step-by-step [Getting started guide](GETTING_STARTED.md) instead.

No prebuilt image is published; you build it from this repository. Docker builds for
whatever architecture it runs on (amd64 or arm64).

```bash
git clone https://github.com/Promises/LibriSync.git && cd LibriSync
docker build -f server/Dockerfile -t librisync-server .
```

Then run it, e.g. with compose (`server/docker-compose.example.yml` builds the image itself):

```yaml
services:
  librisync:
    image: librisync-server
    environment:
      - PUID=1000
      - PGID=1000
      - TZ=Etc/UTC
    volumes:
      - ./config:/config
      - /path/to/audiobooks:/audiobooks
    ports:
      - "8383:8383"
    restart: unless-stopped
```

Open `http://<host>:8383` and create the admin user. The setup page asks for a
**setup code**: the server prints it to its log at start-up while no user exists
(`docker logs librisync`, a line like `this one-time setup code: ABCD-EFGH-JKMN-PQRS`), so
nobody else who can reach a fresh server can claim it. Then **Accounts → Add account**.

**`/config` holds your store credentials** (the Audible device registration, the
Libro.fm and Chirp tokens), so treat it as a secret and back it up. Point
Audiobookshelf's library at the same folder you mount as `/audiobooks`.

## Signing in

| Store | How |
|---|---|
| Audible (Amazon account) | **Sign in with a code.** The server shows a 5-letter code; enter it at `amazon.<tld>/code` on any device. Password, 2-step verification and CAPTCHAs all happen on Amazon's own page, so the server never sees your password. It registers its own device, separate from your phone. |
| Audible (older Audible-only account) | **Sign in through the browser.** Open the link, sign in, then paste the final "page not found" URL back. |
| Libro.fm, Chirp | Email and password. Chirp accounts that use Google or Apple sign-in have no password and can't be added. |
| LibriVox | Nothing to sign in to: LibriVox books are public domain and free. **Add account → LibriVox** adds a LibriVox shelf and opens **Library → Add LibriVox books**, where you search the catalogue or paste a list of ids or links (`817`, `https://librivox.org/the-time-machine-by-hg-wells/`, `https://archive.org/details/…`). Books on the shelf download in the background, or right away if you tick "Download right away". |

## How downloads are paced

Audible refuses licences ("CustomerThrottled") to accounts that request too many, and
the lockout can last days. Nobody outside Audible knows the real limit, so these
defaults are deliberately conservative and every number can be changed under
**Settings → Audible pacing**:

- at most **20 licence requests per account in any 24 hours**
- **20–60 minutes** between licence requests, at random
- at most one licence request per account at a time
- on a throttle refusal: **no requests for that account for 24 hours**, doubling on each
  further refusal (up to 7 days), then a single probe request
- new purchases go ahead of the back-fill; the back-fill can be limited to a nightly
  window

Libro.fm and Chirp have no such limit; their downloads are limited only by the download
concurrency setting. LibriVox downloads come from archive.org, a volunteer-run service, so
they run **one at a time** whatever the concurrency setting says.

## Configuration

| Env | Default | |
|---|---|---|
| `PUID` / `PGID` | `1000` | user the service runs as (it can also run with `--user`) |
| `UMASK` | `022` | |
| `TZ` | `Etc/UTC` | used for the back-fill window |
| `LIBRISYNC_PORT` | `8383` | |
| `LIBRISYNC_BIND` | `0.0.0.0` | |
| `LIBRISYNC_CONFIG_DIR` | `/config` | databases, logs, scratch space for downloads in progress |
| `LIBRISYNC_LIBRARY_DIR` | `/audiobooks` | finished books |
| `LIBRISYNC_LOG` | from the UI | e.g. `debug`; overrides the UI's log level |
| `LIBRISYNC_URL_BASE` | — | serve everything under a sub-path, e.g. `/librisync` (see [Behind nginx](#behind-nginx)) |
| `LIBRISYNC_TRUSTED_PROXIES` | — | comma-separated IPs/CIDRs of your reverse proxy; only these may set `X-Forwarded-*` |
| `LIBRISYNC_APPLICATION_URL` | — | the public URL; overrides **Settings → General → External URL** |
| `LIBRISYNC_LOCKDOWN` | `false` | `true`: only a signed-in admin in the web UI may change anything; the API key and paired phones can browse, download and get books onto the server, nothing else. For a demo / review instance — see below |
| `LIBRISYNC_LIBRIVOX_SEED` | — | LibriVox books to put on the shelf at start-up: ids or links separated by commas or newlines, or `@/path/to/file` with one per line (`#` starts a comment). See [A separate demo / review instance](#a-separate-demo--review-instance) |

Everything else (folder template, output format, schedules, pacing, the external URL)
lives in the UI.

**Folder template tokens:** `{author}`, `{authors}`, `{title}`, `{subtitle}`, `{series}`,
`{seriesSequence}`, `{year}`, `{narrator}`, `{asin}`, `{provider}`.

## Behind nginx

LibriSync can sit on the public internet behind a reverse proxy, at the root of a domain or
under a sub-path such as `https://example.com/librisync`. Put it behind HTTPS: phones send
their access token with every request.

**Under a sub-path.** Set the URL base and pass the prefix through **unchanged** (no
trailing slash after the upstream in `proxy_pass`, so nginx doesn't strip it):

```nginx
location /librisync/ {
    proxy_pass http://librisync:8383;
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_set_header X-Forwarded-Host $host;
    proxy_buffering off;          # the UI's live event stream (/librisync/api/v1/events)
    proxy_read_timeout 1h;        # …stays open; this covers it, no separate location needed
    client_max_body_size 1m;
}
```

```yaml
    environment:
      - LIBRISYNC_URL_BASE=/librisync
      - LIBRISYNC_TRUSTED_PROXIES=172.16.0.0/12   # the address nginx connects from
```

Everything is then under `/librisync/`: the web UI, `/librisync/api/v1/…`, the event stream
and `/librisync/ping` (the `healthcheck` subcommand uses the base too). Other paths answer
`404`. If nginx listens on a non-standard port (`https://example.com:8443`), use
`$http_host` instead of `$host` in both headers so the port is kept.

**At the root of a (sub)domain**, e.g. `https://books.example.com`: the same block as
`location / { … }`, without `LIBRISYNC_URL_BASE`.

**`LIBRISYNC_TRUSTED_PROXIES`** — set it to the address nginx connects from (its container's
address or Docker network, `127.0.0.1` if nginx runs on the host). Only requests from those
addresses may set the client address (`X-Forwarded-For` / `X-Real-IP`), HTTPS
(`X-Forwarded-Proto`) and host (`X-Forwarded-Host`); from anyone else these headers are
ignored, because any client can send them. Without it, every visitor appears to come from
nginx, so the sign-in limits below would apply to all of them together, the session cookie
isn't marked `Secure`, and links are built from `Host`. The server logs a warning (naming
the address to trust) the first time a proxy's headers are ignored.

**External URL** (Settings → General) — the address phones and links use to reach this
server, e.g. `https://example.com/librisync`. It goes into the pairing QR code and the
`applicationUrl` of webhooks. (Phones download from the address they paired with: their
file URLs are relative to it.) Left empty, the server works
it out from each request (trusted forwarded headers, else `Host`, plus the URL base) and
the pairing panel uses the browser's address. `LIBRISYNC_APPLICATION_URL`, when set,
overrides the setting (the field then shows it read-only); an invalid one is ignored with a
warning in the log, not a failed start.

**Failed sign-ins** are limited per client address: after 5 failures within an hour each
further attempt has to wait (1 s, doubling to 60 s), and 20 lock the address out for 15
minutes (`429` with `Retry-After`). API keys, device tokens, pairing codes and the setup
code are limited the same way, each separately. A user name under attack from many
addresses slows down only the addresses that have failed for it, so it can't be used to
lock you out. The limits are in memory and reset on restart; for longer bans, use fail2ban.

**fail2ban.** Failures are logged at WARN in a fixed form, with the client address last:

```
Failed login for user 'admin' from 203.0.113.9
Invalid API key from 203.0.113.9
Invalid device token from 203.0.113.9
Invalid pairing code from 203.0.113.9
Invalid setup code from 203.0.113.9
```

`/etc/fail2ban/filter.d/librisync.conf`:

```ini
[Definition]
failregex = ^.*\bWARN\b.*: (?:Failed login for user '[^']*'|Invalid (?:API key|device token|pairing code|setup code)) from <HOST>\s*$
ignoreregex =
```

`/etc/fail2ban/jail.d/librisync.local` (log files are `/config/logs/librisync.YYYY-MM-DD.log`
inside the container — point `logpath` at your mounted config folder):

```ini
[librisync]
enabled  = true
filter   = librisync
logpath  = /srv/librisync/config/logs/librisync.*.log
maxretry = 10
findtime = 1h
bantime  = 1d
# If nginx itself runs in Docker, add: chain = DOCKER-USER (bans must hit forwarded traffic).
```

fail2ban expands the `logpath` glob when it starts, and a new file begins each day: reload
the jail daily (`fail2ban-client reload librisync`, e.g. from cron), or ship the
container's stdout to journald and use `backend = systemd` instead. The address in the log
is the real client only when `LIBRISYNC_TRUSTED_PROXIES` is set.

## A separate demo / review instance

A second instance with only public-domain LibriVox books is handy for showing LibriSync to
someone (a Google Play reviewer, for instance) without handing over your own library or
any store credentials. Run it as its own service with **its own config and library
volumes** (never share `/config` between instances: it holds the databases and your store
credentials), its own port and its own URL base:

```yaml
services:
  librisync:
    # … your normal instance, unchanged …

  librisync-review:
    image: librisync-server
    container_name: librisync-review
    environment:
      - PUID=1000
      - PGID=1000
      - TZ=Etc/UTC
      - LIBRISYNC_URL_BASE=/librisync-review
      - LIBRISYNC_LIBRIVOX_SEED=@/config/seed.txt
      # The API key you hand out can then only pair phones and browse/download:
      - LIBRISYNC_LOCKDOWN=true
      # Behind your reverse proxy, as for the main instance:
      # - LIBRISYNC_TRUSTED_PROXIES=172.16.0.0/12
    volumes:
      - ./review/config:/config
      - ./review/audiobooks:/audiobooks
    ports:
      - "8384:8383"
    restart: unless-stopped
```

Put the book list in `./review/config/seed.txt`;
[`docs/librivox-seed-example.txt`](docs/librivox-seed-example.txt) has twelve well-known
titles, short ones first. On every start the server creates the LibriVox shelf if it is
missing and adds any seed book that isn't on it yet (books already there aren't fetched
again; a book that can't be found is logged and skipped, it never stops the server). With
back-fill on (the default) the books then download one at a time, so the instance shows
finished books within minutes. Removing a seed book from the shelf lasts only until the
next restart, unless you also take it out of `seed.txt`.

Then:

1. Open `http://<host>:8384/librisync-review/` (or the address behind your proxy), read the
   setup code from `docker logs librisync-review` and create the admin user.
2. Copy the **API key** from **Settings → General**. With `LIBRISYNC_LOCKDOWN=true` that
   key can pair phones, browse the library, download books and get books onto the server —
   but not sign in stores, change settings, add notifications, read the logs or touch the
   LibriVox shelf. Those stay with you, signed in to the web UI. It also can't force a
   download past an account's cooldown, queue more than 20 books per request, see other
   paired devices, or learn the admin user name. Pairing with the key stops at 50 paired
   devices (`409 too_many_devices`); revoke old ones to make room. Without lockdown the API
   key is a full admin key: don't give it out.
3. Give the reviewer the server address and the API key. In the app they choose
   **Settings → Connect to LibriSync Server → Use the API key**; the phone pairs and gets
   its own device token (the app doesn't keep the key). Or send one link that shows a
   pairing QR code to scan with the app's **Scan QR code**:
   `https://<host>/librisync-review/api/v1/devices/pairing/qr?apikey=<key>` — each time it
   is opened it shows a fresh code, valid for 10 minutes. (A key in a URL ends up in
   browser history and proxy logs; on a locked-down demo that only exposes pairing and
   browsing, and you rotate the key after the review anyway.)
4. After the review, **regenerate the API key** (Settings → General) and remove the
   reviewer's phone under **Settings → Devices**: a paired phone has its own token, which
   a new API key doesn't revoke.

The store integrations are all still there: Accounts → Add account lists Audible, Libro.fm
and Chirp next to LibriVox. The demo simply has none signed in.

## API

Send the API key (shown under **Settings → General**) as `X-Api-Key` or `?apikey=`.
`GET /ping` (under the URL base, if one is set) needs no key and is used by the Docker
health check. The full contract is
in [API.md](API.md); the design and its reasoning are in [DESIGN.md](DESIGN.md).

## Building

```bash
# Image (from the repository root; the server depends on native/rust-core)
docker build -f server/Dockerfile -t librisync-server .

# Local development
cd server/web && npm ci && npm run dev     # UI on :5173, proxies /api to :8383
cd server && cargo run                     # needs ffmpeg ≥ 4.4 with libmp3lame on PATH
                                           # set LIBRISYNC_CONFIG_DIR / LIBRISYNC_LIBRARY_DIR
                                           # to writable folders
```

## Not supported (yet)

Audible's Widevine/xHE-AAC and Dolby Atmos editions; multiple users; Postgres.
