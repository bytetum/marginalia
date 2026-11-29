# Marginalia

A personal Readwise-like library. Save articles, highlight passages, discuss the library with an agent, have it
analyse an article or write a brief (steered by a one-line direction), and keep those products. Everything is reachable
over REST and over MCP, so external agent harnesses (opencode, Codex, Hermes) can use the library too.

## Architecture

Ports and adapters in one Rust crate (library plus the `marginalia` binary). `service::App` holds every use case;
the access layers (`api.rs` REST, `mcp.rs` MCP, `main.rs` CLI) are thin callers of it. `App` uses `extract.rs`
(Firecrawl or a local Readability port), `agent.rs` (the built-in tool-calling loop against any OpenAI-compatible API)
and two ports from `repo.rs`: `Repo` (embedded SurrealDB 3 in `surreal.rs`, an in-memory reference in `mem.rs`) and
`BlobStore` (content-addressed raw pages in `blob.rs`). Search is keyword full-text (BM25). See `DESIGN.md`.

## Build and run

The toolchain pinned in `rust-toolchain.toml` (Rust 1.99.1) is required: the nixpkgs `rustc` cannot compile
SurrealDB's AVX-512 intrinsics. On NixOS go through the flake (below) or `nix-shell` (rustup based).

```sh
nix-shell --run 'cargo build --release'     # target/release/marginalia
nix-shell --run 'cargo test'
nix-shell --run 'cargo run -- serve'
```

Elsewhere, `rustup` picks the pinned toolchain by itself, and you need `cmake` and a C compiler for the build scripts.

## Nix

`flake.nix` builds the app with the toolchain from `rust-toolchain.toml` (via `oxalica/rust-overlay`), so no rustup is
needed. Systems: x86_64-linux, aarch64-linux, aarch64-darwin, x86_64-darwin (only x86_64-linux has been built and tested so far).

```sh
nix build                         # ./result/bin/marginalia; runs the test suite (no network needed)
nix run . -- serve                # run it
nix run . -- --help
nix develop                       # shell with the pinned toolchain, clippy, rustfmt, rust-analyzer, cmake
nix flake check                   # builds the package with tests enabled
```

The package's main program is `marginalia`. A service manager runs it as `marginalia serve` with `HOST` and `PORT` set
(the app binds `$HOST:$PORT`), secrets as files (`MARGINALIA_TOKEN_FILE`, `LLM_API_KEY_FILE`, `FIRECRAWL_API_KEY_FILE`)
and `MARGINALIA_DATA` pointing at a state directory. Logs go to stderr, SIGTERM stops it cleanly, and `GET /health`
answers without a token. HTTPS fetches need a CA bundle (`/etc/ssl/certs` on NixOS, or `SSL_CERT_FILE`).

## Configuration

Environment variables, or a `.env` file in the current directory (real variables win). See `.env.example` and
`deploy/env.example`.

| Variable | Default | Meaning |
| --- | --- | --- |
| `MARGINALIA_DATA` (`--data-dir`) | `./data` | `db/` is SurrealDB, `blobs/` raw pages |
| `MARGINALIA_BIND` (`serve --bind`) | none | listen address of `serve`, e.g. `100.103.153.13:7878`; wins over `HOST`/`PORT` |
| `MARGINALIA_SOCKET` (`serve --socket`) | none | listen on this Unix socket instead of TCP (see Tailscale login); an error together with `MARGINALIA_BIND`, and `HOST`/`PORT` are then ignored |
| `HOST` | `127.0.0.1` | listen host, used when `MARGINALIA_BIND` is not set and `HOST` or `PORT` is |
| `PORT` | `7878` | listen port, same rule |
| `MARGINALIA_TOKEN` (`serve --token`) | none | bearer token for REST and `/mcp`; unset means no auth |
| `MARGINALIA_TOKEN_FILE` | none | path of a file holding the token (trailing newline dropped); not together with `MARGINALIA_TOKEN` |
| `MARGINALIA_TAILSCALE_LOGINS` (`serve --tailscale-login`, repeatable) | none | comma-separated Tailscale logins (e.g. `bytetum@github`) whose devices need no token; honoured on a Unix socket only |
| `MARGINALIA_KB_URL` (`serve --kb-url`) | none | kb page (`kb ui`) shown in a panel beside the reader, e.g. `https://kb.example.ts.net`; empty means no panel, an invalid URL stops the start (see Web page) |
| `MARGINALIA_URL` | none | full base URL of the server (e.g. `https://marginalia-bytetum.taild98079.ts.net`); read by the deploy scripts (`marginalia-backup.sh`, `marginalia-kb-sync.py`), wins over `MARGINALIA_BIND` there. The server itself ignores it |
| `LLM_BASE_URL` | `https://api.deepseek.com` | OpenAI-compatible chat API |
| `LLM_MODEL` | `deepseek-chat` | model name sent to that API |
| `LLM_API_KEY` | none | without it the built-in agent is off (chat, analyse, brief answer 503) |
| `LLM_API_KEY_FILE` | none | path of a file holding the key; not together with `LLM_API_KEY` |
| `FIRECRAWL_API_KEY` | none | optional; otherwise pages are extracted locally |
| `FIRECRAWL_API_KEY_FILE` | none | path of a file holding the key; not together with `FIRECRAWL_API_KEY` |

