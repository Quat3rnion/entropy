# Entropy UI design system

This is the single source of truth for building an Entropy operator page. The
code is `web/` (Svelte 5 + Vite). The tokens and classes named here exist in
`web/src/style.css`. The visual brief is `docs/visual-direction.md` (Model
Brewery workbench language). If this file and `style.css` disagree, the CSS is
correct, and this file must be fixed.

Contents: 1 Layout, 2 Tokens, 3 Components, 4 Interaction rules, 5 Testing
contract, 6 New page checklist.

## 1. Layout

### Page shell

```
.chrome (sticky, --z-chrome)
  header.topbar   .menu (<= 760px) | brand | .proj-now | .view-name | .grow | .conn | Theme .seg
  .jobs           active-job strip (.chip per running card)
.app (grid: --rail-w | main | optional --drawer-w)
  nav.rail        "Workspace": RailNav (nav "Views", grouped) | Get started | Projects (switcher + All projects) | Location | In work | Sessions
  main.main       the view (padding --s-4, 12px at <= 760px; isolation: isolate)
  .drawer         card inspector (floats from 1180px down, full sheet at 760px)
footer.foot       health line (sticky bottom, --z-foot)
```

- Views are registered in three places: `web/src/lib/nav.js` (`NAV_GROUPS`;
  `NAV` is the flat list in rail order), `web/src/lib/prefs.js` (`VIEWS`, so
  a stored view survives a reload) and `web/src/App.svelte` (the
  `{#if ui.view === ...}` switch). The browser harness mirrors `VIEWS` in
  `web/test/browser/lib.cjs`.
- The command palette builds "Go to ..." entries from `NAV`, so a new view
  appears there without extra work. The palette and the rail always list the
  same views in the same order.
