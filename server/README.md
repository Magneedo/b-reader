# B-Reader Server

Your books and feeds in the browser and in your reading apps, from a server of your own.

## What it is

One program with one account for everything. It keeps a library in [Calibre](https://calibre-ebook.com)'s format and feeds in [FreshRSS](https://freshrss.org)'s, so it can take over the data of [Calibre-Web](https://github.com/janeczku/calibre-web) and FreshRSS as it is, and both can take it back.

- **Library.** Search, filters, shelves, uploads, details from Google Books and Open Library, merging, and conversion to KEPUB.
- **Reading.** EPUB, KEPUB, CBZ, CBT and plain text in the browser, with highlights, notes and bookmarks; PDF and sound with the browser's own viewer and player.
- **Feeds.** Subscriptions, folders, labels, searches, full articles, and a round for new articles every hour.
- **In step.** Places, highlights, bookmarks, favourites and finished books are the same in every browser, in B-Reader's apps and, as far as it can take them, on a Kobo.

## Install

You need Rust 1.95 or later and a C compiler.

```sh
cargo build --release
```

The program is `target/release/b-reader-server`. For one that runs on any Linux of the same kind, whatever its libraries:

```sh
rustup target add x86_64-unknown-linux-musl
CC_x86_64_unknown_linux_musl=musl-gcc cargo build --release --target x86_64-unknown-linux-musl
```

This folder builds without the rest of the repository.

## Use

```sh
mkdir data
b-reader-server data 127.0.0.1:8087
```

An empty folder gets an empty library and no feeds. Open <http://127.0.0.1:8087>; the log shows a code that lets you, and nobody else, make the first account. More accounts are under Settings → Accounts.

The address can also be the path of a Unix socket. Without one the program listens on `127.0.0.1:8087`.

### The data folder

| Path | Contents |
| --- | --- |
| `library/` | The Calibre library: `metadata.db`, and a folder for each author |
| `books/` | `app.db`, as Calibre-Web keeps it: people, shelves, downloads, Kobo states, settings |
| `feeds/` | The data folder of FreshRSS |
| `server.db` | Accounts, signed-in devices, and what the devices share |
| `cache/` | Covers in smaller sizes; may be deleted at any time |

Back up everything but `cache/`, best while the program is stopped.

### Behind a web server

Put it behind a web server that speaks HTTPS. Two rules:

- Only that web server may reach the program. It believes `X-Real-IP` and `X-Forwarded-Proto`, whoever sends them.
- `Host` must arrive unchanged, or forms are refused.

For nginx:

```nginx
location / {
    proxy_pass http://127.0.0.1:8087;
    proxy_http_version 1.1;
    proxy_set_header Host $http_host;
    proxy_set_header X-Real-IP $remote_addr;
    proxy_set_header X-Forwarded-Proto $scheme;
    client_max_body_size 1g;
    proxy_request_buffering off;
    proxy_read_timeout 300s;
}
```

Kobos send and receive long headers. If syncing one ends in an error 502, add `proxy_buffer_size 128k; proxy_buffers 4 256k; proxy_busy_buffers_size 256k;`.

### As a service

With systemd, as `/etc/systemd/system/b-reader-server.service`:

```ini
[Unit]
Description=B-Reader Server
After=network-online.target
Wants=network-online.target

[Service]
ExecStart=/usr/local/bin/b-reader-server /var/lib/b-reader 127.0.0.1:8087
User=b-reader
StateDirectory=b-reader
StateDirectoryMode=0700
UMask=0077
Restart=on-failure

CapabilityBoundingSet=
LockPersonality=yes
MemoryDenyWriteExecute=yes
NoNewPrivileges=yes
PrivateDevices=yes
PrivateTmp=yes
ProtectClock=yes
ProtectControlGroups=yes
ProtectHome=yes
ProtectHostname=yes
ProtectKernelLogs=yes
ProtectKernelModules=yes
ProtectKernelTunables=yes
ProtectProc=invisible
ProtectSystem=strict
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX
RestrictNamespaces=yes
RestrictRealtime=yes
RestrictSUIDSGID=yes
SystemCallArchitectures=native
SystemCallFilter=@system-service

[Install]
WantedBy=multi-user.target
```

Then `useradd --system b-reader` and `systemctl enable --now b-reader-server`. The code for the first account is in `journalctl -u b-reader-server`.

Started as root, the program becomes the owner of the data folder before it reads anything.

### Settings from outside

| Variable | Meaning |
| --- | --- |
| `LOCAL_NETWORK` | If set, feeds and details may come from addresses in your own network. Otherwise they are refused, so that no feed can make the server look around there. |
| `KOBO_STORE` | Another address instead of Kobo's own store |

## Moving

**From Calibre-Web and FreshRSS.** Stop both. Copy, do not move:

- your Calibre library to `library/`
- Calibre-Web's configuration folder, with `app.db`, to `books/`
- FreshRSS's `data` folder to `feeds/`. Only accounts that keep their articles in SQLite, FreshRSS's default, can be taken over.

Any of the three may be missing, but not the library when `books/app.db` is there. The folder must belong to the user the program runs as.

Everybody becomes an account, with their old names and passwords. If each side has a single administrator, those two become one; join others under Settings → Accounts. Apps go on with the passwords and keys they have, as long as the address stays the same. Old addresses of pages lead to the new ones.

**What stays behind.** Sending books by mail, a library on Google Drive, signing in through LDAP, OAuth or a proxy's header, and conversions by Calibre; EPUB becomes KEPUB without it.

**Back.** Stop the program and give the folders back. Highlights, places and favourites from B-Reader stay in `server.db`, which the old programs do not know.

## Apps

| App | Address | Sign in with |
| --- | --- | --- |
| B-Reader | `https://your.server` | Name and password |
| OPDS readers | `https://your.server/opds` | Name and password |
| Google Reader apps | `https://your.server/api/greader.php` | Name and API password |
| Fever apps | `https://your.server/api/fever.php` | Name and API password |
| Kobo | From Settings → Kobo | The key in the address |

Under Settings → Devices and sign-ins, make a password for each app. You can take each back by itself.

An administrator turns Kobo sync on under Settings → Library. How apps keep places and highlights in step is in [docs/sync.md](docs/sync.md).

## Layout

| Path | Contents |
| --- | --- |
| `src/main.rs`, `src/http.rs` | Where requests go, and the web server |
| `src/accounts.rs`, `src/sync.rs` | Accounts, sessions, and what devices share |
| `src/web.rs`, `src/web/` | The frame of every page; styles, scripts and icons |
| `src/books/` | The library, the reader, OPDS and Kobo |
| `src/feeds/` | Feeds, articles, and the interfaces for apps |
| `docs/` | The sync interface |

## License

GNU Affero General Public License, version 3 or later; see [LICENSE](LICENSE). Settings → About lists everything built in. Calibre, Calibre-Web, FreshRSS and Kobo belong to their owners, who have nothing to do with this program.
