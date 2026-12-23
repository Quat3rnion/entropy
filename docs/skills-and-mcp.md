# Skills, MCP servers and plugins

Entropy has three different extension concepts. They are not interchangeable.

| Concept | What it is | Runs code? | Where to manage |
| --- | --- | --- | --- |
| Skill | A SKILL.md knowledge document. | No. It is text. | Skills page |
| MCP server | An external tool server. | Yes, only after an operator trusts it. | MCP servers page |
| Plugin | Inline Lua hooks or a Rust or TypeScript package. | Yes, with runtime-specific isolation and approved capability grants. | Plugins page |

The stored catalog behind skills and MCP servers still uses the
`/api/extensions` routes. The web UI does not present them as one umbrella.

## Skills

A skill is stored as a catalog record. `config.instructions` holds a SKILL.md
document with YAML frontmatter. `name` and `description` are required. An
operator must trust and enable a skill before it is active.

Before you approve a skill, read its exact source. An unapproved skill and a
registry preview open on the whole SKILL.md, with the front matter. Hidden and
direction-changing characters show as marks. The rendered view can leave out
text, for example link definitions.

An active skill is used in two ways:

- A chat message that names it with `$skill-name` loads its instructions into
  the system prompt, bounded to 6,000 characters per skill, framed as guidance
  and not as a higher authority.
- Agents can read it with `skills_list` and `skill_view`.

A skill that is untrusted, disabled or not named is never loaded. Skills that
agents create with `skill_manage` start untrusted in the same way.

`skill_manage` has these limits:

- An agent can change only the skills of the current project. It can also
  create a proposal with user scope.
- When an agent changes an approved skill, the skill loses its approval. An
  operator must trust and enable it again.
- An agent cannot delete an approved skill with `skill_manage`. It can propose
  the removal with `skill_remove`.

An agent cannot propose a skill with `skill_add`, `skill_create` or
`skill_import` when its text looks like a credential. The approval screen could
not show that text in full. Remove the text, or add the skill in the catalog as
an operator. A removal proposal for such a skill still works, and its preview
masks the text.

When an operator approves a `skill_import` proposal, the controller fetches the
source again under the project settings that apply at that time.

### Remote import sources

Before a Git or archive fetch for a skill or plugin import, the controller
checks the network policy of the project and the destination:

- A private or loopback server needs its `host:port` in the browser allowlist
  of the project. For SSH, use port 22 unless the URL names another port.
- A host that exists only as an alias in `~/.ssh/config` is refused.
- An SSH import connects directly to the checked address. It does not use
  `ProxyCommand`, `ProxyJump` or connection sharing from `~/.ssh/config`. A
  server behind a jump host cannot be an import source.
- A URL with `%`, a backslash or a second `@` is refused.
- A plain-file HTTPS Git server is not supported.
- A source can have at most 64 MiB.

### Entropy task skills

The repository's [`skills/`](../skills/) directory contains workflows for
agents that help people use or change Entropy. Use the revision that matches
the Entropy version you are working on.

| Skill | Use for |
| --- | --- |
| [`entropy-setup`](../skills/entropy-setup/SKILL.md) | Install Entropy, connect a client, and check first-run readiness. |
| [`entropy-admin`](../skills/entropy-admin/SKILL.md) | Check a controller, verify a release, and plan an upgrade, backup, or recovery. |
| [`entropy-configure`](../skills/entropy-configure/SKILL.md) | Configure providers, model routes, agents, profiles, and project policies. |
| [`entropy-workflow`](../skills/entropy-workflow/SKILL.md) | Plan, run, verify, and review a card or approved host operation. |
| [`entropy-develop`](../skills/entropy-develop/SKILL.md) | Change Entropy source, API contracts, or the panel. |
| [`entropy-extensions`](../skills/entropy-extensions/SKILL.md) | Develop plugins, write skills, or integrate MCP servers. |

These skills prefer Entropy tools for controller work: native tools first,
then trusted MCP tools. The HTTP API is the fallback for outside clients
that have no tools.

An external coding agent can read the relevant `SKILL.md` directly, or load
its directory through the agent's skill loader. Entropy does not load these
files automatically. To use them in Entropy, sign in as an Operator or higher
if sign-in is on:

1. Put the reviewed `skills/` directory on the controller host. In the
   project, open **Skills → Skills Hub → Catalogue sources**. Select
   **Local directory**, enter the absolute path to that `skills/` directory,
   then select **Add source** and **Refresh source**.
2. Select the intended **Skill profile**. In **Catalogue**, select
   **Preview skill**. Review the exact text and findings before you select
   **Install pinned skill**. Check the version and profile in **Pinned skills**.
3. Choose that profile in Chat and name the skill, for example
   `$entropy-configure`, in a message. A pin supplies guidance, not new tool
   permissions. To stop using it, revoke the profile grant or uninstall it
   from **Pinned skills**.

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

See the [plugin API and SDK guide](plugin-api.md) for Lua, Wasm, and native
process runtimes. Plugins have their own grants and receipts.

## First-run checklist

`GET /api/readiness` returns ordered steps computed from real state: add a
provider, discover models, choose the orchestrator model, create a project and
optionally add a skill. Each step has a `done` flag, a plain `detail` and a
`view` to open. The `/doctor` slash command prints the same checklist.
