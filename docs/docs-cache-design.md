# Local documentation cache: design

Status: design for card t_133241ca. Baseline: origin/main (v0.3.0). This
text describes behaviour in Entropy terms. It does not copy code, prompts, or
docs text from other products.

## Goal

Agents can ask for documentation once. The controller stores a local copy.
Later reads, including offline reads, use the local copy. The library is
shared across the whole controller. Projects can pin a library and version.

The feature has four parts:

1. A doc store in controller state: pages, chunks, a full-text index, and
   optional vectors.
2. Background jobs that fetch and index sources, with the same durability
   rules as card runs: intent first, heartbeats, no replay of unknown effects.
3. Hybrid search: full-text search plus vector search, fused into one ranking.
4. Surfaces for people and agents: agent tools, a Web "Docs" page, CLI
   commands, and an MCP endpoint on the controller.

There is no telemetry. Nothing leaves the controller unless a job or an
embedding call needs the network.

## Non-goals for v1

- No cross-library ranking tricks beyond the fusion below.
- No OCR for scanned PDFs. Text extraction only.
- No automatic scheduled refresh. Refresh is an explicit action for now.
- No public sharing of a library.

## Architecture

New module `crates/harness/src/docs_cache/` (or `docs_cache.rs` plus small
submodules). It owns:

- `store`: the SQLite database and all queries.
- `index`: the chunker and the indexer.
- `fetch`: the web fetcher for doc sources. It reuses the bounded HTTP read
  path that `web_fetch` uses, so destination checks and caps stay in one place.
- `jobs`: the job queue, the worker loop, and the state machine.
- `embed`: the embedding client and the vector store.
- `versions`: lockfile detection, registry resolution, and version choice.

The controller opens the store at startup, starts the job worker, and serves
the routes below. The worker is a loop inside the controller, like the
schedule sweep. It takes one job at a time per library.

## Data model

The store is a separate SQLite file: `<state>/docs/docs.db`. It is not part
of the board database. Reasons:

- Rebuilds and VACUUM do not touch board data.
- The FTS index and the vectors can grow large without slowing the board.
- A corrupt docs store never blocks card state.

Use the same rusqlite (bundled) setup as the rest of the harness. The bundled
SQLite build includes FTS5. Add a test that creates an FTS5 table and runs a
BM25 query, so this stays proven.

Tables:

- `libraries`: id, name, source_kind (`website`, `git`, `registry`, `local`),
  source_ref, created_at, updated_at.
- `library_pins`: project, library_id, version_constraint. A project pin says
  which library and version the project trusts. Pins never block a manual add.
- `versions`: id, library_id, version, state (`indexed`, `fetching`, `failed`,
  `stale`, `approximate`), origin (`lockfile`, `manual`, `registry`),
  fetched_at. `approximate` means the version is a close match, not the exact
  locked version. See version resolution.
- `sources`: id, library_id, kind, target, include_globs, exclude_globs,
  max_depth, max_pages, max_bytes, politeness_ms, created_at. One library can
  have more than one source.
- `pages`: id, version_id, uri, title, content_type, etag, last_modified,
  content_hash, byte_size, fetched_at, check_state (`ok`, `not_modified`,
  `failed`, `never_checked`), body (the stored Markdown text).
- `chunks`: id, page_id, ordinal, heading_path, text, byte_start, byte_end,
  content_hash.
- `chunk_fts`: an FTS5 table over chunk text and heading path, with chunk_id
  and library_id for filters. The indexer maintains it in the same transaction
  as `chunks`.
- `vectors`: chunk_id, model_id, dim, vector (BLOB of f32 values). model_id
  and dim are part of the row identity, because a vector from one model never
  mixes with another.
- `jobs`: id, kind (`fetch`, `refresh`, `index`, `embed`, `remove`),
  library_id, version_id (nullable), state (`queued`, `running`, `done`,
  `failed`, `canceled`), pages_done, pages_total, bytes_fetched, error,
  created_at, started_at, heartbeat_at, finished_at, cancel_requested.
- `etag_cache`: host, path, etag, last_modified, checked_at. This lets a
  refresh send a conditional request and skip unchanged pages.