Listen address precedence: `--bind` / `MARGINALIA_BIND`, then `$HOST:$PORT` (either may be missing), then `127.0.0.1:7878`.
Setting both a variable and its `_FILE` twin, or pointing a `_FILE` at an empty or missing file, stops the start with an error.

The embedded database admits one process at a time: do not run `marginalia mcp` or the CLI against a data directory
while `marginalia serve` is using it.

## CLI

```
marginalia [--data-dir DIR] serve [--bind ADDR | --socket PATH] [--token TOKEN] [--tailscale-login LOGIN]...
                                                                 REST + MCP (/mcp) on one listener (stops on Ctrl-C or SIGTERM)
marginalia mcp                                                   MCP over stdio (logs go to stderr)
marginalia add <url>                                             save an article
marginalia chat                                                  REPL: /add /list /analyse <id> [direction] /brief [direction] /new /quit
marginalia brief [direction...]                                  write and save a brief
marginalia import <file.json>                                    restore a snapshot into an empty library (offline, see Backup & restore)
```

`serve` warns loudly if it binds a non-loopback address without a token. With `--socket` it removes a stale socket file
at that path first (refusing anything that is not a socket, or a socket another process still accepts on) and removes it again on a clean stop. On a stop signal it finishes in-flight requests and
closes lingering MCP event streams after 5 seconds.

## REST

JSON in and out. With a token set, send `Authorization: Bearer <token>` on everything except `GET /health`, the web
web files (everything embedded from `web/`, such as `/`, `/app.js`, `/app.css` and `/vendor/...`; they hold no data) and `GET /save` (see Quick save). On a Unix socket, a trusted
`Tailscale-User-Login` header works instead of the token (see Tailscale login).
Errors are `{"error": "..."}`: 400 invalid input, 401 auth, 404 not found, 502 upstream (fetch or LLM), 503 no LLM, 500 storage.

