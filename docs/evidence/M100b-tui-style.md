# M100b: Terminal panel skins

Worktree: `lane/tuistyle`, based on `8489253`.

## Direction

The operator selected Workshop Powerline as the default and Field Console
as a selectable skin. Workshop uses capped status segments, tool-family
glyphs, an activity indicator, rounded cards, and key chips. Field Console
uses plain segments, thin rules, and a compact footer. Both retain state
words when colour is off.

- [Hermes skins](https://github.com/NousResearch/hermes-agent/blob/main/website/docs/user-guide/features/skins.md):
  separate skin choices from tool activity, banner, and thinking labels.
- [Oh My Posh segments](https://ohmyposh.dev/docs/configuration/segment),
  [colours](https://ohmyposh.dev/docs/configuration/colors), and
  [fonts](https://ohmyposh.dev/docs/installation/fonts): use capped
  segments and do not assume that the terminal has a Nerd Font.
- [OpenCode spinner fallback](https://github.com/anomalyco/opencode/issues/49757):
  select frames that the glyph tier supports.
- `DESIGN.md`, `web/src/lib/themes.js`, and `web/src/lib/toolfmt.js`:
  use the Entropy Night, Entropy Day, and Firehouse tokens, and the same
  built-in tool families and chart colours as the web panel.

## Checks

- Review polish: the regression first failed because the board clipped card
  titles to one line. Both skins now wrap titles to two lines and show fewer
  columns on narrow terminals. Chat labels identify the speaker, blank
  lines separate turns, and `t` expands the dim thinking line.
- Both skins show the context percentage. The bar uses the success colour
  below 60%, warning from 60% to 85%, and error above 85%.
- Approval panels show the tool family, target, and a bounded patch preview
  from the requested edit. A whole-file edit shows new contents because the
  request does not include the prior file. Shell and fetch show the command
  or URL. The panel does not print the raw request JSON.
- The controller sends `remember_options` with each approval. `A` is shown
  only when it advertises `project`, and posts `{"remember":"project"}`
  to the existing approval endpoint. The keyboard check covers an advertised
  project grant, a request without that grant, and ignored repeat or Ctrl
  events.
- RED: The CLI rejected `--skin`. The two original TUI fixtures passed
  after the new rendering and flags were added.
- TestBackend snapshots cover chat and board for both skins in all four
  palettes. Other tests cover colour detection, no colour cells, 16 and
  256 colours, three glyph tiers at 60 columns, very small terminals,
  approval and help text, and static or hidden activity.
- `cargo test -p entropy-cli --locked`: 13 passed and 4 ignored.
  `cargo fmt --all -- --check` and `git diff --check` passed.
- `cargo test -p entropy-cli --locked --bin entropy-cli live_workshop_renders_an_in_flight_delta -- --ignored --nocapture`:
  passed. The no-auth scratch controller used `halogen-v2-abliterated`
  at `http://192.168.50.177:8731/v1`. A Workshop Powerline TestBackend
  frame showed assistant text with `streaming...` before the `Complete`
  frame. The controller sent the model name by completion. A repeat run
  submitted the turn, but did not render an assistant delta with the expected
  word or receive a terminal event before the 75-second test timeout. The
  test did not record whether Halogen accepted that repeat request. A
  subsequent `/v1/models` probe reached Halogen. The saved live frame is
  from a passing run.
- `cargo clippy -p entropy-cli --locked -- -D warnings`: blocked by
  existing `harness` lints, including `empty_line_after_doc_comments` in
  `plugin_api.rs`. With dependencies excluded, the CLI already has a
  `ptr_arg` lint on `open` in `main.rs`. CLI Clippy passed with
  `--all-targets --no-deps -- -D warnings -A clippy::ptr_arg`.

`preview_frames` exported the TestBackend cells to HTML. Playwright
rendered 19 PNGs in `/arboretum/entropy-tui-shots/`: 16 chat and board
previews, an approval box, a help overlay, and `workshop-powerline-live-halogen.png`.

The panel does not show spend. The CLI SDK does not expose the usage
endpoint, and the chat stream does not report cost.

Cargo ran through `build-gate.sh quiet` in a transient user service with
`LimitNOFILE=65536`, two build jobs, and no debug information. `TMPDIR` and the
temporary target were under `/arboretum`. Loopback and Halogen bypassed the
proxy. No package updates were needed; the CLI uses the same `toml` version
already locked for the harness.
