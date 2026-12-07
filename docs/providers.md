# Providers and credentials

A provider records where inference runs and how the controller obtains a
credential. It never stores a plaintext credential in the provider row.

| Field | Meaning |
| --- | --- |
| `id` | Generated `prv-...` identifier. |
| `name` | Display name. |
| `kind` | `hosted` or `local`. |
| `model` | Default model id. |
| `endpoint` | Base URL for hosted or local inference. |
| `auth` | `none`, `env:{var}`, `file:{path}` or encrypted `inline`. |
| `protocol` | `openai` (default) or `anthropic`. |
| `models` | Model ids discovered from the provider. |
| `enabled` | Whether inference may use it. |

## Credentials

- `none` is correct for most local inference engines and open endpoints. No
  auth header is sent.
- `env` reads an environment variable on the controller host.
- `file` reads a file on the controller host.
- `inline` accepts a value once in the web UI. The controller encrypts it with
  AES-256-GCM using `ENTROPY_SECRET_KEY` or a generated `secret.key` with mode
  0600. Losing that key makes stored inline credentials unreadable.

No API response, trace or log returns a credential value. Errors echoing a
credential are redacted before they are reported to the UI.

## Presets

`/api/providers/presets` lists inert provider metadata: id, name, wire kind,
base URL, auth flow and a `verified` flag. `/api/providers/presets/oauth` lists
the OAuth entries. Presets do not configure providers and make no network
calls. The web preset picker fills the form, including the wire protocol.
ChatGPT device metadata and the legacy Codex OAuth flow are marked unverified
because the source material is inconsistent or deprecated.

## Add a provider with OAuth

Sign in to Entropy as an Operator, Admin, or Owner to start provider OAuth.
Sign-in does not ask for a model. The controller tries the authenticated
provider model API first. If that list is unavailable, it can use the matching
service in its local models.dev cache. It does not use a similar service's list
as a substitute. Cache entries do not confirm access for your account.

The controller saves the provider and its encrypted credential only after it
finds models. It does not set a default model; select a model in a model route
to use it for inference. Signing in again preserves the existing model and
list. A model list does not verify inference.

## Test and model discovery

`POST /api/providers/:id/test` sends a real authenticated request to the
provider's models endpoint. For OpenAI-compatible providers that is
`/v1/models`; for endpoints that already contain a `/v1` segment it is
`/models`. Anthropic-compatible providers receive the `x-api-key` and
`anthropic-version` headers. The result reports `ok`, HTTP `status`, discovered
`models`, an `auth` status and a redacted `error`. A successful Test saves
discovered model IDs for Chat setup without changing the configured default
model. Test checks model listing, not chat inference.

Creating a provider runs the same probe and caches the discovered model list.
`POST /api/providers/:id/models/refresh` repeats it. If discovery succeeds and
the configured model is not in the list, refresh adopts the first discovered
ID. An OAuth provider with no default stays unpinned. Test and Refresh report
an error if the controller cannot save the list.
`GET /api/providers/:id/models` returns the saved IDs.

## Concurrency limits

`PUT /api/concurrency/:id {max}` sets how many inference requests may run
against a provider at once; `null` clears the cap and `0` pauses the provider
entirely. Chat fails fast with a "Model busy" error when a provider is at its
cap; prompt schedules defer and retry on the next sweep. Permits are RAII
guards, so a crashed run cannot wedge a provider. Limits live in
`concurrency.db`; counters reset on controller restart.

## Chat inference

`POST /api/chat` and `POST /api/chat/stream` accept optional `provider_id`,
`model`, and `route_key`. Give a `provider_id` and a selectable model ID from
that provider to use the exact model, even if the provider has no default.
This turn does not fall back to a route or change saved settings. With
`provider_id` alone, the controller uses the provider's default model.
A profile or custom command with its own binding keeps that binding.
A conversational message goes to the resolved provider with remembered
context in the system prompt. The response reports the answering `model`
and records token and latency usage. A missing or failed model produces a
non-null `error`, not a fabricated reply. Built-in slash commands report no
model.

## Provider failures

- For a temporary connection error, overload, or short-term rate limit,
  Entropy tries the same model up to five times in total. The delay grows
  between attempts and includes a small random wait. Entropy honors provider
  delays up to 120 seconds. If a provider asks for a longer wait, Entropy does
  not retry that target. Stop cancels the wait for a chat or card run.
- If temporary failures continue, Entropy tries the next available model on
  the route. If the provider reports a usage, quota, billing, or credential
  problem, Entropy skips to the next model without a retry. Project policy,
  model capability checks, and provider concurrency caps still apply. A
  provider policy refusal does not go to a fallback.
- A retry releases the provider slot during the wait and takes a new slot
  before it sends again. Before each request, Entropy checks that the
  selected provider and its credential still match. For OAuth, a token can
  renew within the same sign-in. A sign-out or a new sign-in stops the run.
  If the connection fails after the request may have been sent, Entropy does not
  resend it or try a fallback. Spending treats this result as unpriced, not
  zero cost.
- A successful HTTP status means the provider accepted the request. If a
  stream ends before its completion marker, Entropy records any reported
  usage and does not resend, even if the provider sent no stream events.
  A direct model selection has no fallback.
- An autonomous implementation phase retries only the admitted model, with
  the same provider credential. Before a retry, it checks that project policy
  and the active attempt still permit inference. It does not load another
  target during the run. A usage or billing limit blocks the card
  with kind `provider_quota`. If a chat turn has no usable fallback, it
  reports the error. The reason names the provider and model and does not
  include the provider response body.
- Automatic triage and review can retry a connection that failed before the
  request was sent. Before waiting, they record the failed connection at
  zero cost. Before sending again, they check the claim, project policy,
  model, credential, and spending limit. Retries wait behind queued work.
  Automatic triage and review do not retry after sending, switch providers,
  or replay an unknown request after a restart.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/providers` | List providers, redacted. |
| POST | `/api/providers` | Create and probe. |
| PUT | `/api/providers/:id` | Update fields. |
| DELETE | `/api/providers/:id` | Delete. |
| GET | `/api/providers/:id/auth` | Presence only. |
| GET | `/api/providers/:id/models` | Cached model ids. |
| POST | `/api/providers/:id/models/refresh` | Probe and refresh. |
| POST | `/api/providers/:id/test` | Real request and report. |
| GET | `/api/providers/presets` | Inert preset catalog. |
| GET | `/api/providers/presets/oauth` | OAuth preset metadata. |