| Method and path | Body / query | Result |
| --- | --- | --- |
| `GET /health` | | `{ok, llm}` |
| `GET /articles` | `limit` (50), `offset` (0) | article summaries (`kind` `web`/`book`, `author`, `progress`), newest first |
| `POST /articles` | `{url}` (fetch) or `{url, title, markdown}` | 201, the article |
| `GET /articles/{id}` | | article with Markdown body |
| `DELETE /articles/{id}` | | 204 (also removes its highlights and reading progress) |
| `POST /books` | raw EPUB bytes, `Content-Type: application/epub+zip` (or `application/octet-stream`), optional `X-Filename` (URL-encoded) | 201 with the book's article summary; the same bytes again: 200 with the existing one; not an EPUB: 400. Body limit 200 MiB on this route only (see Books) |
| `GET /articles/{id}/file` | | the stored EPUB (`application/epub+zip`, cached for a year since it is content-addressed); 404 if the article has no EPUB |
| `GET /articles/{id}/progress` | | the reading position `{article_id, position, fraction, updated_at}`, or `null` before the first update |
| `PUT /articles/{id}/progress` | `{position, fraction}` (`position` is an EPUB CFI; `fraction` is clamped to 0..1) | the saved progress; 404 for an unknown article |
| `GET /articles/{id}/html` | | the article Markdown as sanitised HTML (a fragment, `text/html`) |
| `GET /articles/{id}/highlights` | | highlights |
| `POST /articles/{id}/highlights` | `{text, note?, anchor?, location?}` (`anchor` is an EPUB CFI, `location` a chapter label; books only) | 201, the highlight |
| `GET /highlights` | | all highlights |
| `GET /search` | `q`, `limit` (10) | hits with snippets |
| `POST /chat` | `{session_id?, message}` | `{session_id, reply}` |
| `DELETE /chat/{session_id}` | | 204, forgets the conversation |
| `POST /articles/{id}/analyse` | `{direction?}` (body optional) | the saved synthesis |
| `POST /briefs` | `{direction?}` (body optional) | the saved synthesis |
| `GET /syntheses` | `kind` (analysis or brief), `limit` (20) | syntheses, newest first |
| `GET /syntheses/{id}` | | one synthesis |
| `GET /syntheses/{id}/html` | | the synthesis body as sanitised HTML |
| `GET /me` | | `{"auth": "token" \| "tailscale" \| "none", "login": string or null, "kb_url": string or null}`: how this request was authorised, and the kb panel's URL (see Web page) |
| `GET /save` | `url`, `token` (query only here; not needed with a trusted Tailscale login) | saves the page, then 303 to `/#/a/<id>` (see Quick save) |
| `GET /export` | | whole-library snapshot `{version, exported_at, articles, highlights, syntheses, progress}` (see Backup & restore) |

## Tailscale login (no token on your own devices)

Behind `tailscale serve` (for example a Tailscale Service that proxies HTTPS to the backend), tailscaled adds
`Tailscale-User-Login: <login>` (say `bytetum@github`) to requests from personal, untagged devices, and strips any copy the
client sent. It adds nothing for tagged devices (servers), which keep using the bearer token. To let your own devices in
with no token, run the backend on a Unix socket and name the login:

```sh
marginalia serve --socket "$XDG_RUNTIME_DIR/marginalia/m.sock" --tailscale-login bytetum@github   # with MARGINALIA_TOKEN set
```

A request is accepted when it has the right bearer token, or (socket only) a `Tailscale-User-Login` equal to one of the
logins (ASCII case-insensitive, trimmed, exactly one header). With no token configured the server stays open as before.

Why only on a socket: the header is just text, so it proves nothing unless the sender cannot be anyone but tailscaled.
Put the socket in a directory with mode 0700: only the owner and root (tailscaled runs as root) can open it, so no other
account on a shared host can forge the header, while programs on the server (the backup and kb-sync scripts, MCP
clients) use the token over the HTTPS URL like any tagged device. Over TCP any local account could connect to
`127.0.0.1` and send the header, so `serve` ignores `--tailscale-login` there and says so at startup. One more guard: a
state-changing request (POST, DELETE) authorised only by the login is refused with 403 when the browser marks it
cross-site (`Sec-Fetch-Site`), because unlike a bearer token the login is sent automatically; the app's own origins are
exempt. `GET /save?url=` is a plain link and stays open to the login, so a hostile page could make your browser save an
article; it cannot read anything.

## Books (EPUB)

A book is an article with `kind: "book"`, so the library list, search, highlights, MCP, export and kb sync treat it like
any other article. Upload one with `POST /books` (the web page and the app do this); from a shell:

```sh
curl -H "Authorization: Bearer $MARGINALIA_TOKEN" -H "Content-Type: application/epub+zip" \
     -H "X-Filename: My%20Book.epub" --data-binary @my-book.epub http://<bind>/books
```

- The server unzips the EPUB in Rust (no external tools): container.xml, then the OPF for title (`dc:title`), author
  (`dc:creator`) and the spine. Each linear spine document becomes Markdown through the same converter as web pages, with
  images dropped, and every section starts with `## <chapter title>` (from the EPUB3 nav or the NCX, else its first
  heading). That text is the article body, so search and the agent can read the book.
