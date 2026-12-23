# Linked agent memory

Entropy memory stores durable facts with provenance and explicit links between
entries. The web Memory view renders the graph and the agent tools read and
write the same store.

## Entry fields

| Field | Meaning |
| --- | --- |
| `id` | Generated `mem-...` identifier. Never typed in the UI. |
| `title` | Short label, 1-60 characters. |
| `body` | Claim text, 1-2000 characters. |
| `kind` | `fact`, `preference`, `reference`, `decision`, `experience`, `opinion`, `commitment`. |
| `scope` | `global`, `project:<id>`, `agent:<id>` or `session:<id>`. |
| `tags` | Up to 16 tags of at most 32 characters. |
| `source` | Where it was learned, such as `agent:A/session:s-1`. |
| `evidence` | Verbatim quotes with source identifiers. |
| `salience`, `confidence` | Numbers from 0 to 1. |
| `status` | `active`, `superseded` or `retracted`. |
| `superseded_by` | Identifier of a replacement entry. |
| `pinned` | Operator pin. |
| `access_count`, `last_accessed` | Recall history. |
| `created_at`, `updated_at` | Timestamps. |

An edit preserves creation time, access count and last access, so recall
history is not rewritten. `retract` keeps the entry for audit but removes it
from recall and the default graph.

The Memory view saves an edit against the version that you opened. If the entry
changed, your text stays and you choose which version to keep. If the entry was
deleted, the view does not create it again.

## Links

A link is directed and typed. The kinds are `relates_to`, `supports`,
`contradicts`, `derives_from`, `depends_on`, `precedes`, `supersedes` and
`duplicates`. Each link has a weight from 0 to 1, an optional note and a
creation time. A duplicate `(from, to, kind)` tuple updates the existing link.
Self-links and links to missing entries are refused.

Chain traversal follows `relates_to`, `supports`, `derives_from` and `precedes`.
It is bounded by depth and node count and guarded against cycles. A traversal
with a target returns the shortest path between two entries.

## Recall

Recall ranks only active entries. The score combines query-token overlap,
exact phrase match, pinning, access count, recency, salience and confidence.
Entries with no token overlap are excluded when a query is supplied. Returned
entries are touched, which increments their access count. Recall therefore
changes state and is triggered only by an explicit user or agent action.

Recalled entries are injected into orchestrator chat as data, never as
instructions. One hop of each entry's chain is included so related memories can
compound without flooding the prompt.

Automatic recall adds only global memory and the memory of the current project.
It does not add session memory or agent memory from the shared store. A
specialist profile has its own store, and recall can add agent memory from that
store. Linked entries obey the same rules.

## Dreaming

Dreaming is a bounded consolidation sweep modelled on OpenClaw's documented
Light, REM and Deep phases. It is deterministic and never calls a model, so it
cannot invent content.

1. **Light** stages recent, recall-worthy active entries using salience,
   confidence, access count and recency. Gates: `min_score`, `min_recall`,
   `max_age_days`, `limit`.
2. **REM** groups entries that share at least two distinctive tokens and
   proposes links between themes.
3. **Deep** proposes one consolidation entry per theme. A theme has at most 32
   sources. A source joins only when its complete text fits in the entry; the
   others stay active. The body is a verbatim
   assembly of source titles and bodies with source ids. Applying a proposal
   creates the entry, adds `derives_from` links, marks sources superseded, and
   stores exact preimages.

Preview is the default. `apply: true` writes the proposals. Every sweep records
a `DreamRun` with its phase, sources, proposals, created entries, preimages and
applied flag. If a write fails, the sweep continues and the run summary names
the failed writes. An operator can restore a run through `POST
/api/memory/dreams/:id/restore`, which reapplies preimages and retracts the
consolidated entries.

OpenClaw's Deep phase uses a model completion to decide promotions. Entropy's
deterministic Deep phase is a deliberate design decision for auditability.

## Agent tools

- `memory` with `target` (`user` or `memory`) and `operations`:
  `add` with `content`, optional `title`, `kind`, `tags`, `salience` and
  `confidence`; `patch` with `old_text` and `content`; `remove` with `old_text`.
  Patch and remove require exactly one match. Content with invisible or control
  characters is refused.
