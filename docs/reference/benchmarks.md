---
title: Benchmark results
description: Inspect the uniform official WebUI benchmark campaign across JavaScript heap, renderer memory, LCP, and server throughput, with 15 cases and explicit provenance limits.
layout: page
outline: false
stateFile: ../.webui-press/generated/benchmark-state.json
---

# Measurements, with their limits

Different measurements answer different questions. Start with browser memory,
then inspect paint timing or server throughput. These results are from the
uniform official campaign and are not a current framework ranking or an overall
performance score. This page presents all 15 configurations in the campaign.

The server snapshot contains **one 20-second measured round per response mode**.
Browser metrics describe **10 isolated runs per configuration**.

<benchmark-explorer :benchmarks="{{benchmarks}}"></benchmark-explorer>

<section class="benchmark-notes" aria-labelledby="benchmark-notes-title">
  <h2 id="benchmark-notes-title">Benchmark notes</h2>
  <p>
    Official campaign results for a 100-todo app, not a current framework ranking.
    The featured WebUI configuration uses Light DOM with Rust and Actix.
  </p>
  <ol>
    <for each="note in benchmarkNotes">
      <li id="benchmark-note-{{note.id}}" tabindex="-1">
        <strong>{{note.label}}</strong>. {{note.description}} {{note.samplingLabel}}
      </li>
    </for>
  </ol>
  <p>
    The campaign covers all 15 configurations from one clean source revision.
    The download is a sanitized extract, not a complete raw-run archive.
  </p>
</section>

## What this snapshot describes

The recorded server workload uses 100 todos, 13 component types, 32 warm
structural variants, and current UTC state materialized per request. It records
64 connections from two load workers against one server process/worker pinned
to one CPU, with one 20-second measured round. Responses retain their natural
byte sizes.

The browser setup identifies Chromium 156.0.8078.4, a 1,440 × 900 viewport,
10 randomized cold-cache navigations, and a fresh foreground
process/context/page per sample. Native occlusion throttling was disabled;
there was no CPU or network throttling. These are lab measurements, not
field Core Web Vitals.

- **JavaScript heap** is recorded after readiness and explicit garbage
  collection. It is only part of browser memory.
- **Renderer private bytes** describe the isolated Chromium renderer process,
  not server RSS. Both memory metrics display MiB, where 1 MiB is 1,048,576 bytes;
  the download retains the original byte values. Some renderer-private samples
  are unavailable; the per-case notes disclose the sample counts.
- **LCP** is pre-interaction largest contentful paint from navigation start,
  in milliseconds. It does not describe interaction responsiveness.
- **Complete and progressive throughput** are requests per second under
  different response modes. The progressive category preserves each case's
  existing behavior, including buffered synchronous routes. A dedicated WebUI
  resumable async data-boundary workload was not measured.

Some server notes report still-rising 128-connection saturation probes.
The displayed measurements remain the 64-connection results, not demonstrated
maximum throughput. CPU/request and server RSS are different measurements;
they are not combined with these five metrics or presented as an overall score.

## Official campaign summary (15 configurations)