Vectors stay BLOBs in SQLite. Search scores them with a brute-force cosine
scan in Rust. At v1 sizes (a few thousand chunks per library) this is fast
enough, and it adds no dependency. Revisit sqlite-vec or an ANN index only if
a real corpus passes about 50,000 chunks.

## Sources

### Websites

A website source starts with the machine-readable entry points, in this order:

1. `<root>/llms.txt`
2. `<root>/llms-full.txt`
3. `<root>/index.md` and other `.md` variants of listed pages
4. A bounded crawl of same-scope pages, converting HTML to Markdown with the
   converter that `web_fetch` already uses.

Scope means: the same host, under the source path prefix, http/https only.
Links that leave the scope are noted in the job report but not fetched. A
crawl stops at the first limit that hits: max_depth, max_pages, or max_bytes.

A crawl skips a page that it cannot read, and the job reports the number of
skipped pages. Skipped pages count toward max_pages. The job fails if it cannot
read any page. An `http://` source also covers its `https://` form, so an HTTPS
redirect stays in scope. A refresh also follows the links of unchanged pages.
Unchanged pages count toward max_pages.

### Git repositories

A git source indexes documentation files from a repository: `docs/` trees,
`README*`, and files matched by the include globs. The controller fetches the
repo with the existing Git access: the same `run_git` process path, argument
arrays, no shell, validated URLs, and the same token handling. It does a
shallow clone of the selected ref into `<state>/docs/clones/<library>/`, then
indexes files from the working tree. Fetch again for a new ref or a refresh.

### Package registries

A registry source resolves a package to its documentation home, then indexes
that home with the website or git fetcher:

- crates.io: docs.rs pages for the crate and version.
- npm: registry metadata for the package repository or homepage, then that
  site or repo.
- PyPI: the project URLs from package metadata, then the docs site or repo.

Registry metadata is fetched through the job system and cached with ETags.

### Local folders and files

A local source indexes Markdown, HTML, and PDF files under allowed folders.
Allowed folders are the picker roots the file explorer already uses (`fs.rs`):
every path is canonicalized and must stay inside an allowed root. PDF text
extraction is covered under dependencies.

## Version resolution

Versions come from the project lockfiles, an agent override, or a manual pin.

Detected lockfiles:

- `Cargo.lock` (TOML).
- `package-lock.json`, `pnpm-lock.yaml`, `yarn.lock`.
- `uv.lock`, `poetry.lock` (TOML).
- `go.sum` (module version lines).

The resolver maps a locked package name to a registry entry, then to the
published versions of that package. The rules, in order:

1. An explicit agent override wins. The tool records that the version is a
   manual choice.
2. Otherwise use the exact version from the lockfile.
3. If no docs exist for that exact version, pick the nearest published
   version by semver distance: prefer the same major, then the closest
   release. Mark the version `approximate` and say so in every result.
4. If nothing matches, report "not found" honestly. Never invent a version.

A project can pin `library@version` in project settings. A pin limits what
automatic resolution may choose for that project. It does not stop a manual
add from another project.

Note: project settings are being changed in a parallel worktree
(`/arboretum/entropy-turn-limit`). The pin field must merge with that work;
do not edit ProjectSettings in this checkout.

## Chunking

The chunker works on normalized Markdown text, after conversion. Rules:

- Split at headings. Each chunk records its heading path, so a result can show
  "Guide > Installing > Offline mode".
- Keep a fenced code block in one chunk when it fits. If it does not fit, split
  at blank lines inside the fence and mark the parts as continuations.
- Size bounds: a chunk stays at or under 4 KiB of text. An oversized paragraph
  splits at line or sentence ends. Never split inside a URL or a table row.
- Record `byte_start` and `byte_end` of the chunk inside the page body. This
  keeps the link from a result back to the source honest and paged.
- Re-indexing a page replaces its chunks and FTS rows in one transaction.

The chunker is pure code over text. It has no network and no model.

## Embeddings and hybrid search

### Provider

An embedding provider is configured in the Docs settings (Admin only):

- Choose an existing provider record, or add one. v1 speaks the OpenAI-compatible
  embeddings API only. This covers local llama.cpp and Ollama servers and most
  hosted services.
- The API key is a named secret reference. The secret store holds the value.
  It is never shown in the UI or logs.
- On save, the controller sends one small probe request. It records the model
  id and the vector dimension. If the probe fails, the save fails with the
  provider reason.

