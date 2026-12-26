# PotatoLog

Web-based structured log viewer. Parses CORE.OUT (tilde-delimited) and reu.out (SQL trace) formats, displays all original columns, and provides per-column filters with pagination.

## Features

- **Auto-detect** CORE.OUT (`~@_~` delimited) and reu.out (SQL trace with CONTEXT headers)
- **11 original columns**: VM, Objeto, Procedimiento, Usuario, Fecha, Thr, Texto, Fuente, Línea, Fuente C, Línea C
- **Per-column filters**: text inputs, multi-select dropdown for Usuario, date range pickers for Fecha
- **Server-side pagination** (page size via `limit`, max 200 per request) + server-side filtering (all filters applied server-side)
- **Dark/light theme** toggle with localStorage persistence
- **Column resizing** via drag handles, widths persist in localStorage
- **Compact view** for narrow windows, with an all-columns switch and an indication when a hidden column has an active filter
- **Trigger toggle** — hides records whose Objeto starts with `TRIGGER`; persists across files
- **XML formatting** in CORE.OUT messages (syntax-highlighted modal)
- **SQL syntax highlighting** in reu.out messages (colored operation bars + keyword highlighting in modal)
- **JSON formatting** in any message starting with `{` or `[` (pretty-printed with syntax highlighting in modal)
- **Empty, loading and error states**: the app starts with no file loaded, shows a spinner while a query or upload is running, and reports failures explicitly; starting a new query cancels the previous in-flight request
- **Log text treated as untrusted data** — escaped before it reaches the DOM, including when it is syntax-highlighted in a modal
- **Large-file oriented**: the query path is built for high record counts; size and throughput figures are implementation-dependent and not yet re-verified
- **macOS .app bundle** (Tauri) with embedded web server — the only bundle target documented here; other platforms are unverified

## Architecture

```
┌──────────────┐     ┌──────────────┐     ┌──────────────┐
│   readers    │ ──▶ │   process    │ ──▶ │  web (warp)  │
│ (file I/O)   │     │ (filtering)  │     │   (server)   │
└──────────────┘     └──────────────┘     └──────┬───────┘
                        │                        │
                   ┌────▼────┐            ┌──────▼───────┐
                   │ filters │            │  Frontend    │
                   │ (regex) │            │ (HTML/CSS/JS)│
                   └─────────┘            └──────────────┘
                                                    │
                                           ┌────────▼───────┐
                                           │  Tauri (macOS) │
                                           │   (WebView)    │
                                           └────────────────┘
```

## Quick Start

### Desktop (macOS)

```bash
cd src-tauri && cargo tauri build --bundles "app,dmg"

# Output:
#   target/release/bundle/macos/PotatoLog.app
#   target/release/bundle/dmg/PotatoLog_0.1.0_aarch64.dmg
```

Open `PotatoLog.app` — upload a log file via the "Open file…" button.

### CLI + Web Server

```bash
# Build CLI
cargo build --release

# Run web server — loopback only (http://127.0.0.1:8000), files load via upload
./target/release/potatolog web

# Process a synthetic fixture with a view (JSON lines to stdout)
./target/release/potatolog process view_core.json tests/fixtures/sample_core.out
```

### Desktop binary only (no bundle)

```bash
cargo build --release -p potatolog-desktop
# Binary: target/release/potatolog-desktop
```

### Tests

```bash
cargo test    # unit + integration suites — confirm the test count and results locally
```

## API — expected contract

