# Unreleased

This file lists changes since [v0.3.0](v0.3.0.md). Copy it into the release notes of the next version.

## Upgrade notes

- **Auto-dispatch starts Ready cards.** Auto-dispatch is on by default, also for existing projects. After you upgrade, every Ready card that can run starts within about 15 seconds. The setting does not exist before the upgrade, so you cannot turn it off first. To keep a card from starting, move it from Ready to Paused before you upgrade. Then turn auto-dispatch off in **Settings > Project workflow > Auto-dispatch**, or move the card back to Ready when you want it to run.
- **Settings are forward-only.** The project settings now have the keys `auto_dispatch`, `max_turns`, `max_minutes` and `max_cost_usd`. An older binary rejects a settings file with unknown keys and cannot read it. Back up the controller state before you upgrade. To go back to an older version, restore that backup.

## Changes

- **Run budget:** Card runs stop at a per-project limit of model turns (default 200), minutes, or recorded cost. The block reason names the limit. Subagents of a card run, recipe steps and scheduled prompts use the same budget. Chat has no limit.
- **Auto-dispatch:** The background sweep starts every Ready card, manual or triaged, with or without an approved reviewer. A finished card goes to Review for you. A card that you released, or whose plan you approved without running, is on hold until you run it.