### Indexing and re-embedding

- The indexer embeds chunks in batches (64 chunks per request by default) as
  part of the fetch or index job, when a provider is configured.
- Embedding batches go through the usage ledger like other capability calls:
  each batch has a stable effect key; its usage row carries the
  `capability-request-` prefix, uses the model label
  `capability:embed:<provider>/<model>`, records the usage the provider
  reports (cost stays unknown when a provider does not report it), and is
  settled when the batch completes or fails, so a retry never leaves a row
  pending. The USD cap check for these batches needs a project context the
  controller sweep does not have yet; it is deferred to the settings and
  provider-record milestone.
- If the provider or model changes, existing vectors do not match. The
  controller marks them stale, queues a re-embed job, and search uses only
  vectors whose model_id matches the configured one.
- A local provider reports its cost as unknown or zero, and says so.

### Search

Search runs two retrievals and fuses them:

1. Full-text: an FTS5 BM25 query over `chunk_fts`, top 50 hits.
2. Vector: a cosine scan over vectors with the matching model_id, top 50 hits.
3. Fusion: reciprocal rank fusion (rank constant 60) produces one ranking.
   The top 10 hits are returned by default.

Honest reporting is required:

- No embedding provider configured: the result says `mode: fts_only` and the
  reason. This is a valid, working mode.
- Vectors stale or partial: the result states the coverage, for example
  "vectors cover 2 of 3 versions".
- A missing index or a failed job shows `not_run` or the failure. It never
  shows a false pass.

## Job model

A job is the unit of background work. It follows the controller durability
rules:

- The job row is persisted before any effect. The row is the intent.
- Each page fetch inside a job has a stable effect key (job id plus page uri).
  A restart never replays a fetch whose outcome is unknown; it re-checks the
  page with a conditional request instead.
- Embedding batches are keyed by chunk content hash plus model id. A replay
  cannot double-charge or double-insert.
- The worker updates `heartbeat_at` while it works. A job whose heartbeat is
  older than 120 seconds belongs to a dead worker. The controller marks the
  job `failed` with reason "worker lost" and re-queues it once.
- On controller restart, `queued` and `running` jobs are resumed. No effect is
  replayed blindly; every step re-checks its precondition.
- Cancellation sets `cancel_requested`. The worker checks it between pages,
  finishes the current page, releases the ticket, and marks the job
  `canceled`.
- A job reports progress: pages done, pages total (when known), bytes fetched,
  and the last error. The UI and the tools read this state.

Limits per job (defaults, overridable per source):

- max_pages: 500 (hard cap 5000).
- max_depth: 2 (hard cap 5).
- max_bytes: 256 MiB of stored text.
- Per-response cap: 5 MiB, like the web fetch path. Converted text cap: 10 MiB.

Politeness: at most 2 concurrent requests per host, and at least 1 second
between requests to the same host. These limits keep one doc site from
blocking the controller network path.

Resource guard: a fetch or index job holds a ticket on a `docs` resource
before it starts network work or embedding work. The resource has a default
capacity of 2 and can be changed like other resources (Admin or Owner). This
stops many libraries from being fetched at once and protects the host. The
quiet-host and build resources are not touched.

## Freshness

- Every page stores its ETag and Last-Modified, when the server sends them.
- A refresh sends `If-None-Match` and `If-Modified-Since`. A 304 answer
  updates `checked_at` only. The body stays.
- A page shows three honest states: fetched (with age), not modified (with
  last check), or stale.
- Staleness: a page older than the staleness limit (default 30 days) is shown
  as stale in the library list and in search results. Stale pages still work;
  the label warns the reader.
- Refresh is manual in v1: from the Web page, the CLI, or an agent tool.

## Security

- SSRF: every doc fetch goes through the same destination checks as `web_fetch`
  and the browser proxy: resolve first, reject non-public addresses unless the
  destination is allowed, and pin the DNS result for the request.
- Redirects: every hop is checked again with the same rules. A crawl stays in
  scope: a redirect that leaves scope ends the page.
- Size caps: the per-response and converted-text caps above apply to every
  fetch, including registry metadata.
- HTML: stored pages are Markdown text only. The converter drops scripts,
  styles, navigation, and hidden nodes. No HTML is stored or replayed.
