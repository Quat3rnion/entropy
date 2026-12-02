# M8 browser battery

Base: `b0dae10`, branch `lane/evidence`. The controller used a separate
SQLite state directory and a Git fixture under `/arboretum`; it did not
use live data. The baseline used the fixed seed with the original browser
tests and interface. `free -g` showed 14 GB available at the baseline
launch, and as little as 2 GB later. The full read pass ran only once.
Follow-up runs selected suites or cases, not a second full battery.

## Commands

```sh
TMPDIR=/arboretum \
ENTROPY_BIN=/arboretum/entropy-wt-evidence-target/debug/entropy-server \
CONTROLLER_PORT=19390 WEB_PORT=19391 GITLAB_MOCK_PORT=19394 \
SCRATCH_DIR=/arboretum/entropy-evidence-browser-before \
WITH_WRITES=1 SKIP_BUILD=1 bash web/test/browser/scratch.sh
```

`SKIP_BUILD=1` used the assets from the earlier scratch-seed check.
For follow-up cases, `SUITES` selects a comma-separated list. `GREP`
selects a substring of a case name. After the CSS changes, a second Vite
preview served the rebuilt assets and proxied the same scratch controller.
`npm test` passed 310 tests; the Vite build succeeded.

## Causes and changes

- Older tests expected inline text now in popovers. They now open the
  popovers and check the same explanations.
- Tool entries now use expandable result rows with a Raw option. Tests
  still check redaction, exact large integers, and plain-text tool output.
  Markdown links to external images do not load those images.
- Model choices now come from loaded provider models. Tests select those
  models instead of typing model names. Test selectors for Refresh, Send
  and counts no longer match unrelated controls.
- The route picker opens a list for the first focused field. Tests close
  that list before using the second field. The Zen test waits for the
  rendered tool count before it checks the summary.
- The session picker also opens its list when it gets focus. Write
  tests close it before starting a session and read the created session
  ID from the response. The review and memory tests wait for the
  selected reviewer and for the map to render the new links.
- The mobile attach menu exceeded the viewport by one pixel. The menu now
  uses the available width of the composer on narrow screens.
- The signed-in mobile header exceeded the viewport by nine pixels. The
  project button now shrinks and truncates before pushing the account
  button off screen.

## Results

The baseline and follow-up logs are in `/arboretum/entropy-evidence-logs`.
Cases marked skipped are not counted as passes. Counts below record only
completed cases.

Triples are pass / fail / skip. A dash means the suite had no follow-up
run at this checkpoint. The follow-up column counts only cases run again;
do not add it to the baseline. For a case run more than once, use its
latest recorded result.

| Suite | Baseline, writes blocked | Follow-up |
| --- | ---: | ---: |
| stacking | 34 / 0 / 0 | 2 / 0 / 0 |
| picker | 9 / 0 / 0 | - |
| ids | 10 / 1 / 0 | 11 / 0 / 0 |
| evidence | 7 / 0 / 0 | - |
| views | 12 / 0 / 0 | - |
| a11y | 16 / 0 / 0 | - |
| enrollment | 7 / 0 / 0 | - |
| workflow | 17 / 5 / 7 | 22 / 0 / 7 |
| explorer | 40 / 2 / 3 | 42 / 0 / 3 |
| markdown | 12 / 5 / 1 | 17 / 0 / 1 |
| navigation | 35 / 0 / 0 | - |
| management | 12 / 5 / 1 | 17 / 0 / 1 |
| orchestrator | 41 / 10 / 4 | 51 / 0 / 4 |
| console | 21 / 2 / 1 | 23 / 0 / 1 |
| uploads | 32 / 4 / 1 | 10 / 0 / 0 |
| routing | 29 / 3 / 1 | 3 / 0 / 0 |
| memory | 47 / 4 / 2 | 4 / 0 / 0 |
| settings | 24 / 6 / 1 | 7 / 0 / 0 |
| alignment | 34 / 0 / 0 | - |
| catalog | 41 / 3 / 1 | 4 / 0 / 0 |
| coherence | 27 / 6 / 3 | 6 / 0 / 0 |
| forge | 31 / 0 / 1 | - |
| git | 30 / 2 / 1 | 2 / 0 / 0 |
| lsp | 11 / 0 / 0 | - |
| capabilities | 17 / 0 / 0 | - |
| concurrency | 10 / 3 / 1 | 3 / 0 / 0 |
| m722 | 12 / 3 / 0 | 3 / 0 / 0 |
| m723 | 8 / 0 / 0 | - |
| m724 | 10 / 0 / 0 | - |
| m725 | 6 / 8 / 0 | 14 / 0 / 0 |
| m726 | 15 / 3 / 0 | 18 / 0 / 0 |
| m727 | 12 / 0 / 0 | 12 / 0 / 0 |
| m728 | 11 / 1 / 0 | 12 / 0 / 0 |
| m729 | 12 / 0 / 0 | 12 / 0 / 0 |
| m730 | 7 / 2 / 1 | 9 / 0 / 1 |
| m731 | 17 / 0 / 0 | 17 / 0 / 0 |
| m732 | 14 / 0 / 0 | 14 / 0 / 0 |
| m733 | 15 / 0 / 0 | 15 / 0 / 0 |
| **Baseline total** | **745 / 78 / 30** | — |

