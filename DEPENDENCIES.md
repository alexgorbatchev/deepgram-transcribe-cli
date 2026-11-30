---
created_on: 2026-10-14 19:12
last_modified: 2026-11-30 14:00
status: current
---

# Dependency replacements

Source: [Alex Gorbatchev's deepgram-transcribe-cli](https://github.com/alexgorbatchev/deepgram-transcribe-cli), MIT. Its full original license is retained. Reusable service, audio selection, cache, costs, vocabulary and Markdown functionality lives in the internal `crates/deepgram-transcription` package in this repository's Cargo workspace.

| Go dependency or primitive | Rust replacement | Purpose |
| :--- | :--- | :--- |
| Cobra/pflag | Clap 4 through `cli-command-kit`, clap_complete 4 | Native typed arguments and shell completion. |
| cobra-help-tree | `cli-command-kit` | Human/agent help, skill pointer and installer and display-path folding. |
| godeps | `cli-deps` | Native command runners, managed child PATH, version checks and explicit host-package operations. |
| Table formatting | comfy-table 8 | Terminal tables; agent mode uses TSV and key/value records. |
| Go context and signal notification | Tokio 1 / tokio-util 0.7 | Native SIGINT/SIGTERM and request cancellation. |
| Time | Chrono 0.4, Jiff 1 | History timestamps at their stored offset; local time and zone names. |
| Concurrent cost refresh | Futures 0.3 | Ordered, bounded asynchronous billing requests. |
| govad | `deepgram_transcription::vad` | The same Silero VAD v5 network and weights, bit-compatible segmentation. |
| SDK, JSON, hashing and audio/cache/report services | `deepgram-transcription` | Concrete Reqwest/Serde/SHA2/Tempfile APIs; see its dependency notes for the evaluated Deepgram SDK limitation. |

Native dependencies are locked in `Cargo.lock`. No Go runtime, SDK adapter or live package installation is included in verification.

Intentional differences from the last Go revision: segments without a speaker remain unknown instead of becoming speaker 0; cache status counts actual responses and raw responses are not listed as jobs; new cache entries are private to the user; history refresh limits concurrency; redirects are refused for paid uploads; unknown subcommands and help targets are rejected instead of printing help; cancellation exits 130; Markdown table cells escape `|`; printed text folds the home directory and joins line breaks. `skill install` is an addition.