- Prompt injection: all doc text that reaches a model is wrapped as untrusted
  data, with the library, version, and page origin in the header. The framing
  says the text is data, not instructions.
- Secret masking: page text and previews pass through the secret redaction
  values and the credential patterns that grep already masks. A secret found
  in a doc never reaches the model in clear text.
- Local paths: local sources read only inside allowed roots. Canonical paths
  must stay inside the root; symlink escapes are rejected.
- Egress: `docs_list`, `docs_search`, and `docs_read` need no network.
  `docs_add` and `docs_refresh` need network and are denied under the Offline
  policy, like other network tools. Under LocalOnly, external fetches are
  denied; a local embedding provider still works.
- The controller's docs sweep resolves destinations with the union of the
  projects' browser allowlists, the same source `web_fetch` reads; a host no
  project allows is denied as non-public.

## Agent tool surface

New built-in tools, registered like the other built-ins, subject to tool
permissions, egress checks, and the spending gates:

- `docs_list` (query?): list libraries with versions, index state, and
  freshness. No network.
- `docs_search` (query, library?, version?, limit <= 20): ranked hits. Each
  hit shows library, version, page, heading path, and a short excerpt. The
  whole result is capped at 48 KiB, like the grep preview. The result states
  the search mode (`hybrid` or `fts_only`) and any coverage gap.
- `docs_read` (library, version, page, byte_offset?, max_bytes?): read a page
  body. Paging follows the `read` tool convention: byte_offset and max_bytes,
  4 to 49152 bytes per page, default 16384. The output carries the same
  untrusted-data framing and a continuation pointer.
- `docs_add` (name, source): register a source and queue a fetch job. Returns
  the job id. Needs network per the egress rules.
- `docs_refresh` (library, version?): queue a refresh job. Returns the job id.
  Needs network per the egress rules.

Byte caps match the v0.3.0 tool-result rules: 48 KiB preview cap for search,
48 KiB page cap for reads, and the chat stream still shows at most 4000
characters per tool result. A hit id from `docs_search` maps to a page and a
byte range for `docs_read`; there is no separate opaque id space.

The tool descriptions are written fresh for Entropy. They state what the tool
does, what it needs (network or not), and the caps.

## Controller API

Routes follow the existing route table and role rules. Reads need Viewer.
Writes need a signed-in session even when optional sign-in is off.

| Route | Role | Purpose |
| --- | --- | --- |
| `GET /api/docs` | Viewer | Settings summary, search mode, provider state. |
| `GET /api/docs/libraries` | Viewer | List libraries and freshness. |
| `POST /api/docs/libraries` | Operator | Add a source. Returns the library and job ids. |
| `GET /api/docs/libraries/{id}` | Viewer | Versions, pages, jobs, staleness. |
| `DELETE /api/docs/libraries/{id}` | Admin | Remove a library and its data. |
| `POST /api/docs/libraries/{id}/refresh` | Operator | Queue a refresh job. |
| `GET /api/docs/search` | Viewer | Query string, library?, version?, limit. |
| `GET /api/docs/pages/{id}` | Viewer | Paged page body (byte_offset, max_bytes). |
| `GET /api/docs/jobs` | Viewer | Job list with progress. |
| `GET /api/docs/jobs/{id}` | Viewer | One job's state and errors. |
| `POST /api/docs/jobs/{id}/cancel` | Operator | Cancel a job. |
| `PUT /api/docs/settings` | Admin | Embedding provider, staleness days, crawl defaults. |

Project pins live in project settings (merged with the parallel settings work).

## Web "Docs" page

A new page in the navigation, built on the same API as the CLI:

- Library list: name, source type, versions, index state, freshness label
  (fetched, not modified, stale, never checked). Honest empty state.
- Search panel: query box, library and version filters as searchable selects,
  mode notice (`hybrid` or `fts_only` plus reason), results with heading paths.
- Add source: source type select; website URL, git URL, registry package
  picker, or local folder picker. No manual ID entry anywhere. Version choice
  is a select built from detected or published versions.
- Versions: list, refresh, remove (with confirm).
- Jobs panel: progress (pages, bytes), state, cancel button, error text.
- Embedding provider settings (Admin): provider select, probe status, model
  and dimension, staleness limit. Disabled buttons show the reason when the
  role is too low.

