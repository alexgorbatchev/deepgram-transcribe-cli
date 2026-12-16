---
name: deepgram-transcribe
description: Use when operating deepgram-transcribe to transcribe audio, inspect transcription costs, manage cached responses, or manage ffmpeg.
author: alexgorbatchev
metadata:
  created_on: 2026-10-01 21:03
  last_modified: 2026-12-16 05:38
  status: current
---

## Workflows

```bash
deepgram-transcribe transcript create interview.opus > interview.md
deepgram-transcribe transcript create interview.m4a -t Envoy -t 'Alex,Harvey' -o notes.md
deepgram-transcribe transcript create session.opus --format json > session.json
deepgram-transcribe transcript create session.opus --trim-mode silence --silence-threshold=-35dB
deepgram-transcribe job list --limit 10
deepgram-transcribe job inspect interview.m4a
```

## Billing, credentials and cache

- Uploads are paid. Each upload is one attempt, never retried or redirected; a cancelled or failed request may still have been billed, so do not rerun blindly.
- `DEEPGRAM_API_KEY` supplies credentials when `--api-key` is empty. A cache hit or a recording with no detected speech needs no key; a fresh request without one fails after preparing audio and before uploading.
- Cache lookups match the audio contents. An exact hit needs the same model, language, diarization, keyterms and preparation options; otherwise any cached response for the same audio is served, and the output reports the cached request's model, language, diarization, keyterms and cost, not the ones asked for. `--force` requests a fresh, billable transcription and updates storage; `--no-cache` skips cache and history reads and writes. Cache and history write failures only warn.
- A preprocessed cached response without recorded kept ranges cannot be mapped to the original timeline: `--format json` treats it as a miss and transcribes again (billed) with a `WARN:` line; Markdown serves it with a warning that its times may be on the trimmed audio.
- The cache directory is `--cache-dir`, else `$XDG_CACHE_HOME/deepgram-transcribe`, else `~/.cache/deepgram-transcribe`. `cache clear` deletes cached responses and job history there without prompting.

## Audio preparation

By default the recording is trimmed to speech before upload. `--trim-mode vad` (default) uses the built-in Silero model on a 16 kHz mono decode; `silence` keeps everything outside ffmpeg `silencedetect` silences; `none` uploads the whole recording. Each kept range is widened by `--trim-padding`. Prepared audio is uploaded as 16-bit FLAC, and only when trimming made it shorter; `--no-mono` keeps every channel of trimmed audio, and `--no-preprocess` uploads the original file. `--vad-*` flags fail unless the mode is `vad`, `--silence-*` flags unless it is `silence`, and `--trim-padding` with `none`.

When no speech is found, a warning is printed and nothing is uploaded, billed, cached or recorded: the transcript is empty, and JSON has `request_id` `""`, `transcribed_duration` and `cost_estimate_usd` `0`, `kept_ranges` `[]`.

Preparation needs ffmpeg and ffprobe 4.4 or newer, from `PATH` or the managed directory `$XDG_DATA_HOME/deepgram-transcribe/bin` (`~/.local/share/...`; `LOCALAPPDATA` on Windows). Missing, outdated or unparseable versions warn and upload the original audio; a processing error with usable ffmpeg fails the command. Temporary audio goes to `TMPDIR` and is removed on success, error and Ctrl-C/SIGTERM, but not SIGKILL. `dependency install` and `dependency update` run the host package manager (Homebrew, apt-get, pacman, dnf, winget or Chocolatey) and can change system packages.

The estimated charge is Deepgram's reported duration times the channel count it reports, else the upload's channels, else one.

## Output and errors

Transcripts are Markdown (metadata table, timestamped speaker turns) or `--format json`, identical in both modes, on stdout or `--output` (creates parents, overwrites). Every time is in seconds on the original recording's timeline, even after trimming. A segment without a speaker is `Speaker unknown` in Markdown and `null` in JSON, distinct from speaker 0.

`AGENT=1` (`true`, `yes`, any case) selects compact output: TSV listings, `key: value` details, and `INFO:`/`WARN:`/`OK:`/`ERR:`/`HINT:` diagnostics. Progress, warnings and errors go to stderr. Exit 0 on success, 1 on error, 130 on Ctrl-C or SIGTERM. Error text other programs parse stays stable: `unknown flag: `, `unknown command`, `no Deepgram API key`, `deepgram API returned HTTP <status>: `, `executing request to Deepgram: `, `preparing audio for upload: `.

### JSON transcript (`--format json`, schema 1)

One indented JSON object and a newline. `schema` changes only when a field is removed, renamed or changes meaning.