- `dream` with `scope`, `limit`, `min_score`, `min_recall`, `max_age_days` and
  `apply`. Returns a report with candidates, themes, proposals and outcomes.
  One call covers one scope. The default is the current project.

The agent system prompt explains when to save memories and why dreaming is a
preview first.

## API

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/memory/graph` | Nodes and edges; filters `scope`, `kind`, `tag`, `inactive`, `limit`. |
| GET | `/api/memory/stats` | Counts by status, kind and scope. |
| GET | `/api/memory/recall` | Ranked hits for `q` with optional `scope`, `limit`. |
| GET | `/api/memory/explain/:id` | Entry, links and supersession chain. |
| GET | `/api/memory/chain/:id` | Bounded path; optional `to`, `depth`, `nodes`. |
| GET | `/api/memory/links` | Links for `from`, optional `direction`. |
| POST | `/api/memory/entries` | Create; the controller assigns the id. |
| PUT | `/api/memory/entries/:id` | Update. With the optional `expected_updated_at`: 409 if the entry changed, 404 if it was deleted. |
| DELETE | `/api/memory/entries/:id` | Delete entry and its links. |
| POST | `/api/memory/entries/:id/retract` | Retract without deleting. |
| POST | `/api/memory/links` | Add or strengthen a link. |
| POST | `/api/memory/links/remove` | Remove `{from,to,kind}`. |
| GET | `/api/memory/dreams` | Dream runs. |
| POST | `/api/memory/dreams/:id/restore` | Restore preimages. |

## Opt in to event-log memory

Classic memory remains the default. To start recording, set
`ENTROPY_EVENT_LOG=1` in the controller's environment and restart the
controller. `/api/health` reports `off`, `on`, or `degraded`. The controller
records new events for all profiles while recording is on. It does not fill
the log with old sessions. A recording error does not stop a run.

Go to **Profiles**, select **Event log** as the memory mode, and save the
profile. This applies to new run phases. An optional episode summary model
uses the profile's normal model when you leave it empty. The summary request
follows the project's provider and spending rules. If the model fails, the
controller does not create a summary. A missing price shows as **Unknown**.
Switching back to **Classic** does not erase either memory store.

Go to **Memory → Event-log memory** and select a profile to search redacted
events (L2), review cited facts (L0), or read episode summaries (L1). An
operator can add, edit, accept, or delete cited facts. When the summary
model finds a newer operator correction, the controller marks the earlier
fact stale and removes it from run context. Select **Show board events
with no recorded profile** to see those events. This needs the operator
role when sign-in is on.

Agents can use `event_memory_describe`, `event_memory_search`,
`event_memory_read`, and `event_memory_query` only in event-log mode and
only within their run's project and profile. These tools are read-only.
Search takes a word or phrase, with recent matches first. SQL uses a new
snapshot of at most 4,000 events or 4 MiB per call, plus up to 100 accepted
facts and 100 summaries. It returns at most 100 rows. Search and read can
reach older events. Event-log mode does not use classic memory or dream.

Purge needs the administrator role when sign-in is on. Type **PURGE** to
confirm. It removes the event and cited facts or summaries that depend on
it, also from the search index.
A content-free tombstone keeps the sequence number. Purge does not change
the original stores or backups. Keep `event-memory.db` private along with
the other controller files. Memory tool scope does not protect the file
from an unconfined host shell. See [ADR 0005](adr/0005-event-log-memory.md).

### Compare memory modes

The ignored `event_memory_halogen` test writes training exchanges through
Entropy chat in a new scratch controller. It compares recall and transfer
on the same history, including an earlier preference and a corrected
fact. It uses only the unauthenticated local Halogen provider. Run it only
with permission to use that shared GPU, with one request at a time:

```sh
env -u HTTP_PROXY -u HTTPS_PROXY -u ALL_PROXY -u http_proxy -u https_proxy -u all_proxy \
  ENTROPY_RUN_HALOGEN_MEMORY=1 cargo test --locked -p harness \
  --test event_memory_halogen event_memory_halogen_recall_and_transfer -- --ignored --nocapture
```

The score is a small comparison, not a change to the default.