- The original file is kept in the blob store as `<sha256>.epub` and served at `GET /articles/{id}/file` for the reader.
  The article's `url` is `urn:sha256:<hex of the file>`, so uploading the same file twice does nothing the second time.
- Limits: 200 MiB upload, at most 512 MiB unpacked and 20,000 entries (zip bombs are refused), 64 MiB per entry. DRM-protected
  EPUBs, fixed-layout/image-only books and non-EPUB formats have no readable text and are rejected with 400.
- Reading progress (`GET`/`PUT /articles/{id}/progress`) is stored on the server so every device resumes at the same place;
  highlights in a book carry an `anchor` (EPUB CFI) so the reader can repaint them. Deleting a book removes its highlights
  and progress; the blob stays (blobs are immutable and shared).
- MCP `get_article` returns a book 40,000 characters at a time (`offset`, `max_chars`, answered with `total_chars` and
  `next_offset`); web articles still come back whole.

## Web page

`http://<bind>/` serves a small page from the same server: library (save box, search, article list), reader
(highlights marked in the text; select text and tap Highlight, with an optional note), and syntheses. Plain JS and CSS
embedded from `web/`, no build step, nothing loaded from other hosts (but kb, in the kb panel, if you set one). On first visit it asks `GET /me` without a token: if the
server recognises the device (see Tailscale login) it opens straight away and sends no `Authorization` header; otherwise it
asks for the token and keeps it in the browser's localStorage. A 401 sends you back to that prompt. There is no HTTPS, so there is no service worker or
PWA install: use it as a normal page (on a phone, "Add to Home Screen" gives a plain shortcut).

Markdown is rendered on the server (`src/render.rs`, `pulldown-cmark`): raw HTML in an article is shown as text, links
open in a new tab with `rel="noopener noreferrer"`, and links that are not http, https or mailto lose their `href`.
Maths is kept as TeX in the Markdown (`$tex$` inline, `$$tex$$` on its own line) and shown as MathML, which the server
makes from the TeX (`src/math.rs`, `pulldown-latex`): no script, and no markup taken from the article. When a page is
saved, its formulas are found in whichever form the page carries them: raw TeX for MathJax or KaTeX (`$..$`, `\(..\)`,
`$$..$$`, `\[..\]`), an image of the formula with the TeX in its `alt`, `<math>` with a TeX annotation, or
`<script type="math/tex">`. A dollar sign that is not maths is stored as `\$`. An article saved before this keeps its
old text until its URL is saved again. The pictures of a saved page stay as Markdown images (`![alt](https://...)`)
and the reader loads them from their own site, without a referrer; an inline `data:` image and a 1 pixel tracker are
left out. A book's text carries no pictures (the book reader shows them from the EPUB).
The static files (anything under `web/`, embedded in the binary and served publicly at its path, GET only) ship a
Content-Security-Policy that allows only the page's own script (`script-src 'self'`: no inline script, no `blob:`, so script inside
an EPUB cannot run). Styles, images and fonts are opened up (inline and `blob:` styles, `data:`/`blob:`/http(s) images)
because the reader renders each book section in a `blob:` iframe that inherits the policy. The desktop/mobile app's
`tauri.conf.json` must carry the same policy.

### kb panel

With `serve --kb-url <url>` (or `MARGINALIA_KB_URL`) the page shows your kb (the knowledge-base web app) in a panel
beside the reader, framed the way the bb IDE frames kb beside a thread: a toolbar button opens and closes it, it is a
resizable side panel on a wide screen and a full-screen overlay on a phone. The URL must be http(s) with a host name or
IPv4 address (a CSP cannot name an IPv6 address), and no query, fragment or credentials; a path is kept, so kb may sit
behind a prefix. An invalid URL stops `serve` with an error.

Framing needs both sides to agree:

- Marginalia adds kb's origin to the static files' `frame-src` (`'self' blob: <kb origin>`), and reports the URL to the
  signed-in page as `kb_url` in `GET /me` (null when unset).