Campaign provenance: status `official-uniform`, released WebUI `3.0.4`, all 15
configurations from [`microsoft/webui-benchmarks`](https://github.com/microsoft/webui-benchmarks)
commit `aee2a043de24f124fd9dddae228285f5964f731a` (exact peer framework package
versions are pinned in that commit). Server columns record medians from one
20-second round at 64 connections; browser columns record medians from 10
isolated Chromium 156.0.8078.4 desktop runs. Lower is better for memory and
LCP; higher is better for throughput.

| Configuration | JS heap (MiB) | Renderer private (MiB) | LCP (ms) | Complete (req/s) | Progressive (req/s) | Notes |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| WebUI / Light DOM / Rust / Actix | 2.14 | 42.4 | 52 | 1,741.15 | 1,569.3 | Renderer private: 8/10 runs (2 unavailable) |
| WebUI / Shadow DOM / Rust / Actix | 2.47 | 49.28 | 72 | 1,396.8 | 1,185.75 | 10/10 renderer-private runs |
| WebUI / FAST V3 / Rust / Actix | 4.94 | 52.62 | 72 | 1,049.9 | 681.5 | 10/10 renderer-private runs |
| WebUI / Light DOM / Bun.serve | 2.14 | 38.97 | 52 | 685.65 | 532 | Renderer private: 3/10 runs (7 unavailable) |
| WebUI / Light DOM / Node node:http | 2.14 | 43 | 52 | 556.5 | 488.95 | Renderer private: 9/10 runs (1 unavailable) |
| React | 2.96 | 48.19 | 68 | 490.55 | 286.3 | Renderer private: 6/10 runs (4 unavailable) |
| Preact | 2.37 | 43.67 | 64 | 421.7 | 430.65 | Progressive 128-conn probe +24.4% |
| React + TanStack Router | 3.19 | 48.71 | 68 | 394.7 | 330.95 | Renderer private: 7/10 runs (3 unavailable) |
| Solid | 4.7 | 51.13 | 108 | 328.2 | 247.75 | Complete 128-conn probe +7.2% |
| Vue | 2.71 | 44.34 | 68 | 282.05 | 124.8 | Progressive 128-conn probe +6.5% |
| SvelteKit | 4.89 | 50.9 | 72 | 279.9 | 267.65 | Buffered synchronous route; renderer private: 9/10 runs (1 unavailable) |
| Next.js | 3.75 | 48.18 | 72 | 151.2 | 154.4 | 128-conn probes: complete +21.9%, progressive +6.3% |
| Lit | 2.87 | 57.01 | 60 | 82.95 | 7.95 | Declarative Shadow DOM |
| Nuxt | 3.5 | 47.77 | 76 | 80.55 | 80.7 | Buffered synchronous route; complete 128-conn probe +10.9%; renderer private: 8/10 runs (2 unavailable) |
| Astro + Preact | 2.4 | 44.35 | 88 | 31.45 | 64.25 | Progressive 128-conn probe +6.0%; renderer private: 8/10 runs (2 unavailable) |

### Server latency, CPU, and memory (15 configurations)

The same single 20-second server round per mode (64 connections, 1 CPU) also
recorded per-request latency, CPU cost, peak process RSS, and load-delta peak
RSS (kept separate from the five headline metrics above and omitted from the
sanitized download extract). In particular, `WebUI / Light DOM / Rust / Actix`
retained **90.1%** throughput under streaming (`1,569.3` vs `1,741.15 req/s`)
at `44.62 ms` p95, `0.64 ms/req` CPU, `130.48 MiB` peak RSS, and `36.19 MiB`
streaming load-delta RSS.

| Configuration | Complete p95 (ms) | Complete CPU (ms/req) | Complete peak RSS (MiB) | Complete load-delta RSS (MiB) | Streaming p95 (ms) | Streaming CPU (ms/req) | Streaming peak RSS (MiB) | Streaming load-delta RSS (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| WebUI / Light DOM / Rust / Actix | 42.48 | 0.58 | 118.64 | 68.19 | 44.62 | 0.64 | 130.48 | 36.19 |
| WebUI / Shadow DOM / Rust / Actix | 50.02 | 0.72 | 148.09 | 94.07 | 58.25 | 0.84 | 163.33 | 81.1 |
| WebUI / FAST V3 / Rust / Actix | 68.61 | 0.95 | 135.7 | 72.19 | 98.19 | 1.47 | 178.29 | 105.35 |
| WebUI / Light DOM / Bun.serve | 104 | 1.46 | 167.07 | 92.19 | 136.82 | 1.89 | 268.98 | 168.08 |
| WebUI / Light DOM / Node node:http | 188.95 | 1.8 | 293.7 | 86.85 | 154.42 | 2.05 | 405.29 | 165.57 |
| React | 163.49 | 2.04 | 333.36 | 114.57 | 433.81 | 3.5 | 292.89 | 88.13 |
| Preact | 182.42 | 2.38 | 294.42 | 88.02 | 180.99 | 2.33 | 282.1 | 88.28 |
| React + TanStack Router | 198.16 | 2.54 | 346.95 | 113.16 | 244.21 | 3.03 | 412.63 | 199.97 |
| Solid | 261.11 | 3.06 | 391.07 | 159.63 | 319.08 | 4.05 | 529.77 | 296.56 |
| Vue | 290.01 | 3.56 | 385.97 | 169.5 | 445.68 | 8.04 | 336.59 | 125.23 |
| SvelteKit | 277.58 | 3.59 | 323.83 | 185.07 | 282.42 | 3.75 | 357.88 | 219.79 |
| Next.js | 459.38 | 6.63 | 395.85 | 189.65 | 452.3 | 6.49 | 394.39 | 191.15 |
| Lit | 691.56 | 12.07 | 271.45 | 45.79 | 3,321.62 | 126.16 | 377.71 | 11.14 |
| Nuxt | 535.34 | 12.43 | 447.81 | 217.25 | 514.62 | 12.42 | 476.54 | 247.83 |
| Astro + Preact | 3,243.41 | 32.1 | 433.71 | 176.3 | 1,012.46 | 15.59 | 482.95 | 238.43 |

## What is missing

The [benchmark source](https://github.com/microsoft/webui-benchmarks) records
the complete and progressive SSR reports and the progressive browser report.
The displayed campaign uses released WebUI 3.0.4 and one clean source revision
across all 15 cases; it is not the earlier selective refresh.

The sanitized extract does not embed the complete raw-run archive or every
framework binary artifact. Campaign source revision, fixture digest, WebUI
version, response modes, sampling counts, and methodology are recorded in the
benchmark evidence contract.

One server round cannot estimate run-to-run variability. A MAD of zero in that
record is not a confidence claim. Browser MAD and p95 notes remain descriptive;
without repeated independent server rounds, small differences
must not be promoted as statistically established wins.

## Inspect the data, then measure your application

[Download the displayed data as JSON](/benchmarks/official-results.json).
This generated, sanitized extract includes the 15 displayed cases, the five metrics,
recorded notes, sampling information, and the limitations on this page.
It omits bulk server telemetry and unsupported winner summaries. It makes the
display inspectable; it is **not a complete reproducibility package**.

Use these results to frame questions, not to choose a framework from a single
number. Response size, memory, startup, interaction, and sustained load each need
measurement in your own environment. The [performance guide](/build/performance/)
explains where WebUI moves work and how to evaluate those tradeoffs.