The browser suite stays read-only by default. Docs write flows run against the
scratch controller seeded by `test/browser/scratch.sh`.

## CLI

New `entropy-cli docs` command group against a running controller, with the
same bearer-token auth the CLI already uses:

- `docs list`, `docs search`, `docs add`, `docs refresh`, `docs remove`,
  `docs jobs`, `docs jobs-cancel`.

The CLI prints the same honest states as the API: not_run, stale, fts_only,
and the reasons.

## MCP endpoint

The controller exposes an MCP server for outside agents:

- Transport: Streamable HTTP at `POST /api/mcp` (JSON-RPC 2.0). v1 needs one
  endpoint; SSE resume is not required.
- Auth: the existing bearer-token mechanism. A token maps to a principal and
  a role. No new credential system.
- Roles: Viewer may list, search, and read. Operator may add, refresh, and
  cancel. Admin may remove and change settings. A tool call over the role
  limit is denied with the reason.
- Tools: the same five docs tools as the agent surface, with the same caps and
  the same untrusted-data framing. External agents get no other controller
  powers.
- No telemetry: the endpoint logs nothing about content, only job state.

## Dependencies

Follow the dependency policy: exact pins, seven-day cooldown, transitive
versions included, `cargo deny` clean.

- FTS5: already available through the bundled rusqlite build. No new crate.
  Prove it with a test.
- HTML to Markdown: reuse the converter already in `web_fetch.rs`. No new
  crate.
- Vector storage: BLOBs in SQLite plus a Rust cosine scan. No new crate. Do
  not add sqlite-vec for v1.
- PDF text: prefer `pdf-extract` 0.12.1 (published 2026-09-16, passes the
  cooldown) with its transitive tree checked by the cooldown script. Fallback:
  `lopdf` 0.47.0 (published 2026-11-04; 0.48.0 is too new for the cooldown).
  Decide at implementation time after running `scripts/test-dependency-cooldown.py`.
- pnpm-lock.yaml: no YAML crate is in the lock today. Parse the lock with a
  small line-based reader in the resolver, or add a YAML crate if the parser
  grows beyond the lock shape. Decide at implementation time.
- Embedding client: the existing reqwest stack. No new crate.

## Testing plan

Offline fixtures first; the whole suite must pass with no network.

- Unit: chunker bounds (headings, code fences, oversized paragraphs, empty
  pages); version resolver over lockfile fixtures (Cargo, npm, pnpm, yarn, uv,
  poetry, go.sum); semver-nearest choice and the `approximate` flag; RRF
  fusion math; ETag and 304 handling.
- Store: FTS5 availability test in the bundled build; schema migrations;
  transactional re-index replaces chunks and FTS rows together.
- Jobs: intent persisted before effect; crash after a fetch and resume without
  replay; cancel between pages; heartbeat expiry marks the job failed; per-host
  politeness and the resource-guard ticket under many libraries.
- Egress and spending: Offline denies add and refresh; LocalOnly allows a local
  embedding provider; embedding batches count against the USD limits and stop
  a run at the limit.
- Loopback servers: llms.txt and .md pages; HTML pages; ETag/304 refresh;
  redirect to a private address (SSRF denial); oversized response denial;
  registry metadata fixtures; an embedding stub with deterministic vectors.
- Tool caps: search and read results stay at or under 48 KiB; continuation
  pointers work; mode and coverage statements are present.
- MCP: a round trip with the existing MCP client code in the test harness
  (`mcp_runtime`), covering auth, role denial, and one full search-read flow.
- Browser: Docs page flows against the scratch controller (seeded library,
  search, job progress). The read-only default suite keeps failing on any
  non-GET request, so write flows use the seeded scratch run.
- Dependency policy: cooldown script, `cargo deny`, and the workflow script all
  pass before the milestone gate.

## Milestones

Each milestone is independently buildable, testable, and committable. Evidence
goes in `docs/evidence/` like the other gates.

- [ ] DC1 -- Store, indexer, and local search (no network).
  Build the `docs.db` store, the schema above, the chunker, and the indexer.
  Support local folder sources (Markdown and HTML) inside allowed roots. Add
  `docs_list`, `docs_search` (FTS-only mode, stated honestly), and `docs_read`
  with the v0.3.0 byte-paging convention.
  Acceptance: offline tests seed a fixture library, search returns ranked hits
  with heading paths, read pages through a long file, caps hold, and an empty
  install shows an honest empty state.

