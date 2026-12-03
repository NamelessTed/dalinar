# Strata 0.2.21 (`ghcr.io/niko1221/strata:0.2.21-rocm-gfx120x`), recorded 2026-11-26

What Strata's own programs say about the options they take, recorded from
the installed image for `tests/strata_families.rs` (38):

- `strata-launch-help.txt`: `strata launch --help` (the Terminal Dalinar runs as the entrypoint).
- `strata-inkling-help.txt`: `components/shapes/inkling2/engine/0.1.67-linux-x86_64-hip-rx9070/strata-inkling --help`
  (its `--serve` line is everything the Inkling-2-Mini engine accepts; it exits on anything else with
  `unknown option: ...`).
- `strata-engine-help.txt`: `components/engine/0.1.67-linux-x86_64-hip-rx9070/strata --help` (the
  Qwen3.8-Flash-Next / Qwen3.6 engine; its help is the `generate` usage and doesn't list every serve
  option).
- `source-excerpts.txt`: lines of the Terminal's Python (commit and version at the top) that state
  what the help doesn't: Qwen3.6's KV widths, the resident budget as a Flash-Next setting that
  Strata's own setup writes, Inkling's KV formats on HIP. `strata-hy4` answers `--help` with
  `unknown arg --help`. The last two sections (`params.py (PLAIN, tag v0.2.22)`, `docs/QWEN36.md
  (tag v0.2.22)`) were fetched from the v0.2.22 tag of Niko1221/Strata on 2026-11-27, read-only:
  the image re-pin to 0.2.22 is digest-only here (multi-GB images are never pulled in CI).

Recorded with `podman run --rm --entrypoint sh IMAGE -c '...'`.
