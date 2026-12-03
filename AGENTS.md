# Project Dalinar

Unified GUI for downloading/loading AI models and inference engines, with configurable launch options (e.g. context window), server start/stop, and multi-GPU placement (split across both GPUs or pin to one). See `IDEA.md`.

## Development

Code layout, module seams, test harness, UI conventions and how to run everything: `docs/dev/ARCHITECTURE.md`. Read it before changing code.

## Agent skills

### Issue tracker

Issues and specs live as local markdown files under `.scratch/<feature>/`. See `docs/agents/issue-tracker.md`.

### Triage labels

Default vocabulary: `needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix` (recorded as a `Status:` line in each issue file). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: root `GLOSSARY.md` + `docs/adr/` (created lazily). See `docs/agents/domain.md`.