The server and the interface are being integrated; this section describes the
**expected** contract. Anything not yet confirmed is listed under
[Pending confirmation](#pending-confirmation) — treat it as provisional until the
tester reports back.

### `GET /api/query`

| Parameter | Expected behavior |
|-----------|-------------------|
| `file` | **Opaque handle** issued by the upload endpoint — never a filesystem path, never parsed by the client. Omitted ⇒ the file given on the command line (if any); otherwise the response reports `active: false` |
| `limit` | Page size; **maximum 200** per request (default 100, larger values clamped) |
| `userJson` | User filter as a JSON array of strings (strings only — typed deserialization). Bounds: raw size ≤ 16 KiB, ≤ 512 values, ≤ 1024 chars per value; a violation is rejected with `400` |
| `users=true` | Asks for the user list instead of records: the response carries `{u, ut}` — `u` = current page of user names, `ut` = total number of users, paginated with `skip`/`limit` |
| *(other params)* | Per-column filters applied server-side: `level`, `comp`, `proc`, `thread`, `msg`, `source`, `line`, `sourceC`, `lineC`, `dateFrom`, `dateTo`, `showTriggers`, `refresh`, `skip` |

Response body of a record query:

```json
{ "r": [], "t": 0, "active": true }
```

- `r` — records of the requested page. A row without a parsed message includes its original line or record in `text`.
- `t` — total number of records matching the current filters
- `active` — whether the handle is still valid; `false` (unknown, expired or
  missing) means the client must show the empty state instead of stale rows

Every record is log data and therefore untrusted: escape it before inserting it
into the page, including when syntax-highlighting it.

### `POST /api/upload`

- Query string: `?name=<file name>` — original name, used for display and format detection
- Header: `X-Potatolog-Upload: 1` — **required**; a missing header is rejected with `403`
- Body: the raw file bytes
- Response: the opaque handle to pass back as `file`

Both endpoints answer errors as JSON — `{ "error": "<message>" }` with a matching
HTTP status (`400`, `403`, `404`, `413`, `429`, `500`).

### Scope and privileges

- The server binds **loopback only** (`127.0.0.1`) and rejects requests whose
  `Host`/`Origin` do not match that local address.
- No elevated privileges: run it as a regular user.
- Upload size, quota, stored-file count and expiry limits are
  implementation-dependent constants (`src/storage.rs`, `src/query.rs`) and are
  not final until the integration is verified.

## Verification

Commands to check the build locally. They use the synthetic fixtures under
`tests/fixtures/` — never real log files:

```bash
cargo build --release     # compiles
cargo test                # unit + integration suites — confirm count and results yourself

./target/release/potatolog web    # serves http://127.0.0.1:8000 (loopback only)

# API smoke check against a synthetic fixture (server must be running):
curl -s -X POST -H 'X-Potatolog-Upload: 1' \
     --data-binary @tests/fixtures/sample_core.out \
     'http://127.0.0.1:8000/api/upload?name=sample_core.out'
curl -s 'http://127.0.0.1:8000/api/query?file=<opaque-handle>&limit=1'
```

In the browser: the page must open empty, show the spinner while a request runs,
show the empty state when nothing matches or the handle has expired, and show an
error state when a request fails; theme and column preferences must survive a
reload.

## Pending confirmation

To be settled once the interface/server integration lands and the tester reports:

- Opaque `file` handle end to end (issue → query → expiry surfaced as `active`).
- Pagination of `users=true` → `{u, ut}` (page size, ordering, stability between calls).
- Whether `userJson` and the legacy `user` CSV parameter are both kept, and which one the interface sends.
- `limit` clamped to 200 on every path (records and users) and the final default page size.
- Whether the final interface build sends `X-Potatolog-Upload: 1` on every upload.
- Upload quotas, stored-file count, TTLs and timeouts (implementation-dependent, not final).
- Date-range filtering with out-of-order timestamps (now evaluated per record; the earlier binary-search boundary that assumed newest-first dates is gone).
- Empty/loading/error states and cancellation of in-flight queries in the final interface build.
- Test count and results of `cargo test`, plus any size/throughput figures — numbers quoted earlier in this README are unverified.
- Platform support beyond macOS (bundles, paths, browser opening).

## Components

| Module | File | Description |
|--------|------|-------------|
| `lib` | `src/lib.rs` | Core types: `Record`, `Color` |
| `filters` | `src/filters.rs` | Regex view definitions, pattern matching, view DSL |
| `readers` | `src/readers.rs` | File readers: `LogFile`, `LogCoreReader`, `LogQueryReader` |
| `process` | `src/process.rs` | Filter pipeline: applies view operations to records |
| `web` | `src/web.rs` | HTTP server (warp) + embedded frontend |
| `storage` | `src/storage.rs` | Upload store: quotas, TTL, opaque handles |
| `query` | `src/query.rs` | Query engine: caching, filtering, pagination, JSON response |
| `cli` | `src/cli.rs` | CLI entry: `process` and `web` subcommands |
| `desktop` | `src-tauri/` | Tauri desktop app with embedded warp server |

## Readers

| Reader | Format | Detection |
|--------|--------|-----------|
| **LogFile** | Line-by-line (any text) | Fallback |
| **LogCoreReader** | `~@_~`-delimited (CORE.OUT) | First 512B contain `~@_~` |
| **LogQueryReader** | CONTEXT headers + SQL (reu.out) | First 512B start with `/***` |

## Views

View files (JSON) define regex patterns to extract fields:

- **view_core.json** — 15 `~`-delimited fields, 11 captured (CORE.OUT)
- **view_reu.json** — CONTEXT fields + SQL query (reu.out)

Resolution order: next to log file → next to executable → `Resources/` (macOS bundle) → cwd → embedded in binary.

## Optimizations

Numbers in this section come from earlier measurement runs; they are
implementation-dependent and pending re-verification after the integration.

### I/O + CPU
- Batch I/O in LogCoreReader (`fill_buf()`/`consume()`) — eliminates ~156M byte reads
- Pre-computed lowercase filters outside loop — no per-record allocs
- `Cow<str>` in evaluate() — avoids cloning record text
- `spawn_blocking` — queries in thread pool, doesn't block tokio

### Memory + Frontend
- `search_texts` eliminated (~248 MB), `text_lower` eliminated (~157 MB)
- Single-pass field extraction in `record_matches` (O(12) loop vs 11 linear searches)
- Date-range filtering evaluated per record against the stored ISO date — no ordering assumption, so out-of-order timestamps are handled correctly (replaces the earlier binary-search boundary, which required newest-first dates)
- `detect_op_class()` without allocs (byte comparisons)
- Message previews are truncated before HTML-escaping — only the visible slice is escaped, while modal highlighters escape the log text themselves before adding markup
- `into_owned()` eliminated in Match branch — `Cow<str>` passed directly
- `getComputedStyle` cached — one lookup, invalidated on theme toggle
- User dropdown cached per file — only rebuilt when file changes
- Byte comparisons in LogCoreReader — no `byte as char` cast

### Filter logic
- `has_non_triggers` in `CachedDataSet` — if all records are triggers (reu.out), skip trigger filter entirely; fast path always active

## File Structure

```
├── src/
│   ├── cli.rs         CLI entry point
│   ├── filters.rs     View/pattern engine
│   ├── lib.rs         Core types
│   ├── process.rs     Filter pipeline
│   ├── query.rs       Query engine
│   ├── readers.rs     File readers
│   ├── storage.rs     Upload store (quotas, TTL, opaque handles)
│   └── web.rs         HTTP server + frontend
├── src-tauri/
│   ├── src/
│   │   ├── main.rs    Desktop entry
│   │   └── lib.rs     Desktop runtime
│   ├── tauri.conf.json
│   └── Cargo.toml
├── static/
│   ├── index.html     Frontend
│   └── api.js         API client
├── view_core.json     CORE.OUT regex view
├── view_reu.json      reu.out regex view
└── Cargo.toml         Workspace root
```