- [ ] DC2 -- Web fetch jobs and freshness.
  Build the job model (persist-first, resume, cancel, heartbeats, politeness,
  limits, resource-guard ticket) and the website source: llms.txt/llms-full
  first, then a bounded same-scope crawl with HTML-to-Markdown. Add ETag and
  Last-Modified refresh with staleness display. Reuse the `web_fetch`
  destination checks, redirect policy, and size caps.
  Acceptance: loopback tests cover a full crawl, a 304 refresh, a crash and
  resume with no replayed fetch, a cancel, an SSRF-denied redirect, and an
  oversized response. Stale pages are labeled.

- [ ] DC3 -- Embeddings and hybrid search.
  Build the embedding provider settings (OpenAI-compatible only, secret via
  the secret store, probe on save), vector storage, the cosine scan, RRF
  fusion, re-embed on model change, and spending-gated embedding batches.
  Search reports its mode and coverage honestly.
  Acceptance: with a stub provider, hybrid search beats FTS-only on a fixture
  set; without a provider it reports `fts_only` and still works; a model
  change marks vectors stale and queues a re-embed; cost rows appear in usage.

- [ ] DC4 -- Version resolution and registries.
  Build lockfile detection for the listed lockfiles, registry resolution for
  docs.rs, npm, and PyPI, the agent override, the semver-nearest fallback with
  the `approximate` flag, and project pins in project settings (merged with
  the parallel settings work).
  Acceptance: fixture lockfiles resolve to the locked version; an override wins
  and is recorded; a missing exact version yields the nearest match flagged
  approximate; a pin limits automatic choices; "not found" is reported honestly.

- [ ] DC5 -- Git and local extras.
  Build the git source (shallow clone via the existing `run_git` path, docs
  dirs and READMEs, ref choice), local folder refresh on change, and PDF text
  extraction with the chosen crate.
  Acceptance: a fixture repo indexes its docs at a selected ref; a path escape
  is rejected; a PDF fixture yields searchable text; the dependency checks pass
  with the chosen crate recorded.

- [ ] DC6 -- Operator surfaces: API, Web, CLI.
  Add the routes and roles above, the Web Docs page, and the `entropy-cli docs`
  group. Wire job progress and honest states into all three.
  Acceptance: browser tests cover list, search, add (seeded), refresh, job
  progress, and role gating; CLI commands work against a running controller;
  a missing check never shows as passed.

- [ ] DC7 -- Agent tools and MCP endpoint.
  Register the five agent tools with permissions, egress classification, and
  caps; build the `POST /api/mcp` endpoint with bearer auth and role mapping.
  Acceptance: tool permission tests cover each role; egress tests cover
  Offline and LocalOnly; an external MCP client completes a search-read flow
  and is denied a write beyond its role.

- [ ] DC8 -- Docs and gate.
  Write the user docs (design summary in `docs/`, operator page in `wiki/`),
  regenerate evidence, and run the full gates: Rust suite, web suite, browser
  suite, dependency policy scripts.
  Acceptance: all gates pass on the merged tree; evidence files are attached to
  the card; the wiki check passes.

## Open decisions for the operator

1. PDF crate: `pdf-extract` 0.12.1 (recommended, cooldown-checked at
   implementation time) or `lopdf` 0.47.0. Both pass today; the transitive
   tree decides.
2. Resource guard: add `docs` as a third builtin resource (default capacity
   2) or reuse an existing custom resource. A builtin is recommended.
3. Defaults to confirm: staleness 30 days; crawl max_depth 2, max_pages 500,
   max_bytes 256 MiB; politeness 1 s per host, 2 concurrent per host.
4. Embedding providers: OpenAI-compatible only for v1 (covers Ollama,
   llama.cpp, and hosted services). Confirm Anthropic or Gemini embeddings are
   not needed yet.
5. MCP auth: reuse existing session bearer tokens with role mapping, instead
   of a separate token system. Confirm this is acceptable for outside agents.
6. Merge order: docs pins live in ProjectSettings, which the
   `/arboretum/entropy-turn-limit` work is changing. DC4 must land after that
   work merges, or the pin field must be coordinated with it.