- kb sends `frame-ancestors`, so it must be started with Marginalia's origin, the one in the browser's address bar:
  `kb ui --embed-origin https://marginalia-bytetum.taild98079.ts.net`. Without it the panel stays blank.

"Show in kb" in an article's header (shown once the article has a highlight) opens the panel at the node
`mg-a-<article id>`, which the kb sync creates (see Highlights in kb), at most 15 minutes after the first highlight.
The panel is browser-only: the Tauri app hides it, because its `tauri://` origin is not one kb lets frame it.

## App (Android, iOS, macOS, Windows, Linux)

`app/` is a Tauri 2 client for the same server: the web page above in a native shell, with the access token in the
system keychain and "Share to Marginalia" on iOS and Android. It is a separate Cargo package (not part of the server
build). The page is the files in `web/`, shared, not copied; in the app they call the server at the URL entered on the
first-run screen. The server allows the app's origins (`tauri://localhost`, `http(s)://tauri.localhost`) through CORS and
nobody else's. Releases carry the builds; how they are made, signed and installed is in `app/README.md`.

## Quick save

`GET /save?url=<url>&token=<token>` saves the page and redirects (303) to the reader. It exists because bookmarklets and
share sheets cannot set headers. It is the only route that takes the token in the query string, it is always checked when
a token is configured (constant-time compare), and the response never repeats it. Errors come back as a small HTML page.

Anything that opens such a URL leaves the token in that device's browser history and in the bookmark. Fine for a
personal Tailscale-only service; rotate `MARGINALIA_TOKEN` if a device is lost.

- **Desktop bookmarklet.** Make a bookmark whose URL is (replace `TOKEN`):
  ```
  javascript:location='https://marginalia-bytetum.taild98079.ts.net/save?url='+encodeURIComponent(location.href)+'&token=TOKEN'
  ```
  The token is stored in the browser's bookmarks (and synced with them, if you sync).
- **iOS Shortcut** (no token in any URL). New shortcut, enable "Show in Share Sheet", accept URLs. Actions:
  1. Get Contents of URL: `https://marginalia-bytetum.taild98079.ts.net/articles`, Method POST, Request Body JSON with a field `url`
     set to the Shortcut Input, header `Authorization` = `Bearer TOKEN`.
  2. Show Result (or Show Notification).

  Saving fetches and cleans the page, so allow a few seconds. The shortcut keeps the token inside the shortcut.
  On devices signed in to Tailscale as the owner (with `--tailscale-login`), the shortcuts can drop the `Authorization`
  header, and the bookmarklet can drop `&token=TOKEN` at the cost of one tap: a bookmarklet runs on the page you are
  reading, so its request is cross-site, and a cross-site `/save` let in by the login alone only shows a **Save**
  button (otherwise any page you open could save URLs through your browser). Keep the token in the bookmarklet to save
  at once.