- The header holds no navigation: Menu (760px or less), brand, the current
  project (`.proj-now`, goes to the project list), the current view's name
  (`.view-name`; the page's `h1` is screen-reader only), the connection
  state and the theme switch. It is one row at every width, and nothing in
  it scrolls.

### Navigation (the left rail)

The left rail (`Rail.svelte`, `nav.rail` "Workspace") is the one navigation
surface. Its first section is `RailNav.svelte`, `<nav aria-label="Views">`:

- Views are grouped, with an `.eyebrow` heading per group (`.rn-group`,
  `.rn-h`). Each view is a `button.rn-item` with `id="view-<id>"` and
  `data-view`. The current view has `aria-current="page"` (tint and a left
  border).
- Keyboard: the nav is **one tab stop** (the current view has
  `tabindex="0"`, the others `-1`). Up, Down, Left and Right move focus,
  Home and End jump, and Enter or Space opens a view. Arrows never open a view
  by themselves. The roving logic is `navMove()` in `lib/nav.js`.
- 760px or less: the rail is a slide-over drawer (`ui.rail`, `.rail.open`,
  `.rail-scrim`, `--z-rail`). The header's Menu button
  (`aria-controls="workspace"`) opens it, and focus moves to the current view
  in the nav. Opening a view, Escape or the scrim closes it, and focus
  returns to Menu. "Skip to projects" and the header project button open it
  at the project search instead.

Groups, and where a new view goes:

| Group | Views | A new view goes here when it is about... |
| --- | --- | --- |
| Work | Board, Plans, Chat, Queue, Activity, Projects | Cards and their flow: planning (including the plan artifacts agents draft for operator review), dispatching, talking to the orchestrator, watching events, and the list of every project |
| Automation | Recipes, Hosts, Skills | Reusable workflows, host runbooks, health checks and instructions |
| Code | Files, Git, GitLab | The project's checkout, its history and its forge |
| Intelligence | Knowledge, Memory, MCP servers, Plugins | What agents know and which services they can use |
| Ops | Sessions, Conversations, Workstations, Stats, Control Center | Running sessions, agent messages, agent workstations, usage statistics and cost, and configuration of the controller and the browser |

- Within a group, order views from the most used to the least used. Control
  Center stays last.
- A group has two to five views. A sixth view in a group means the group
  should be split: propose the split and update this table.
- A setting is not a view. It goes into a Control Center panel (`ui.cc`).

### Page header

Every view starts with one header line. The single `h1` of the page is in the
shell, so a view heading is an `h2` with the large size:

```svelte
<div class="stack">
  <div class="view-head"><h2 style="font-size:var(--fs-lg)">Git</h2><InfoNote topic="the Git view">One sentence: what this page is and who decides.</InfoNote></div>
  ...panels...
</div>
```

If the view needs a project, render `<NoProject text="..." />` when
`!ui.project`. It shows the Get started checklist and the project picker hint.

### Primitives

| Class | Use |
| --- | --- |
| `.stack` | Vertical flow of panels, gap `--gap-section` (16px). `.stack.tight` uses `--gap-in` (8px). |
| `.cluster` | Wrapping row of inline things (buttons, chips), gap 8px, centred. |
| `.between` | Row with space-between (title left, actions right), wraps. |
| `.grid-2`, `.grid-2.wide-r`, `.grid-2.wide-l`, `.grid-3` | Two- or three-column page grids. They become one column at 900px and below (with the rail) and at 760px and below. |
| `.split` | Auto-fit columns of at least 190px, for form fields side by side. |
| `.grow` | Flex child that takes the free space (`min-width: 0`). |
| `.form` | Grid of form rows, gap 12px. `.form.narrow` (with `.narrow`) caps at 64ch. |
| `.inline-form` | Wrapping row of fields that align at the bottom. |

A single-column grid list must set `grid-template-columns: minmax(0, 1fr)`
(or be in the M7.16 list in `style.css`). Otherwise a long title widens the
implicit column past the panel.

### Panel

```svelte
<section class="panel" aria-labelledby="x-h">
  <header><h2 id="x-h">Title <span class="count">3</span></h2>
    <span class="cluster"><button class="btn small">Refresh</button><button class="btn small primary">Add</button></span></header>
  <div class="toolbar">optional filters</div>   <!-- .panel > .toolbar: tinted strip -->
  <div class="body">...</div>                   <!-- .body.flush for tables -->
</section>
```

- `.panel > header` has a minimum height `--head-h`, so headers with and
  without a button line up side by side. Children of `.panel > .body` are
  spaced by `--gap-block`.
- Panels are never nested. Inside a panel use `.item-card` rows, `.note`
  tiles or `details.disclosure`.

### Two-column pages and collapse

- A list with a detail pane uses a page-local grid, for example
  `.forge-grid` or `.browse-grid`: `minmax(0, 1fr) minmax(0, 1.2fr)`.
- Prefer a container query on the view root, so the collapse follows the
  real width (rail and drawer included):
  `[data-gitlab] { container-type: inline-size; container-name: gitlab; }` and
  `@container gitlab (max-width: 900px) { ... one column ... }`.
- The breakpoints in use:

| Width | What changes |
| --- | --- |
| 1600, 1280, 1500 | Header text compaction |
| 1180 | The drawer floats over main |
| 900 | Two-column grids and the Control Center nav collapse |
| 760 | Phone layout, rail sheet, bigger control tokens |
| 640 | Tables reflow to labelled rows; `.kv` becomes one column |

### 360px rules

- Nothing may overflow the document sideways, and the header never scrolls.
  Only these scroll sideways inside themselves: `.seg.scroll`, `.kanban`, `.table-wrap`, `.jobs .chips`,
  `pre`, `.c-strip`, `.md table`, `.mem-scroll`, `.graph-box`, `.pk-crumbs`, `.hm-scroll`,
  `.tree`.
- Controls grow to `--ctl` 40px (touch). Row actions (`.row-acts`) fill the
  row.
- Every `table.data` cell carries `data-label`. Below 640px the header row is
  hidden, and each cell shows its label above the value.
- Text that can be long (paths, refs, shas, remote titles) uses
  `overflow-wrap: anywhere` (`.wrap-any`, `.fr-title`) or `.truncate` with a
  `title`.

## 2. Tokens

All tokens are on `:root` in `style.css`. Never write a raw pixel value where
a token exists.

### Spacing and rhythm

| Token | Value | Use |
| --- | --- | --- |
| `--s-1` .. `--s-6` | 4, 8, 12, 16, 24, 32px | Base scale |
| `--gap-in` | 8px | Between children of one card or row; between cards in a list |
| `--gap-block` | 12px | Between blocks in a panel body |
| `--gap-section` | 16px | Between panels (`.stack`) |
| `--pad-card` | 12px | Inside `.item-card`, `.note`, `.gs` |
| `--pad-panel` | 16px, 12px at 760px or less | Panel header, body and toolbar inset |
| `--row-py` | 8px (12px with `data-density='comfortable'`) | Row buttons in lists |

`.item-card > * + *` already applies `--gap-in`. Do not add margins inside
cards.

### Type

`--font-sans` (IBM Plex Sans) and `--font-mono` (system mono). Sizes:
`--fs-xs` 0.75rem, `--fs-sm` 0.8125rem, `--fs-md` 0.875rem (body),
`--fs-title` 0.9375rem (`h2`), `--fs-lg` 1.125rem (view title). Helpers:
`.xs`, `.small`, `.muted` (text-2), `.faint` (muted), `.eyebrow`
(uppercase label), `.hint` (secondary sentence), `.num` (tabular figures),
`.truncate`, `.nowrap`, `.block`.

### Radii

`--r-sm` 4px (code, chips in lists), `--r-md` 6px (buttons, inputs),
`--r-tile` 8px (item cards, notes, disclosures), `--r-card` 10px (panels,
dialogs), `--r-pill` 999px (badges, counts).

### Control heights

| Token | Desktop | 760px or less | Use |
| --- | --- | --- | --- |
| `--ctl` | 34px | 40px | Field, select, `.btn` |
| `--ctl-sm` | 28px | 34px | `.btn.small`, segmented buttons |
| `--ctl-bar` | 32px | 40px | Header and toolbar controls |
| `--ctl-dense` | 30px | 40px | A combo in a dense console header |
| `--chip-h` | 20px | 20px | Every `.badge`, `.pill`, `.prio`, `.env-name` |
| `--head-h`, `--head-h-sm` | `--ctl`+17, `--ctl-sm`+17 | same formula | Panel header minimum height (main, rail) |

Companion rule (M7.14): a `.btn` in the same row as a field, select, combo or
`.field` takes `--ctl`. This is automatic for `.cluster`, `.toolbar`,
`.between`, `.c-bar`, `.form > div` and `header`, through the `:has()` rule.
Inside `.row-acts`, buttons are `--ctl-sm`.

### Z-index scale (never a raw z-index)

| Token | Value | Layer |
| --- | --- | --- |
| `--z-sticky` | 2 | Sticky table headers and composer, inside `.main` |
| `--z-side` | 10 | Rail and drawer in flow |
| `--z-foot` | 20 | Footer |
| `--z-chrome` | 30 | Header and job strip |
| `--z-drawer` | 35 | Drawer as a floating sheet (1180px or less) |
| `--z-drawer-sheet` | 42 | Drawer as a full sheet (760px or less) |
| `--z-scrim` | 44 | Rail scrim |
| `--z-rail` | 45 | Rail slide-over |
| `--z-popover` | 60 | Combo lists, portaled to `<body>`; `InfoNote` popups (top layer, this value is the fallback) |
| `--z-celebrate` | 65 | Completed-card fireworks canvas (pointer-events none) and its toast |
| `--z-modal-scrim` | 70 | Palette scrim |
| `--z-modal` | 71 | Palette and `.dialog` |
| `--z-skip` | 100 | Skip link |

`.main` is isolated, and the header and footer have `backdrop-filter`, so a
popover inside them is clipped. Popovers portal to `<body>` (see `Combo`).
Modal dialogs use native `<dialog>` (top layer).

### Theme

Dark first. A theme (M7.35) is a full set of the semantic colour tokens below,
defined in `web/src/lib/themes.js` (`TOKENS`, `TOKEN_GROUPS`, `BUILTINS`). The
store applies the active theme as custom properties on `:root` (inline style)
and sets `data-theme` to its mode (`dark` or `light`), `data-theme-id` to its
id, and `data-density`. `style.css` still holds Entropy Night in
`:root, :root[data-theme='dark']` and Entropy Day in `:root[data-theme='light']`,
so the page is correct before the theme script runs.

- **Choice.** `prefs.js` stores `theme` (the fixed mode), `themeFollow`,
  `themeDark` and `themeLight` in `entropy.operator.v2`. Follow system uses the
  dark theme when `prefers-color-scheme` is dark and the light theme otherwise.
  The header Dark and Light buttons switch between the two themes of the pair
  and stop following the system. Control Center → Display has Follow system or
  Fixed, with searchable selects that show swatches. The palette has
  "Theme: <name>" for every theme and "Theme: Follow system".
- **No flash.** The store caches both themes of the pair with all their tokens in
  `entropy.theme.v1` (`cacheOf`). `public/theme-init.js` (an external file, so a
  strict CSP cannot block it) reads the cache and sets the tokens before the
  first paint. It accepts only colour values.
- **Built-ins.** Entropy Night and Day (the original palette), Firehouse Night
  and Day (original), Catppuccin Latte, Frappé, Macchiato and Mocha, Solarized
  Dark and Light, Monokai Classic and Pro, Dracula, Nord, Gruvbox Dark and
  Light, Tokyo Night, Storm and Day, One Dark, Rosé Pine, Moon and Dawn, High
  Contrast Dark and Light. Each cites its published palette in a comment. Where
  an official colour is too faint for text on its background, the palette
  writes `fit(colour, background, ratio)`: the colour moves toward white or
  black only until it reaches the ratio.
- **Contrast rules** (`contrastChecks`, tested for every built-in in
  `test/themes.test.js`): text 4.5:1 (7:1 for a theme with `contrast: 'aaa'`)
  for text, text-2 and muted on the surfaces, accent on bg, accent-text on
  accent, code text, each tone on its tint (tints measured over `--surface`),
  text on each tint, on-bad on bad; 3:1 for focus on bg and surface,
  line-strong on bg, and every chart colour on bg and surface. A new token or a
  new palette must keep the suite green.
- **Custom themes.** Duplicate any theme, edit it (every token, grouped, with a
  live preview and the contrast checks beside the tokens), import and export
  JSON (`{"format": "entropy-theme", "version": 1, "name", "mode", "contrast",
  "tokens"}`), delete. They are stored in this browser only
  (`entropy.themes.custom.v1`); to share one, export the file. Missing tokens
  take the value of Entropy Night or Day, with a warning. Below AA, Save asks
  for a confirmation; a high contrast theme cannot be saved below AAA.

Use only the semantic variables:

- Surfaces: `--bg`, `--surface`, `--surface-2`, `--header-bg` (may be
  translucent), `--scrim` (behind dialogs and the rail sheet)
- Lines: `--line`, `--line-soft`, `--line-strong`
- Text: `--text`, `--text-2`, `--muted`
- Accent: `--accent`, `--accent-text`, `--accent-soft`, `--focus`, `--selection`
- Status: `--ok`, `--warn`, `--bad`, `--info`, `--review`, with the tints
  `--ok-bg`/`--ok-line`, `--warn-bg`/`--warn-line`, `--crit-bg`/`--crit-line`,
  `--info-bg`/`--info-line` and `--review-bg`; `--on-bad` is text on `--bad`
  (an armed button)
- Charts (M7.31): `--chart-1` .. `--chart-6`, one per series in this order.
  They are explicit colours in every theme (Entropy maps them to accent, info,
  ok, warn, review, bad), and they are also the tool family accents (M7.34). A
  chart is inline SVG with a `title`, a `desc` and a "Data table" disclosure;
  colour is never the only way to read a value.
- Code: `--code-bg` (inline code), `--code-text` (`pre`), `--mark-bg` (search
  hits), `--diff-add-bg`, `--diff-del-bg`, `--scrollbar-thumb`,
  `--scrollbar-track`

No colour literals in components. **No shadows.** The older rules have a few
`box-shadow` values: inset accent bars on selected rows, and the running
pulse. After the `/* Companion controls (M7.14)` marker, `box-shadow` and
`drop-shadow` are forbidden, and `test/settings.test.js` fails on them. To
mark a selected or added row, use `border-left: 3px solid` and a tint.

## 3. Components

Svelte components are in `web/src/components/`. Pure helpers are in
`web/src/lib/*.js`, with node tests.

**Item card.** One record in a list.

```svelte
<ul class="plain stack tight"><li class="item-card" data-x={id}>
  <div class="between"><b>{name}</b><span class="badges"><span class="badge" data-tone="ok"><span class="shape" aria-hidden="true"></span>enabled</span></span></div>
  <dl class="kv small-kv"><dt>Origin</dt><dd>...</dd></dl>
  <div class="cluster row-acts"><button class="btn small">Edit</button><ConfirmButton small label="Delete" confirmLabel="Confirm delete" onconfirm={del} /></div>
</li></ul>
```

**Table.** Dense data with sortable meaning.

```svelte
<div class="table-wrap"><table class="data"><thead><tr><th>Card</th><th class="num">Files</th></tr></thead>
<tbody><tr><td data-label="Card" class="wrap"><button class="cell-title">{t}</button><span class="cell-sub">{id}</span></td><td data-label="Files" class="num">3</td></tr></tbody></table></div>
```

`.table-wrap.free` removes the height cap. `tr.grp th` is a group header.
A compact numeric table with sortable headers (`table.data.st-table`, M7.33 Stats) does not reflow at 640px: it keeps its
columns and scrolls sideways inside its `.table-wrap`, so the sort buttons stay usable. Its cells still carry `data-label`.
`tr[aria-selected='true']` is the selected row.

**Tabs.** `<Tabs {tabs} bind:value={tab} label="Git views" idPrefix="git" />`,
where `tabs` is `[{id, label, count?}]`. Render the panel as
`<div id="git-panel" role="tabpanel" aria-labelledby="git-{tab}">`. Roving
tabindex: Left, Right, Home, End. Put the tabs in
`<div class="toolbar">` outside a panel.

**Segmented filter.** For a small set of exclusive choices:
`<div class="field"><span id="s-x">State</span><div class="seg" role="group" aria-labelledby="s-x"><button type="button" aria-pressed={v === 'a'}>a</button>...</div></div>`.
Use `.seg.scroll` when it may not fit.

**Toolbar and filter bar.** A row of filters uses a page-local grid, for
example `.forge-filters` (`auto minmax(0,1fr) auto`, `align-items: end`), so
the labels sit above and the controls share one bottom line. Use
`.catalog-filters` for three equal columns. Board-style filters use
`FilterBar.svelte`.

**Chips and badges.**
- `.badge` (with `.shape`) carries a status. Its tone comes from
  `data-tone="ok|warn|bad|info|unknown|accent"` or `data-status=<card
  status>`. The shape varies, so colour is never the only cue.
- `.badge.plain` is a neutral label. `.badge.wrap` may wrap.
- `.count` is a number beside a heading. `.pill` is a plan state. `.prio` is a
  card priority. `.chip` is a job strip item.
- Groups of chips go in `.badges`.
- A badge that carries a name (a branch, ref, path or remote title) is
  `.badge.wrap`, so a long name breaks instead of pushing the row past
  360px.

**Empty state.** Say what is empty and what to do:
`<div class="empty left"><h3>No stashes</h3><p>...</p></div>` inside a panel
body (`.empty` centred, for a whole panel). A missing endpoint (HTTP 404) is a
`.note.warn` with `role="status"`, not an error.

**Notes.** `.note` plus `.ok`, `.warn`, `.bad` or `.info`. Errors use
`.note.bad` with `role="alert"`. Results use `role="status"`. `.note.slim` is
a compact note.

**Popup notes (M7.25).** An explanation of a control, a panel or a view is an
`InfoNote`, not a paragraph:

```svelte
<header><span class="cluster"><h2 id="x-h">Queue</h2><InfoNote topic="the queue">Cards wait here until ...</InfoNote></span> ...actions</header>
<span class="field-label">Route <InfoNote topic="the chat route" data-chat-route-note>...</InfoNote></span>
```

- Put it directly beside the control, heading or label it explains, but
  outside an `h2`/`h3`, so the heading's name stays the title. `topic` is
  required; the button's accessible name is "About <topic>".
- It opens on mouse hover (300ms delay), click, tap, and Enter or Space. It
  closes on Escape (focus stays on the button), a press outside, and blur. The
  popup is `role="tooltip"` in the top layer and is placed inside the
  viewport (`lib/infonote.js`), also at 360px.
- Content is short inline text (`b`, `code`, `span`). No buttons or links in
  it: an action the operator needs stays visible on the page.
- Extra attributes (for example `data-chat-route-note`) go to the popup, so
  tests can read its text while it is closed.
- **Keep inline, never in a popup:** errors (`.note.bad`), blocking states and
  prerequisites with their action, empty states, warnings about credentials,
  and outcome messages (`role="status"` results) the operator must see
  without doing anything. Everything else that explains goes into an
  `InfoNote`.
- A view heading carries at most one `InfoNote`; the `.view-head` subtitle is
  not used for explanations.

**Dialog.** `Dialog.svelte` (native modal `<dialog>`, top layer, traps Tab,
Escape closes, focus returns to the opener):

```svelte
{#if open}<Dialog title="Restore this run?" onclose={() => (open = false)} label="Cancel the restore">
  <p>What will happen.</p>
  {#snippet foot()}<button class="btn primary" onclick={go}>Restore</button><button class="btn" onclick={() => (open = false)}>Cancel</button>{/snippet}
</Dialog>{/if}
```

Put the actions in `foot`, so they stay visible when the body scrolls.
`data-autofocus` marks the element that gets the first focus.

**Detail panel.** A `.panel` beside the list. Its header has the title and a
`btn small ghost` Close. The body holds `.kv` facts, then sections with `h3`.
A selected list row gets `.sel` or `aria-pressed="true"`.

**Disclosure.** `<details class="disclosure"><summary>Lua source</summary><div class="dbody">...</div></details>`.
Use it for secondary detail. `details.disclosure.flat` is a borderless
variant, and `.inline` is for a compact disclosure in a row.

**Code and diff.** Code is text, never HTML:
`<figure class="diff"><figcaption>path and stats</figcaption><pre tabindex="0">...</pre></figure>`,
with `.ln` for line numbers. `pre` caps at 420px and scrolls. A unified diff uses
`<GitDiff patch truncated />`: a `pre.udiff` with one `.dl` per line and
`data-k="add|del|hunk|meta|ctx"`. Added and removed lines are marked by a tint
and a left border, not by colour alone.

**Graph lanes.** A commit list with a graph uses `GitGraphCell` beside each
row (`.git-list > .git-row`, `.gg`). Lanes come from `layoutGraph()` in
`lib/git.js`. The node sits a fixed 15px below the row top, so rows of any
height line up: the upper SVG has a fixed height, and the lower one stretches
with non-scaling strokes.

**Projects page and grouped sessions (M7.36).** `ProjectsView.svelte` (Work, `?view=projects`) lists every project from one
`GET /api/projects/summary` (`lib/projects.js` maps it): name and folder, branch with a `dirty` or `clean` badge, card counts as status chips
that open the board filtered by that status, running, stalled, active sessions, requests waiting for the operator, last activity, the
7-day cost and the sandbox mode and network. A part the controller could not read is null and shows `unknown`, never 0. The cost is one
`GET /api/stats?project=ID&from=YYYY-MM-DD` per project, loaded only when its row is on screen, three at a time. Search, sort (activity,
name, cost; unknown last) and Show (Active, Archived, All) sit in one toolbar grid: labels above, controls on one bottom line. The
controller has no project archive, so Archive is a browser-only mark (`archivedProjects` in the preferences). Create, enroll and clone
(`ProjectEnroll`) live on this page; the rail's Projects panel keeps the switcher and links here with All projects. In Sessions, scope
"All projects" groups sessions under collapsible project headers (running, unknown and total counts; groups with a running session first)
with a project filter `Combo` and a By project / Flat switch (`sessionsGrouped`). In both layouts a subagent session (`parent_id`) follows
its parent, indented, with a `subagent` badge (`nestSessions` and `groupSessions` in `lib/sessions.js`).

**Markdown.** `<Markdown text={s} label="..." toggle compact />`. It
sanitises with DOMPurify (no script, no `javascript:` links) and redacts
secrets first. Every remote or agent-written text goes through it, or through
`redactText` when shown as plain text.

**Composer.** `ChatComposer.svelte` (`.composer`, `.c-dock` with `.composer-box` and `.c-line`, `.c-act`, `.att-chips`,
`.skill-chips`, `.plus-menu`, `.suggest`). The page passes the `picker` and `meter` snippets for the line. Reuse the component; do not
copy its CSS.

**Chat layout (M7.27).** Transcript first. The console panel is as tall as the viewport allows: one header row (`.c-head`: title,
project, the session switcher, a run-state badge), the transcript (`.chat`, takes the rest), and the composer. Nothing sits between
the header and the transcript: no form fields, no strips. The composer is one bordered box in one row (`.composer-box[data-composer-surface]`):
`+`, a text area that grows from one to six lines, and the actions at the bottom edge: Send, or Stop with Queue before it when there is a
text. Below it is one small line (`.c-line[data-composer-line]`): the model at the start, the context with `compacted N×` at the end. The
line is 24px high; on a phone its two buttons take a press on 44px, into the free space below. Everything that comes and goes (chips, files,
queued messages, errors) sits above the box, so Stop keeps its place while the operator types. Usage, cost, compactions and keys are in
`ChatDetails.svelte`, the panel of the context. Selects that do not change per message live in a
`ChatPop.svelte` panel: a compact button (`.cpop-btn`) that opens a `role=dialog` panel, moves focus into it, and closes on Escape
(focus returns), a press outside or Tab out. The panel stays in the DOM while closed (`hidden`). Do not list every tool or skill as a
chip; counts go in the chat details.

**Context meter (M7.27).** `ContextMeter.svelte` shows the latest context snapshot from the controller (`lib/context.js` formats it):
a 16px ring and `4.2k / 262k · 2%`. Tone: neutral below 75% of the window, `warn` at 75% or more, `bad` at 90% or more; `~` when the
count is estimated. An unknown window shows `4.2k tokens` with a dashed empty ring and no `role=meter`; no snapshot renders nothing,
or `not measured` with `empty="text"` where a value slot is expected. Never show 0 for unknown. The full meter is an `InfoNote` trigger
(`trigger` snippet) whose popup lists model, tokens, window, percent, compactions and the time. `compact` is text only (ring and
percent, or tokens), for places inside another button such as a kanban tile. Read card snapshots once per board load
(`GET /api/projects/:id/context`, `ui.cardCtx`), never one request per card.

**Chat messages (M7.26).** A message is a block: a header row (`.m-head`: role, time, model chip, command and skill badges, which
wrap) above its body (`.m-body`). There is no role gutter. An assistant answer streams from `POST /api/chat/stream`
(`lib/chatstream.js` folds the events into ordered parts): Thinking is a disclosure button (`.think`, open while it streams, closed
after the answer starts), each tool call is a `details.tcall` row (spinner while pending, error tone when the output starts with
`error:`), and an approval is an `.appr` card with Approve and Deny. The list follows
the stream only while it is scrolled to the bottom; otherwise Jump to latest shows. Pass `copy` to `Markdown` to give code blocks a
language label and a Copy button.

**Guide a live run (M81).** Steer interrupts the current turn and starts a new turn. The transcript
keeps the partial answer and marks it interrupted. Queue starts a new turn after the current turn
ends. Each queued message gets its own turn. Enter queues during a run; Ctrl+Enter or Cmd+Enter
steers. When idle, Enter sends. The pending list lets operators edit, move or cancel messages
until delivery. Delivered messages have a `steer` or `queued` role and a delivered label.
The card inspector watches `GET /api/cards/:id/run-stream`. It uses the chat event contract for
thinking, tool results, context, and nested subagents. The guidance field in each subagent block
targets that child session, not its parent.

**Tool calls and raw data (M7.28).** Every tool call is a `ToolCallRow.svelte` (`details.tcall`): in the chat stream, recorded chat
sessions, card run transcripts (`CardTranscript.svelte` in the inspector Overview) and the Sessions view. `lib/toolfmt.js` makes the
summary from the arguments (for example `Read src/lib.rs (lines 1–200)`, `Run cargo test`, `List cards`) and the expanded view per tool
(numbered code with a language, a diff, a terminal block with the exit status, a table, pretty JSON). Blocks longer than 20 lines show
"Show all N lines". A recorded entry is JSON `{name, arguments, output}`; plain text from an older controller is the output of an unknown
tool. Text that an agent writes next to its calls is recorded with the role `assistant_progress` before the tool rows. `chatHistory()` and
`shownRole()` draw it as assistant text in that place; no page shows the role name. Raw machine data (exact arguments, exact output, action JSON) is never visible by default: it shows only after the row's `Raw`
button (`aria-pressed`), with Copy. Editors of configuration JSON are not raw data and stay as they are.

**Tool call families (M7.34).** Every tool call row has the same anatomy, in this order on the collapsed line: the family icon
(`ToolIcon.svelte`, 16px line icon, hidden from assistive technology) in the family accent, the status badge (or the spinner), the summary
built from the arguments (`[data-tool-summary]`), then summary chips (`[data-tool-chips]`: counts, test totals, severities, approval
state) and, for `managed_shell`, the terminal footer chips. The left bar is the status colour (running info, done ok, error bad, denied
and awaiting warn); the accent is only the icon colour, so the accent never carries the status. The summary's `aria-label` reads the
tool, its family, the status, the summary and every chip. `lib/toolfmt.js` owns the mapping (`familyOf`, `FAMILIES`), the per-family
parsers and `summaryChips`; the row draws what they return and falls back to plain text when a parser does not recognise the output.

| Family | Tools | Accent | Icon | Expanded view |
| --- | --- | --- | --- | --- |
| Files | read, glob, grep, symbol_navigation, ast, diagnostics | `--chart-2` | file | numbered code; folder tree; hits grouped by file with `<mark>`; definitions with kind; structural matches or rewrite diff; diagnostics grouped by severity with `file:line` |
| Changes | attributed_edit, write | `--chart-3` | edit | unified diff with +/− counts, formatter notice as a badge |
| Execution | managed_shell, tests, terminal | `--chart-4` | term | terminal with exit badge and sandboxed or unconfined badge; tests add a pass, fail and skip bar with the failing names first (cargo, node:test, vitest or jest, pytest) |
| Git | git_status, git_diff | `--chart-5` | branch | staged, not staged, untracked and conflict groups; one diff per file |
| Forge | forge_status, forge_wait | `--chart-5` | forge | pull or merge request state, live checklist, check durations, links, and failing log tails |
| Web | web_search, provider_web_search, web_lookup, web_fetch | `--chart-1` | globe | result cards (title, host link, path, snippet); a grounded answer card; a fetched page with title, host, HTTP status, excerpt and continuation hint |
| Browser | browser | `--chart-1` | window | page title and address, screenshot, page text |
| Board and work | board_inspect, schedule, session_recover, agent_message, task | `--chart-2` | board | card table; next-run cards; next-action card; message rows (M775) and subagent blocks (M773) |
| Knowledge | memory, dream, skill_view, skills_list, skill_manage | `--chart-5` | book | change list with op and scope; proposals with the new entry as added lines; skill Markdown with its approval state |
| Interaction | question, ask_operator, render, secret_request, notify | `--chart-4` | ask | the answer as pairs (a decline in warn tone; a secret shows only its stored name) |
| MCP | mcp | `--chart-6` | plug | server and tool chips; Markdown, pretty JSON and stored images that open in the image viewer |
| Images | provider_image_generate, provider_image_edit | `--chart-3` | image | generated or edited image (M7.32); edited images also show the source file path |
| Other | anything else | none (muted) | tool | text or pretty JSON |

Families can share an accent; the icon tells them apart. Rules: Raw stays opt-in and
exact; Zen folds every family into the work line; long lists collapse at 20 lines or items with "Show all"; empty output says what is
empty (`No files match '*.zig'.`, `The working tree is clean.`); an error keeps the error tone and gets no chips; links out are http(s)
only, open in a new tab with `rel="noopener noreferrer"`; side by side diffs are an explicit Unified / Side by side choice that shows only
when the row is 720px or wider (container query), and the unified diff is always used below that. A disclosure inside a row is a button
with `aria-expanded`, never a nested `<details>`, so `row > summary` stays the one summary of a row.

**Workstations and terminal footers (M770).** `WorkstationsView.svelte` lists one `.item-card` per agent workstation (`lib/workstations.js` maps
`GET /api/workstations`): a quota bar of home plus overlay against the quota (`ok`, `warn` at 80% or more, `bad` at 95% or more; a missing size
is unknown, never 0), a warn badge when the overlay is unavailable, the terminals, and Reset (part select plus `ConfirmButton`) and Snapshot
(admin). A `managed_shell` row parses the trailing `[terminal NAME · cwd … · env +N · venv … · exit N]` line (`splitShellFooter`) into chips on
the collapsed line and removes it from the output body; a malformed footer stays in the output. Raw keeps the exact output.

**Agent messages and conversations (M775).** An agent message is a `MessageRow.svelte` (`.msgl`, `data-msg-id`, `data-direction`) in the chat
stream, recorded chats, card and session transcripts and the Conversations view, never a generic tool row. The header has `sender → recipients`
(or `→ #channel`), the id, the time when known and, on a sent line, the read state: `✓ delivered`, `✓✓ 2/3 read`, `✓✓ read`. `read_by` lists only
the recipients who read it; `recipients` is the denominator; a `read_at` of null is a read with time unknown. The readers are in an `InfoNote`. The
text is sanitised Markdown clamped to six lines with "more". Files are chips with the size and a download link; a received file shows its inbox
path. Sent lines have the accent bar and tint, received lines the info bar on `--surface-2`, and both carry a "sent"/"received" label. An
`agent_message` call with its messages is a `MessageCall.svelte`: the lines plus Raw for the exact call. `lib/messages.js` pairs a message with
the call that made it (`pairMessages`, `liveCallFor`). In Zen, messages fold into the work line (`· 3 messages`). A `child_card` entry is a
`ChildCardBlock.svelte` (the `.sub` look) with Open card; it stays visible in Zen. `ConversationsView.svelte` is the Ops view, the card inspector
tab and the session detail tab: a thread list with filters beside the thread (reply nesting) and the operator composer (multipart
`POST /api/messages`).

**Zen mode (M7.29).** One browser setting (`ui.zen`, stored with the other preferences) shown as a `ZenToggle` (`aria-pressed`, label
"Zen") in the chat header, the card Transcript and the Sessions transcript header, and in the palette. With Zen on, a transcript shows the
answers only: each run of consecutive thinking blocks and tool calls is one `ZenWork` line (`lib/zen.js` groups and counts them), collapsed by
default, that expands to the same rows. Approvals, errors, Model busy and Stop stay visible; a tool error tints the line. Message headers drop
the time and model chip (they move to the role's `title` and a screen-reader `time`). Zen off renders exactly as without it.

**Chat density (M7.37).** One browser setting (`ui.chatDensity`, `chatDensity` in `entropy.operator.v2`: `comfy` or `compact`, default
`comfy`). It is separate from the board's row `density`. The switch is a `ChatDensityToggle` (a `Compact` button with `aria-pressed`) beside
Zen in the chat header (`.c-modes`), the card Transcript and the Sessions transcript header; the palette has "Chat density: Compact/Comfy"
and Control Center → Display has a Comfy / Compact choice. Comfy is the M7.26 block layout, and its markup must not change
(`test/fixtures/m737-comfy-*.html`). Compact sets `data-chat-density="compact"` on the list (`.chat`, `.ctr-list`, `.transcript`) and
draws each message head with `LineHead.svelte` (`.cl-h`): `HH:MM nick>` in fixed columns (`--cl-time`, `--cl-nick`, `--cl-head`), the
text column beside it, so wrapped text hangs under the text column. The nick is the role (or an agent name), ellipsised, tinted with a tone
from `lib/chatline.js` (user `--accent`, assistant `--info`, system `--warn`, tool `--ok`, actions `--review`; other names hash into
info, ok, review, warn), with a `>` marker for the operator, `*` for the assistant and `:` for other lines. No message cards, borders or
padding blocks; a `--line-soft` hairline between turns; line height 1.4. Thinking, tool rows (one line, the summary ellipsises),
subagent blocks, message rows, interaction and approval cards, openui blocks and images (thumbnails, at most 7.5rem wide) stay inline under
the text column with a left status bar and no box. Badges of the comfy header (streaming, stopped, echo, commands, skills) move to a
`.cl-tags` line at the end of the body; the model and the turn number go to the head's `title` and screen-reader text. Zen stacks on top:
the time is then visually hidden. Below 420px the time is visually hidden too (it stays a `<time>` and in the `title`) and the nick
column narrows. Screen readers hear the time and the role of each line.

**Interactions and openui-lang (M7.31).** An agent request to the operator (question, rendered page, secret) is an
`InteractionCard.svelte` (`.ia`, warn left border while pending), the same in the chat stream, recorded chats, card transcripts, the
inspector and the Inbox dialog. Like approvals, it stays visible in Zen. A ```` ```openui-lang ```` fence in an answer is drawn in place by
`OpenUI.svelte` (`lib/openui.js` parses it); a block that does not parse shows its source and the error. Agent HTML runs only in
`HtmlFrame.svelte`: `sandbox="allow-scripts"` and nothing else, a CSP meta first in `srcdoc`, the theme tokens as CSS variables, and a
`postMessage` bridge checked against the frame's window and a per-frame channel. **Frame policy:** the panel document has
`frame-src 'none'` (`FRAME_POLICY`; the controller sends it as a header, and `blockFrameNavigation()` adds it for other panel servers). A
`srcdoc` frame still loads, but it cannot open another address. A frame that starts to navigate is removed, with "Show the page again". The
same rules apply to `PluginFrame.svelte`. The Linux desktop app blocks inline scripts in every frame. There the page shows without its
controls and says to open the panel in a browser. Do not relax the script policy of that app for the panel. A secret value lives only in its password field until Save.

**Chat images (M7.32).** Every image in a chat, transcript or tool row is a `ChatImage.svelte` (`.cimg`, `data-chat-img`): a skeleton of
the expected box while it loads, the natural size kept once known (no layout shift), and a bordered "Image unavailable" box with the reason
(404, 401, 403, 5xx) and Retry. It loads only controller addresses (`lib/images.js`: `attachment:ID`, `/api/attachments/ID/content`,
`/api/screenshots/shot-<uuid>`; the ID is checked strictly). `Markdown` turns any other image (http, https, data) into a muted line
"External image not loaded" with the address, and never requests it. User files are an `AttachmentList`: image thumbnails 160px high,
other files as chips with size and Download. Pressing an image opens the one `Lightbox` (a `Dialog`, `variant="lightbox"`) with the
other images of the same message (Left, Right, Home, End), Open original and Download. In Zen, a work line shows a strip of 40px
thumbnails of the images its steps made; images in the answer text stay in place.

**Celebrate completed cards (M7.38).** `Fireworks.svelte`, mounted once in `App.svelte`. The store passes every board read to
`doneWatcher()` in `lib/celebrate.js`; a card counts only when the previous read of the same project, at most 30 s earlier, had it in a
status other than done. The first read, a project switch, a failed read and a longer gap only set the baseline, and an optimistic local
move does not count until the controller's read confirms it. One read with several cards gives one show (`burstsFor`: 2 + cards
bursts, at most 8) and one toast ("N cards done", links to the first three). The show is a `canvas` at `--z-celebrate` with
`pointer-events: none` and `aria-hidden`, drawn with `requestAnimationFrame` in the computed `--chart-1`..`--chart-6` colours, soft trails
and gravity, at most 300 particles, the device pixel ratio capped at 2; it lasts about 2.6 s and is removed after. A hidden tab skips or
stops it. The toast is a `.note.ok` in a polite live region above the footer, with links that open the card, and closes after 8 s
(held while hovered or focused). Control Center → Display "Celebrate completed cards" (`celebrate` in `entropy.operator.v2`, on by
default) turns it off; under `prefers-reduced-motion` only the toast shows. With a Firehouse theme the first 0.9 s has a faint
`--info`/`--accent` siren wash at the top (two slow alternations, no flashing) and one burst in the outline of a fireman's helmet. The
browser battery turns it off (`lib.cjs`); a test sets `celebrate: true` to turn it on.

**Firework sounds (M7.39).** `lib/fireworkAudio.js` synthesises the sounds with the Web Audio API; there are no audio files. Each burst
gets a launch whistle (a rising sine sweep with band-passed noise) that ends at the burst, the burst (a low-passed noise crack and a falling
low thump), and a crackle tail (high-passed noise gated by short pops). Each voice goes through a `StereoPannerNode` set from the burst x
(`x * 2 - 1`), a master gain (the volume, default 0.25) and a `DynamicsCompressor` limiter. `planShow` keeps at most 8 voices at once:
bursts first, then whistles, then crackles. A Firehouse show starts with a two-tone siren chirp (0.7 s, centred). The nodes of a voice
are disconnected when it ends; a hidden tab or turning the setting off ends every voice. Control Center → Display "Firework sounds"
(`fireworkSounds`, off by default) shows only while Celebrate is on; its "Volume" slider (`fireworkVolume`, 0 to 1) shows only while
sounds are on. Both are kept in `entropy.operator.v2`. Each dependent setting is a `.sub-setting`, indented one checkbox width (16px +
`--s-2`), so it lines up with the label text of the setting it depends on; a range is a `.range-row` (label, slider, value), without the
text-input box. The `AudioContext` is made or resumed only in a pointerdown or keydown handler (or the checkbox change) while sounds are
allowed; a context that stays suspended plays nothing and reports no error. No sound when the setting is off, under reduced motion, in a
hidden tab, or in the browser battery (`lib.cjs` sets `fireworkSounds` to false; a test sets `fireworkSounds: true`).

**Form rows.**
- A field: `<label class="field"><span>Name</span><input ...></label>`. A
  group: `<fieldset class="field"><legend>`. A checkbox: `.check`.
- Show the validation problem as `<p class="hint bad-t" data-problem>`, and
  disable the submit button until it is empty.
- Pure validators live in `lib/*.js` (for example `envNameProblem`,
  `branchNameProblem`).

**Loaded select.**
- Every ID choice is a `Combo.svelte` fed by data the controller returned:
  `<Combo label="Branch" bind:value={b} options={opts} loading={...}
  error={...} empty="No branches." placeholder="Search branches" />`.
- Options are `{value, label, sub?, keywords?}`. Typed text is never a value.
- A saved value that is not in the list shows through `fallback`.
- With no options, the control is disabled and the reason is shown.

**Rule picker (M7.40).** A tool rule or a tool allowlist is never a plain
text field. Use `RulePicker.svelte`:
`<RulePicker label="Tool pattern" bind:value={r.tool} mode="glob" />`, or
`<RulePicker label="Tool allowlist" multiple bind:values={list} mode="exact" />`.
- It is an editable combobox. It reads `GET /api/tools/catalogue` once per
  project and profile and groups tool names by source. `"mcp-servers"` and
  `"mcp-tools"` show the resources of the `mcp` tool. `serverPattern` limits
  the tools to the matching servers. Retry reads the list for that scope again.
- Typed text stays a valid value, because a pattern can name tools that are
  not listed yet. The entry "Use pattern …" (or "Use name …" for exact
  names) commits it and says what it matches now. A pattern field lists the
  typed entry first; a name field lists known names first.
- The line under the field says what the value matches, with the same rules
  as the controller (`lib/toolcatalog.js` ports `wildcard` and the legacy
  prefix rule from `tool_permissions.rs`). No match says "Matches nothing
  yet"; a missing list says that it cannot show matches. Pass `summaryId`
  and `bind:summary` to render this line in a grid row yourself.
- Modes: `glob` (ordered rules), `literal` (rules saved from an approval,
  read-only), `legacy` (trailing `*` prefix), `exact` (allowlists, probe),
  `host` (ASCII case-insensitive).

**Providers page (M7.40).** The page lists only configured providers: each
card shows its status (enabled or disabled, signed in, key stored, sign-in
expired, signed out, the last test) and all its actions (Edit, Enable or
Disable, Test, Refresh models, Sign in again and Sign out for a signed-in
provider, Delete, capabilities, concurrency). With none, an empty state says
to press Add provider. Add provider opens `ProviderPicker.svelte`: a search
field over the whole catalog (`GET /api/providers/presets`) with the method
(API key, Sign in, Local server, Service account) and badges (`official`,
`unofficial`, `unverified`, `no sign-in here`), plus Custom endpoint.
`presetEntry()` in `lib/management.js` decides them. A preset with `sign_in`
opens `ProviderSignIn` (`begin(id)`); any other entry opens the provider
form with the preset filled in. Only one setup panel is open at a time.
Arrow keys move through the list; Escape closes it and focus returns to Add
provider.

**Error details (M7.40).** An operator sentence has no HTTP status, API path
or cipher name. `plainError()` in `lib/management.js` splits an `api()` error
into the controller message and a detail; show the detail with
`<ErrorDetails detail={...} />` (a "Details" disclosure).

**Two-step confirm.** `ConfirmButton` (`label`, `confirmLabel`, `onconfirm`,
`small`, `danger`). The first click arms it, and it disarms after 5s or on
blur. Use it for every destructive action. Use a `Dialog` when the operator
must read what will change first.

**Plan review (ultra-plan mode, card t_91ba88ec).** `PlansView.svelte` is the
Work view for plan artifacts (`GET/POST /api/projects/:id/plans`,
`GET /api/plans/:id`, `POST /api/plans/:id/{draft,edit,review}`,
`GET /api/plans/:id/card-graph`, `POST /api/plans/:id/generate`). It follows
the Knowledge plans tab: a two-column list and detail, honest loading, empty
and error states, and the Markdown deliverable with its sections, steps,
provenance and spend. The five states (`drafting`, `ready_for_review`,
`approved`, `rejected`, `revision_requested`) show as labelled pills. Every
write carries the revision the panel last saw; a 409 shows the controller
conflict and adopts the server copy. An open edit stays open with its text
(`data-plan-conflict`) and the newer version below it: Save plan sends the
fresh revision, and Use the newer version discards the text. Decisions (approve, reject, request
revision) and card generation are Operator-gated by the route hints; reject
and request revision need a recorded reason, and the reviewer comes from the
signed-in principal, never from the request body. The card-graph preview
renders an approved plan's steps as a ghost graph — the board's `GraphView`
with its `ghost` mode: dashed nodes labelled "proposed", nothing written —
and generation writes exactly the previewed tree, bound to the revision the
preview showed; a stale one is refused with a 409 and adopts the server copy.
After generation the plan records the created card ids and links to the board;
re-running generation is a documented no-op (the controller reuses the same
ids). A plan without steps says generation would write nothing. The pure
rules and the graph adapter live in `lib/planReview.js`.

## 4. Interaction rules

- **Keyboard.** Every view is reachable from the rail nav by keyboard (one
  tab stop, arrows, Enter); at 360px through Menu. Every action is a `button` or a link. Rows that open detail
  are buttons with `aria-pressed`. Tabs use `Tabs.svelte`. Combos support
  Up, Down, Enter and Escape. Focus is visible (`:focus-visible` outline
  2px `--focus`), and it is never clipped: give a scroller padding, or use
  `outline-offset: -2px`.
- **Focus.** After an action that removes the focused element, move focus to
  a stable neighbour. Dialogs return focus to the opener. Drawers and sheets
  close on Escape.
- **Writes go through `submit(fn, okMessage, target)`** in
  `lib/store.svelte.js`. It sets `ui.busy`, records the result in this tab's
  action log, and shows the notice or failure. Disable action buttons while
  `ui.busy`. Show the controller's error text unchanged, near the row that
  caused it (`data-row-error`), not only in the global notice.
- **Errors are visible.**
  - A failed read is a `.note.bad` with `role="alert"` that contains the
    controller message (`api()` throws `path: error (status)`).
  - A write that got no answer (a timeout, a lost connection, a proxy error) is not a failure. `api()` sets `err.unknown`, and
    `outcomeUnknown()` also reads the message text. Show "Result not known" as a warning, read the state again, and never send the write
    again. Give a long operation a timeout above the limit of the controller, a scoped `submit` key, and a "Still running" line.
  - A 404 from an older controller is a status note.
  - A partial result keeps what loaded (`readAll`).
- **Unsaved edits.** Each form with a dirty state calls `registerDraft()` (`lib/unsaved.js`) with a label, `dirty()` and `discard()`.
  `SettingsActions` and `SettingsDraftStatus` do it for their panel. A view, project or Control Center section change then asks once
  before it removes the form. Use `allowDiscard()` for a row change inside one panel. In the card inspector use scope `card` for a form
  inside a tab (a tab or card change asks) and `inspector` for a form outside the tabs (only a card change asks). `dirty()` is false when
  nothing was typed and after a successful save.
- **Saved values can change during an edit.** Keep each field in `lib/settingsDraft.js` (`track`, `rebase`, `conflictOf`): an untouched field
  follows the saved value, an edit stays, and `data-draft-conflict` names the newer value. A form that sends a whole record reads it again
  before the write, and does not write on that press when it changed. A failed read keeps the last options and the choice.
- **A newer version during an edit.** A save of an agent or a memory entry names the version that was read (`before_revision`,
  `expected_updated_at`). On 409, `mergeEdit()` (`lib/editConflict.js`) keeps the changed fields and takes the newer values of the others, and
  `EditConflict.svelte` shows what changed, gets the focus and offers "Use the newer version". The next save names the version that is shown. A
  deleted memory entry (404) is never created again: `MemoryDeleted.svelte` says so and offers a copy of the text.
- **Approval of outside text.** `SkillSource.svelte` shows a skill proposal, and the preview before an import, as its exact, unredacted source
  with the front matter. Hidden and direction-changing characters are marks (`sourceParts()` in `lib/catalog.js`). The rendered view is second.
- **New passwords.** Show `PASSWORD_HINT` under each new password field and check with `shortPassword()` (`lib/auth.js`). A sign-in form has no
  minimum. On 429 and 503 it shows the text of the controller and keeps the name and the password.
- **Chat text.** A session draft is on the controller; only Discard draft and an accepted send delete it, so New chat keeps it. Text without
  a session stays in tab memory for its account and project (`unrecordedText()` in `lib/chatDraft.js`), never in browser storage or a URL. An
  accepted send, New chat in the blank chat and a sign-in change clear it.
- **Results on a phone.** While the card sheet covers the page, `App.svelte` gives its result region to the inspector (`outcome`), so
  the operator sees and hears each result. Do not put a second message system in a tab.
- **Prerequisites are actionable.** When a view needs data from another
  surface to work (a token, an enrolled directory, a provider, an installed
  server), it says what is missing and renders an actionable link to that
  surface. Examples: the Git view's "Open Project location" button
  (`goTo('settings:location')`), the GitLab lists' Retry, and the Language
  servers empty state with its install command. A bare "unavailable" hint is
  not enough. A failed read that blocks a section is a `.note.bad` with
  `role="alert"` and a Retry button; a missing endpoint (HTTP 404) stays a
  `.note.warn` status note.
- **Credential grants are warnings.** A setting that lets agents use a
  credential (a provider capability, a plugin capability, a trusted MCP
  server) carries a `.note.warn` that says so, near the control.
- **Roles (M7.30).** When sign-in is on, an action the signed-in role cannot
  use is disabled, with a `RoleNeed` note beside it ("Needs the admin role").
  Use `need(method, path)` from the store; `lib/auth.js` mirrors the
  controller's role table. With sign-in off every action stays enabled. A 403
  that still arrives shows the controller text in the normal error note; a 401
  returns to the sign-in screen (`api()` reports it) and keeps the view.
  Provider OAuth is an exception: it always requires an authenticated operator.
  Show the vendor's verification link and user code, or the browser sign-in
  link and a paste field. Access and refresh tokens stay on the controller.
- **Capacity is not failure.** A request the controller refused because a
  limit is reached (a provider at its concurrency cap: "Model busy") is
  warning-toned (`.note.warn`, `data-tone="warn"`), apart from real failures,
  and says how to retry or where to change the limit.
- **No fake data.** Never invent rows, counts or defaults the controller did
  not send. A missing check renders `not_run` (`.state.not_run`), never
  passed. Unknown is shown as unknown.
- **No typed IDs.** Card, project, session, branch, item and iid choices come
  from loaded lists or rows. Query values go out raw (the controller does not
  percent-decode); send only values that pass the page's raw-safety check.
- **Untrusted text.** Remote, agent and git content is data. Render it as
  sanitised Markdown or as text in `pre` or `code`. Never use `{@html}` on it.
  Open external URLs only through `safeUrl` links with
  `rel="noopener noreferrer"`.
- **Destructive actions** need two steps (`ConfirmButton`) or a dialog that
  states the effect. Say plainly what the UI will not do, and why.
- **Z-index** only from the scale. **No shadows.** **Motion** respects
  `prefers-reduced-motion` (global rule).
- **Polling:** the store polls every 5s (`startPolling`). Page data that is
  not in that loop loads on mount, and on a project change through a guarded
  `$effect` plus `untrack`. Every async read keeps a token, so a late answer
  for another project or filter is dropped.

## 5. Testing contract

- **Unit (node).** `npm test` runs `node --test test/*.test.js`. Every pure
  helper in `src/lib/*.js` has tests in `test/<name>.test.js`. No DOM.
- **Browser.** `npm run test:browser` runs `test/browser/run.cjs`. Suites
  are in `test/browser/suites/*.cjs` and are registered in `run.cjs`. Each
  test is
  `{name, viewports: ['desktop','tablet','mobile'], needs: ['project','cards'], writes, allowResourceErrors, noWaitRows, boardMode, fn}`.
  - Viewports: desktop 1440x900, laptop 1181, tablet 1024x768, portrait
    768x1024, mobile 360x800.
  - Non-GET `/api` requests are aborted, and the test fails unless
    `ALLOW_WRITES=1`. Tests named `WRITE ...` with `writes: true` run only on
    a scratch controller (`test/browser/scratch.sh` with `WITH_WRITES=1`).
  - Mock the controller with `page.route` (the `json` helper is in
    `_shared.cjs`) for success paths that a scratch controller cannot
    produce. Prefer real scratch data when it is practical.
- **Guards (`suites/alignment.cjs`).**
  - Companion controls share a height (`checkRows`).
  - Table cells carry `data-label`.
  - `layoutAudit`: nothing sticks out of its card, no box scrolls sideways by
    accident, badges in a row share a baseline, and Get started steps share
    a column.
  - Panel headers share `--head-h`.
  - No document overflow at any viewport (`noOverflow`).

  - Rail navigation: the header has no view tabs and never scrolls sideways
    at 360, 600, 768, 1024 and 1440. The rail groups match `NAV_GROUPS`, with
    one current view and one tab stop. Every view is reachable by keyboard,
    through Menu at 360px.

  Add every new view to the view lists there, and to `VIEWS` in `lib.cjs`.
  Tests open views with `t.go(view)` (it opens the rail drawer on mobile),
  never by clicking `#view-<id>` directly.
- **Screenshots.** `t.shot('<prefix>-<what>-<vpName>.png')` writes to
  `SHOT_DIR` (for example `/arboretum/entropy-<task>/`). The prefix is short
  and per suite (`gl-`, `co-`, `git-`). Failures are saved as `FAIL-*.png`.
- **Evidence.** `docs/evidence/M<x>-<topic>.md` contains: what was built (a
  table), backend facts the UI follows, the exact commands with real output
  (npm ci, npm test, npm run build, the scratch run with both passes, the
  read-only live run), test coverage, screenshot paths, files, and caveats.
  Do not round or invent numbers.

## 6. New page checklist

1. Choose the view's group from the table in "Navigation", then add it to
   `NAV_GROUPS` (`lib/nav.js`), `VIEWS` (`lib/prefs.js` and
   `test/browser/lib.cjs`), and the `App.svelte` switch. Add the heading to
   `suites/views.cjs`, and the view to the `alignment.cjs` view lists.
2. Put pure logic (query building, validation, view models) in
   `lib/<page>.js`, with `test/<page>.test.js`.
3. The root is `<div class="stack" data-<page>>` with a `.view-head`. Use
   `NoProject` when the view needs a project. Add a container (`[data-<page>]
   { container-type: inline-size }`) if it has a list and detail.
4. Build each section as a `.panel` with `header` and `.body`. Lists are
   `.item-card`, `table.data` (with `data-label`) or a page-local grid list
   with `minmax(0, 1fr)`.
5. Every read has loading, empty, error and 404 states. Every write goes
   through `submit` and shows its error in the row. Destructive actions use
   `ConfirmButton` or a `Dialog`.
6. ID choices use `Combo` from loaded data. Remote text uses `Markdown` or
   plain `pre`/`code`.
7. New CSS goes in one commented block at the end of `style.css`, under the
   milestone name. It uses tokens only: no raw z-index, colour or shadow. Add
   any sideways scroller to the allow list in `layoutAudit`.
8. Tests:
   - a suite `suites/<page>.cjs`, registered in `run.cjs`;
   - mocks for read and success paths;
   - error and empty states;
   - a `noOverflow` check at mobile;
   - screenshots at desktop and mobile;
   - a `live read-only` test;
   - `WRITE` tests for real writes.
9. Run `npm test`, `npm run build`, the scratch battery (both passes) and the
   live read-only run. Write the evidence file. Update `web/README.md`.
