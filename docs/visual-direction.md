# Visual direction: Model Brewery workbench with Hermes operator ideas

Direction recorded 2026-11-29. This is the brief for the second Entropy UI
redesign. No code is changed by this document.

## Model Brewery: exact reusable style

Source of truth is the local checkout at `/home/quaternion/Projects/model-brewery`,
specifically `web/src/app.css`, `DESIGN.md`, `web/src/App.svelte` and the
screenshots in `docs/images/` and `branding/`.

### Tokens (copy these values into the Entropy theme layer)

- Fonts: `--font-sans: 'IBM Plex Sans Variable', 'IBM Plex Sans', system-ui,
  sans-serif`; monospace from the system UI mono stack. Sizes `--fs-xs` 0.75rem,
  `--fs-sm` 0.8125rem, `--fs-md` 0.875rem, `--fs-title` 0.9375rem,
  `--fs-lg` 1.125rem. Body 0.875rem with 1.45 line-height.
- Spacing `--s-1..--s-6` = 4, 8, 12, 16, 24, 32px. Radii `--r-sm` 4px,
  `--r-md` 6px, `--r-tile` 8px, `--r-card` 10px, `--r-pill` 999px.
- Dark palette: `--bg #0d0a14`, `--surface #15111f`, `--surface-2 #1e182b`,
  `--line #2e2643`, `--line-soft #231c33`, `--line-strong #706390`,
  `--text #ece8f5`, `--text-2 #a79dbd`, `--muted #8b81a2`,
  `--accent #b69cff`, `--accent-text #160d2c`,
  `--accent-soft rgba(182,156,255,.14)`, `--focus #d4c4ff`.
- Status: `--ok #3ddc97`, `--warn #f5b544`, `--bad #ff6b7a`,
  `--info #6cb8f5`, with matching translucent tint and border tokens for
  notes.
- Header: `--header-bg rgba(13,10,20,.88)`, 8px backdrop blur, subtle bottom
  border. No general shadows; panels are flat bordered surfaces.
- Motion: `--ease: cubic-bezier(0.2,0.7,0.2,1)`; honour reduced motion.

### Layout language

- Skip link, sticky translucent header with brand mark, horizontally
  scrollable segmented section navigation, text connection status, segmented
  theme control. Active-job strip above the view when work is running.
- Views are a vertical `.stack` of bordered `.panel` sections with consistent
  12/16px header and body padding. Two- and three-column grids collapse to one
  column at 760px.
- Dense tables: small type, 8/10px cell padding, subtle row rules, sticky
  headers, surface-2 hover, local horizontal scroll, and label-per-row
  reflow at 640px.
- Status and guidance are fully bordered tinted tiles, not plain text; badges
  pair label with shape so status is not colour-only.
- Light theme exists with equivalent tokens; geometry and density stay the
  same across themes.

## Community Hermes WebUI ideas to borrow

Verified projects: `nesquena/hermes-webui`, `JPeetz/Hermes-Studio`,
`Ilyassbm/hermes-ui`, `pyrate-llama/hermes-ui`.

- Three-panel workspace: navigation/session rail, central work area, right
  file/activity inspector. Keep distinct surfaces for distinct questions.
- Control Center grouping for settings and session tools.
- Session list with search, projects, tags, pinning and archive; gold pin
  indicators if they fit the palette; context ring as a compact usage cue.
- Streaming activity shown compactly; expandable tool and subagent cards;
  collapsible reasoning cards; queued messages that can be edited, reordered,
  removed or sent immediately.
- Task strip and Kanban with filters by task, source chat, kind and status;
  card links back to its source session.
- Live activity via SSE where available, with run/pause/abort/retry controls,
  expandable job cards, and approvals with a visible receipt afterward.
- Health footer with green/amber/red thresholds.
- Security state as product UI: redacted log snippets, allowlisted previews,
  credential files refused, clear access status. Prefer Tailscale or SSH over
  public exposure. Glassmorphism is one project's aesthetic choice, not a
  requirement; restraint should win.

Sources: https://github.com/nesquena/hermes-webui ,
https://github.com/JPeetz/Hermes-Studio ,
https://hermes-agent.nousresearch.com/marketplace/hermes-ui ,
https://github.com/pyrate-llama/hermes-ui

## Entropy constraints

Keep every current controller endpoint and the rule that a missing check is
`not_run`, never passed. Do not invent data. Trust and policy stay in the
controller; the browser is a management surface only. Preserve keyboard
operation, 360px responsiveness and no fake catalog entries. The previous
redesign and its screenshots live in `/arboretum/entropy-live-redesign/`.