- **Android.** Install the HTTP Shortcuts app: create a shortcut with POST `https://marginalia-bytetum.taild98079.ts.net/articles`,
  JSON body `{"url": "<shared text>"}` (insert the app's shared-text variable), header `Authorization: Bearer TOKEN`, and enable it as a
  share target. Or use the bookmarklet above in a browser that allows `javascript:` bookmarks (Firefox does; Chrome
  only from the address bar).

## MCP

Tools (`list_articles` shows each item's `kind` and `author`; `get_article` pages through books): `list_articles`, `get_article`, `search`, `list_highlights`, `add_highlight`, `save_url`, `save_markdown`,
`list_syntheses`, `get_synthesis`, `save_synthesis`, `analyse_article`, `write_brief`. Read and add only, no deletes.
Failures come back as tool errors.

- HTTP: `http://<bind>/mcp` (streamable HTTP) with header `Authorization: Bearer <token>`.
- stdio: command `marginalia`, args `["mcp"]`.

`skills/marginalia/SKILL.md` teaches a harness how to use the tools (search, read, cite, store products) and has
example client configs. Copy it into the harness's skills directory.

## Releases

`.github/workflows/release.yml` tests, builds and smoke-tests every pull request (nothing is published from a PR) and
publishes from `main` and from tags. The binary is a fully static `x86_64-unknown-linux-musl` build, so a Nix package can
unpack the tarball and use it as is, with no `autoPatchelfHook`. On musl SurrealDB's jemalloc allocator replaces musl's
slow malloc (the `allocator` feature, enabled for musl only in `Cargo.toml`).

- **Nightly:** every push to `main` (and a manual run of the workflow on `main`) publishes a prerelease
  `v<next patch>-nightly.<UTC commit time YYYYMMDDHHMMSS>`, e.g. `v0.1.1-nightly.20261030120000` for Cargo version
  0.1.0. It is skipped if that release already exists. Nightlies are prereleases, so GitHub's "latest" stays the last stable release.
- **Stable:** push a tag `vX.Y.Z` (it must equal the version in `Cargo.toml`) to publish release `vX.Y.Z`. A tag with a
  suffix, such as `v1.0.0-rc.1`, is published as a prerelease.
- **Version:** `marginalia --version` prints the release version (baked in at build time through `MARGINALIA_VERSION`);
  a local build prints the Cargo version.
- **Never pruned:** every release and tag is kept on purpose.

Each release carries `marginalia-<version>-x86_64-linux.tar.gz` and `marginalia-<version>-x86_64-linux.tar.gz.sha256`
(`<version>` has no `v`):

```
marginalia-<version>/
  bin/marginalia
  README.md
  deploy/            systemd units, backup and kb-sync scripts, env.example
```

The same workflow builds the app (`app/`): after the server tarball is published, the `publish-app` job attaches
`marginalia-app-<version>-android-arm64.apk` (signed with the release key from the repository secrets),
`-windows-x64-setup.exe`, `-macos-arm64.dmg`, `-linux-x86_64.AppImage`, `-linux-amd64.deb` and an unsigned
`-ios-unsigned.ipa`, each with a `.sha256` and an attestation, to that same release. Installing them is in `app/README.md`.

Verify a download with its checksum and its build provenance:

```sh
sha256sum -c marginalia-<version>-x86_64-linux.tar.gz.sha256
gh attestation verify marginalia-<version>-x86_64-linux.tar.gz --repo bytetum/marginalia
```

## Deploy (systemd user service)

```sh
nix-shell --run 'cargo build --release'
install -Dm755 target/release/marginalia ~/.local/bin/marginalia
install -d ~/.local/share/marginalia ~/.config/marginalia ~/.config/systemd/user
install -m600 deploy/env.example ~/.config/marginalia/env      # then edit: set MARGINALIA_TOKEN and LLM_API_KEY
install -m644 deploy/marginalia.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now marginalia
journalctl --user -u marginalia -f
```

Data lands in `~/.local/share/marginalia/data` (the unit's working directory plus `./data`). Lingering must be enabled
(`loginctl enable-linger $USER`) for the service to run without a login session.

## Backup & restore

`GET /export` returns the whole library as one JSON document that does not depend on SurrealDB, so it serves both
nightly backups and a later move to another database engine:

```json
{ "version": 1, "exported_at": "...", "articles": [...], "highlights": [...], "syntheses": [...], "progress": [...] }
```

Rows keep their ids and timestamps. Blobs are not inlined: an article only carries its `blob_key` (for a book, the EPUB itself).
Exports made before books existed still import: the new fields default (`kind` "web", no author, anchors or progress). The blob files are
immutable and content-addressed, so a backup just copies them. The usage log and chat sessions are not part of the
snapshot. The export is read through the ordinary `Repo` methods and is not a transaction, which is fine for a nightly job.
There is no REST import; restoring is a CLI action on a stopped server.

### Nightly backup (systemd user timer)

`deploy/marginalia-backup.sh` fetches `/export` (it reads `MARGINALIA_URL` or else `MARGINALIA_BIND`, and `MARGINALIA_TOKEN`, from the environment
or `~/.config/marginalia/env`), refuses an empty or invalid result, and writes
`~/.local/share/marginalia/backups/<YYYY-MM-DD>/library.json` plus a hard-linked copy of `data/blobs` in that directory's
`blobs/`. It keeps the newest 14 dated directories. Running it twice on the same day replaces that day's backup.

```sh
install -Dm755 deploy/marginalia-backup.sh ~/.local/bin/marginalia-backup
install -m644 deploy/marginalia-backup.service deploy/marginalia-backup.timer ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now marginalia-backup.timer      # 03:30 daily, up to 10 minutes late; catches up after downtime
systemctl --user start marginalia-backup.service            # run one now
```

Hard links share storage with the live `data/blobs`; that is safe because blobs are never modified. They are not a
second copy against disk failure, so also sync `~/.local/share/marginalia/backups` somewhere else (another machine,
restic, rclone). Override locations with `MARGINALIA_DATA` (default `~/.local/share/marginalia/data`) and
`MARGINALIA_BACKUP_DIR`.

### Restore

`marginalia import` opens the data directory directly, so `serve` must be stopped (it holds the database lock), and it
only restores into an empty library: it refuses a non-empty one and writes nothing.

```sh
B=~/.local/share/marginalia/backups/2026-10-26                 # the backup to restore
D=~/.local/share/marginalia/data
systemctl --user stop marginalia
mv "$D/db" "$D/db.old-$(date +%F)"                              # keep the old database aside, do not delete it yet
marginalia --data-dir "$D" import "$B/library.json"             # creates a fresh db/ and loads the snapshot
mkdir -p "$D/blobs" && cp -an "$B/blobs/." "$D/blobs/"          # blobs are content-addressed: existing files are never replaced
systemctl --user start marginalia
curl -s -H "Authorization: Bearer $MARGINALIA_TOKEN" http://$MARGINALIA_BIND/articles | head -c 300   # spot check
```

If the import fails, nothing was written: fix the cause (or move `db/` aside again) and re-run. The environment
variable `MARGINALIA_DATA` can stand in for `--data-dir`.

## Off-site copy (pulled by a Mac)

Nightly backups stay on shared-server; a Mac on the tailnet pulls them hourly while awake (`deploy/mac/`).
No SSH key is needed: the tailnet policy gives bytetum's devices Tailscale SSH to shared-server as `bytetum` in "accept"
mode (no browser check), so the unattended pull works. Test: `ssh -o BatchMode=yes bytetum@shared-server true`.

```sh
# on the Mac, from a checkout of this repo (or copy the two files over)
install -m 755 deploy/mac/marginalia-pull.sh ~/.local/bin/marginalia-pull
cp deploy/mac/com.bytetum.marginalia-pull.plist ~/Library/LaunchAgents/
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.bytetum.marginalia-pull.plist
cat ~/Backups/marginalia/.last-pull   # time of the last successful pull; log in /tmp/marginalia-pull.log
```

## Highlights in kb

`deploy/marginalia-kb-sync.py` copies highlights into the kb home store every 15 minutes
(`marginalia-kb-sync.timer`): a `Marginalia highlights` node, one `#article` node per highlighted article (fields `url`,
`reader`), and one `#highlight` node per highlight under it (fields `url`, `reader`, `note`, `highlighted`). Node ids come from Marginalia
ids (`mg-a-…`, `mg-h-…`), so it only ever adds: never duplicates, edits or deletes. Copied ids are remembered in
`~/.local/state/marginalia/kb-synced.txt`; anything you move, edit or delete in kb stays that way.

```sh
install -m 755 deploy/marginalia-kb-sync.py ~/.local/bin/marginalia-kb-sync
cp deploy/marginalia-kb-sync.{service,timer} ~/.config/systemd/user/
systemctl --user daemon-reload && systemctl --user enable --now marginalia-kb-sync.timer
journalctl --user -u marginalia-kb-sync -n 5   # "+N articles, +N highlights"
```

## License

Copyright © 2026 bytetum. All rights reserved: the source is public to read, but no licence is granted to copy,
modify or redistribute it. Bundled third-party files keep their own licenses, listed next to them: foliate-js (MIT) and zip.js (BSD-3-Clause) in
`web/vendor/foliate-js/`, Literata (SIL OFL 1.1) in `web/vendor/fonts/literata/`.
