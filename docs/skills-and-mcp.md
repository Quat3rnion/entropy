# Skills, MCP servers and plugins

Entropy has three different extension concepts. They are not interchangeable.

| Concept | What it is | Runs code? | Where to manage |
| --- | --- | --- | --- |
| Skill | A SKILL.md knowledge document. | No. It is text. | Skills page |
| MCP server | An external tool server. | Yes, only after an operator trusts it. | MCP servers page |
| Plugin | Sandboxed Lua hook code with capability grants. | Yes, inside a sandbox. | Plugins page |

The stored catalog behind skills and MCP servers still uses the
`/api/extensions` routes. The web UI does not present them as one umbrella.

## Skills

A skill is stored as a catalog record. `config.instructions` holds a SKILL.md
document with YAML frontmatter. `name` and `description` are required. An
operator must trust and enable a skill before it is active.

An active skill is used in two ways:

- A chat message that names it with `$skill-name` loads its instructions into
  the system prompt, bounded to 6,000 characters per skill, framed as guidance
  and not as a higher authority.
- Agents can read it with `skills_list` and `skill_view`.

A skill that is untrusted, disabled or not named is never loaded. Skills that
agents create with `skill_manage` start untrusted in the same way.

### Browsing skills.sh

The registry index lists skills from the public skills.sh sitemap. Each entry
is `owner/repo/skill`. The index never calls the skills.sh JSON API: that API
needs authentication and the site's robots file disallows `/api/`.

1. `POST /api/registry/sync {"source":"skills.sh"}` reads one sitemap file
   (about 10,000 entries). The response `next` is the offset of the next file.
2. `GET /api/registry/search?q=review&kind=skill` searches the local index.
3. `GET /api/registry/skills/preview?key=owner/repo/skill` fetches SKILL.md from
   GitHub raw and returns the text, its SHA-256 and the `npx skills add`
   command. The text is untrusted and shown inert. Previews are capped at
   64 KB.
4. `POST /api/registry/skills/import {"key":"...","scope":"user"}` creates an
   untrusted catalog record. It validates the frontmatter and scans for hidden
   characters. Nothing is enabled.

skills.sh content is third-party. The publisher gives no safety guarantee.

## MCP servers

A catalog record of kind `mcp` has a `config` with either `command` and `args`
(stdio) or `url` (Streamable HTTP), a `transport` label, `env_names` and an
`access` map.

Safety model:

1. **Import creates an untrusted record.** Nothing starts and nothing connects.
2. **Trust is explicit.** `POST /api/extensions/:id/install` with a note.
3. **Connect is trust-gated.** `POST /api/mcp/:id/connect` refuses an untrusted
   server. For a trusted one it starts the process or opens the connection,
   runs the MCP `initialize` handshake, lists tools with `tools/list`, and
   never calls a tool. Discovered tools are cached in `config.tools`.
4. **Tools are blocked by default.** `PUT /api/mcp/:id/access` classifies one
   discovered tool as `read_only` or `blocked`. Only an operator makes this
   decision. A server's own hints are not used.
5. **Agents call only read-only tools** of trusted, enabled servers, through
   the `mcp` tool: `{"action":"list"}` and
   `{"action":"call","server":"name","tool":"tool","arguments":{}}`. Offline
   projects refuse the tool. Output is returned labelled as untrusted data.

A stdio server runs as a process on the controller host with a minimal
environment: `PATH`, `HOME` and the variables named in `env_names`. Values are
read from the controller's own environment and are never stored in the
catalog. An HTTP server receives declared variables as headers.

### Registries

- **Official MCP Registry** (`mcp-registry`) is the primary source. It has a
  documented JSON API. `POST /api/registry/sync {"source":"mcp-registry",
  "search":"files","limit":50}` indexes a page; `next` is the cursor for the
  next call. Import converts an npm package to `npx -y package@version`, a PyPI
  package to `uvx package==version`, and a remote to a `url`. Other package
  types are refused rather than guessed.
- **MCP Market** (`mcpmarket`) has no public API and its terms do not authorize
  bulk scraping. Only its sitemap is listed, and only when an operator asks.
  `GET /api/registry/mcp/detail?key=slug` fetches one page on demand to show
  a title and summary. MCP Market entries have no import path because the site
  does not publish install data in a stable machine-readable form; use the
  official registry or add a record by hand.

Import is available only for official registry entries.

## Plugins

Plugins are covered in `docs/plugin-api.md`. They are a separate runtime from
skills and MCP servers, with their own grants and receipts.

## First-run checklist

`GET /api/readiness` returns ordered steps computed from real state: add a
provider, discover models, choose the orchestrator model, create a project and
optionally add a skill. Each step has a `done` flag, a plain `detail` and a
`view` to open. The `/doctor` slash command prints the same checklist.