The `m725` to `m733` follow-up used a small group. A first pass exposed
12 failures and one expected write skip. The latest results include the
retest for each of those failures, with the rebuilt assets for `m730`.
The group finished with 123 passing read cases and the one write skip.
All 78 baseline read failures passed a targeted retest. This includes
the revised Markdown assertions: assistant text renders as Markdown;
tool output is plain text and appears in the expanded row.
The `m730` write case also ran on a fresh scratch controller: it failed
with the original assets (369px at 360px) and passed with the rebuilt
assets. This run set up the first owner and turned sign-in on and off.

### Write cases

The shell script changed while the baseline read pass ran. Bash
started a second read pass at the boundary. That pass was stopped, and
the intended write pass ran to completion. The write baseline used the
original assets, but it loaded some revised tests and did not start
from a clean fixture. Do not use it as an original-test baseline.

The independent write pass used `GREP=WRITE ALLOW_WRITES=1`, rebuilt
assets, and a fresh scratch controller. The GitLab write case used a
local fake. Targeted retests passed all five cases that failed in the
independent pass. This is not a second full verification of all cases.

| Suite | Write baseline | Rebuilt write pass | Targeted retest |
| --- | ---: | ---: | ---: |
| workflow | 6 / 0 / 0 | 5 / 1 / 0 | 1 / 0 / 0 |
| explorer | 3 / 0 / 0 | 3 / 0 / 0 | - |
| markdown | 1 / 0 / 0 | 1 / 0 / 0 | - |
| management | 1 / 0 / 0 | 1 / 0 / 0 | - |
| orchestrator | 3 / 1 / 0 | 3 / 1 / 0 | 1 / 0 / 0 |
| console | 0 / 1 / 0 | 0 / 1 / 0 | 1 / 0 / 0 |
| uploads | 1 / 0 / 0 | 0 / 1 / 0 | 1 / 0 / 0 |
| routing | 1 / 0 / 0 | 1 / 0 / 0 | - |
| memory | 2 / 0 / 0 | 1 / 1 / 0 | 1 / 0 / 0 |
| settings | 1 / 0 / 0 | 1 / 0 / 0 | - |
| catalog | 1 / 0 / 0 | 1 / 0 / 0 | - |
| coherence | 3 / 0 / 0 | 3 / 0 / 0 | - |
| forge | 1 / 0 / 0 | 1 / 0 / 0 | - |
| git | 1 / 0 / 0 | 1 / 0 / 0 | - |
| m730 | 0 / 1 / 0 | 1 / 0 / 0 | - |
| **Total** | **25 / 3 / 0** | **23 / 5 / 0** | **5 / 0 / 0** |
