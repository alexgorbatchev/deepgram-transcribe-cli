---
created_on: 2026-10-14 19:12
last_modified: 2026-11-30 14:00
status: current
---

# Deepgram transcription CLI

This repository provides `deepgram-transcribe` and its internal `crates/deepgram-transcription` package in one Cargo workspace; `cli-deps` and `cli-command-kit` resolve from pinned GitHub revisions. The final Go implementation is on the `go-legacy` branch. Consult parent instructions and the applicable CLI, documentation and language skills before implementation.

## Commands

- Prepare development dependencies: `just setup`.
- Run: `just run cache status`.
- Agent mode: `just run-ai cache status`.
- Test: `just test`.
- Format and lint: `just lint`.
- Coverage and strict documentation: `just check`.
- Optimized executable: `just build`, producing `bin/deepgram-transcribe`.
- CI (`.github/workflows/ci.yml`) runs `just check` for pull requests and pushes to `main`. A `v*` tag runs `release.yml`, which publishes one archive per target, `deepgram-transcribe_<version>_<os>_<arch>` with Go platform names, and `checksums.txt`.

## Architecture

- `src/args.rs`: Clap tree, help options and parse-error wording. `src/lib.rs`: dispatch, injected `Context` and exit codes.
- `src/transcript.rs`: the steps of `transcript create`. `src/history.rs`: `job` verbs. `src/dependencies.rs`: ffmpeg and ffprobe, and their version banners. `src/output.rs`: human and agent output. `src/clock.rs`: stored and shown local times.
- `crates/deepgram-transcription`: `audio` (probe and prepare), `trim` (kept ranges and spans), `vad` (Silero VAD inference), `stream` (piped programs), `timeline`, `cache`, `service`, `cost`, `terms`, `markdown` and `transcript_json`.

## Contracts

- Use native Clap parsing and shared command-tree help. Resolve runtime environment only after parsing and metadata handling; help, version, skills, completion and bare groups must work offline without cache, program discovery or credentials. Human help hides `skill` and `completion`; agent help lists them.
- Keep stdout strictly the requested report, transcript or metadata. Progress and warnings belong on stderr; the entrypoint prints each returned runtime error once without usage. Preserve raw version plus newline, exit 1 on failure and 130 on cancellation.
- Other programs parse the error text `unknown flag: `, `unknown command`, `no Deepgram API key`, `deepgram API returned HTTP <status>: `, `executing request to Deepgram: ` and `preparing audio for upload: `. Keep it stable.
- `skills/deepgram-transcribe/SKILL.md` is the only copy of the skill; `skill` prints where it is published and the binary never carries it. Update that file and its metadata in the same change as commands, arguments, flags, defaults, environment, output or side effects. Keep the live interface and help-alert tests complete.
- Keep all transcript and history operations in the internal library's native APIs. A reusable cache hit requires a response; preserve its original paid record and model/vocabulary metadata. `--force` bypasses reads; `--no-cache` bypasses all reads and writes. History refresh must retain a stored response and remain bounded to eight concurrent requests.
- Never retry or redirect paid audio uploads. A cancelled/failed response does not prove the service avoided charging. Send only the documented request options.
- Cache files written by every earlier version, including the Go ones, must stay readable, and exact cache keys must keep matching them: `request_key` and `PreprocessOptions::fingerprint` hash the same bytes as the last Go revision.
- Every time written in any output format is on the original recording's timeline: map responses with `Response::on_timeline` before formatting, and store the upload's timeline with every cached response. A cache hit and a cache miss produce the same JSON document apart from `cache_hit`. Increment the JSON `SCHEMA_VERSION` when a field is removed, renamed or changes meaning, and keep the document's bytes stable otherwise.
- Keep trimming exact by construction: cut decoded samples, and never derive kept ranges from a filter that does not report what it removed. Upload prepared audio only when trimming made it shorter; never re-encode a recording only to merge its channels. Estimate cost with the channels the response reports, then the upload's, then one. A recording without speech is not uploaded, billed, cached or recorded, and needs no key.
- Report byte changes separately from duration. Missing/outdated tools or probe errors fall back to original audio; processing errors and cancellation fail. Retain RAII cleanup across upload, output and cache errors.
- `JobRecord::preprocessed`, labeled `preprocessing_requested`, records whether prepared audio was uploaded. Use the selected upload path for MIME detection.
- Derive managed child PATH without modifying process-wide environment. Invoke host package managers only for explicit dependency install/update. Keep native paths for filesystem work and shared home folding for display.
- For executable behavior changes, add or update meaningful behavioral tests and apply the coverage scope and metrics in the `programming` skill. Keep red/green and genuine source-disable/byte-exact-restore evidence under `.tmp/`; scope formatting to this package.
- Use local HTTP fixtures, isolated caches and injected program runners. Never make paid API requests, install packages, read user credentials or run actual preprocessing as an automated-test shortcut.
- Never publish releases, tags, packages or deployments automatically without explicit user authorization. Keep standing rules here and migration evidence separately.