| Field | Type | Meaning |
| :--- | :--- | :--- |
| `schema` | number | `1` |
| `source.filename` | string | Base name of the input file |
| `source.size_bytes` | number | Input file size |
| `request_id` | string | Deepgram request ID; empty when nothing was uploaded |
| `model` | string | Model of the request that produced the transcript (`nova-3` when empty); the cached request's on a content-only hit |
| `language` | string | Language of that request; empty for content hits on responses cached without one |
| `diarized` | bool | Whether that request labeled speakers |
| `duration` | number | Original recording length |
| `transcribed_duration` | number | Duration Deepgram processed and bills; 0 when nothing was uploaded |
| `cache_hit` | bool | Served from the local cache |
| `cost_estimate_usd` | number or null | List-price estimate; null for models without a published rate |
| `kept_ranges` | array or null | `{start, end}` ranges of the original that were uploaded; null when nothing was cut, empty when no speech was found |
| `transcript` | string | Full text of the first channel's best alternative |
| `words[]` | array | `word`, `punctuated_word`, `start`, `end`, `confidence`, `speaker` (null when not diarized) |
| `utterances[]` | array | `start`, `end`, `confidence`, `speaker` (null when not diarized), `transcript` |

`words` and `utterances` are empty arrays, never null. A cache hit and a miss produce the same document apart from `cache_hit`.

## Commands and flags

Global: `--api-key` (string, default empty; falls back to `DEEPGRAM_API_KEY`), `--cache-dir` (path, default unset), `--help`, `-h` (bool, default false), and on the root only `--version`, `-v` (bool, default false; prints the bare version).

`deepgram-transcribe transcript create <audio-file>` (`deepgram-transcribe transcript` is its group). MIME types are inferred for mp3, m4a, mp4, wav, flac, ogg and aac; others, including opus, upload as `application/octet-stream`. Flags:

- `--term`, `-t`: repeated string, default unset; comma-separated or repeated keyterms.
- `--terms-file`: path, default unset; one keyterm per line, blank and comment lines skipped.
- `--no-tech-terms`: bool, default false; drop the built-in engineering keyterms.
- `--model`, `-m`: string, default `nova-3`. `--language`, `-l`: string, default `en`.
- `--output`, `-o`: path, default unset (stdout).
- `--format`: string, default `markdown`; `markdown` or `json`.
- `--force`, `-f`: bool, default false. `--no-cache`: bool, default false. `--no-diarize`: bool, default false.
- `--no-preprocess`: bool, default false. `--no-mono`: bool, default false.
- `--trim-mode`: string, default `vad`; `vad`, `silence` or `none`.
- `--trim-padding`: float64, default `0.3` seconds.
- `--vad-threshold`: float64, default `0.5`, speech probability in (0, 1).
- `--vad-min-speech`: float64, default `0.25` seconds.
- `--vad-min-silence`: float64, default `1` second.
- `--silence-threshold`: string, default `-30dB`, ffmpeg noise level.
- `--silence-duration`: string, default `2.0` seconds.

`deepgram-transcribe job list` (`deepgram-transcribe job` is the group) lists recent jobs with date, file, duration, channels, model, cost and request ID; unresolved charges show `not billed yet`. `--limit`: int64, default `0`; zero or negative lists all. `deepgram-transcribe job inspect <audio-file|request-id>` matches audio by contents or a request ID; agent key `preprocessing_requested` says whether prepared audio was uploaded. History commands query the Deepgram management API for pending charges when credentials are available.

`deepgram-transcribe cache status` prints the cache directory and reusable response count; `deepgram-transcribe cache clear` deletes responses and history (`deepgram-transcribe cache` is the group).

`deepgram-transcribe dependency list` shows ffmpeg and ffprobe status (`ok`, `outdated`, `not installed`, `version unknown`); `deepgram-transcribe dependency install` installs missing or outdated ones; `deepgram-transcribe dependency update` reinstalls through the package manager (`deepgram-transcribe dependency` is the group).

Also: `deepgram-transcribe help`; `deepgram-transcribe skill` prints the skill install command; `deepgram-transcribe skill install <dir>` Git-installs the skill into `<dir>/deepgram-transcribe`, refusing an existing one, and prints `installed: <path>`. `deepgram-transcribe completion` has `deepgram-transcribe completion bash`, `deepgram-transcribe completion zsh`, `deepgram-transcribe completion fish` and `deepgram-transcribe completion powershell`, each with `--no-descriptions` (bool, default false).

## Contributing fixes

When you verify a bug in this tool or a mismatch between this skill and the tool, fix it in
<https://github.com/alexgorbatchev/deepgram-transcribe-cli> with a regression test that fails without the fix, and open a
pull request. Use a minimal sanitized reproduction; keep raw logs, transcripts, credentials, private
endpoints and caller data out of the pull request.
