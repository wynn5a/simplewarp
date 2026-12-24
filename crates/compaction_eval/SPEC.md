---
id: compaction-eval
type: module-design
title: Compaction Evaluation (compaction_eval)
parent: architecture
status: active
---

## Responsibility

Measures how well agent-mode context compaction works, so that a change to it can be compared with
what was there before. It is a development tool: the app does not depend on it. It runs the
production rules ([`agent-harness`](../agent_harness/SPEC.md)) and the production cut, prompt and
replay ([`local-inference`](../local_inference/SPEC.md)); only the controller's trigger is
re-implemented, in `simulate`, and has to follow `app/src/ai/blocklist/controller/compaction.rs`.

## Layer 1: `offline`

```sh
cargo run -p compaction_eval -- offline --compare crates/compaction_eval/baseline.json
cargo run -p compaction_eval -- offline --local     # also the app's own conversations
cargo run -p compaction_eval -- offline --save crates/compaction_eval/baseline.json
```

Replays each conversation request by request in simulated windows, and reports invariants (pairing,
stable replay, stable prefix), sizes before and after each compaction, the estimator against a
real tokenizer, user messages kept word for word, and an input cost proxy (cached input 0.1,
new input 1.25, summary input 1). It is deterministic, takes seconds and uses no network.

Summaries are a fixed 1,200-token stand-in, so layer 1 says nothing about summary quality. The
reference is `o200k_base`, an approximation for models that are not OpenAI's. The overhead leaves
out rules, skills and MCP tools. A conversation is replayed as if its provider were sent reasoning
back only when its reported context fits that better. Most conversations here are too small to
compact at 200k, hence the smaller windows.

`baseline.json` holds the synthetic results of the current behaviour. Save it again in the change
that alters them on purpose.

## Layer 2: `retention`

```sh
cargo run -p compaction_eval -- retention           # expected cost only
cargo run -p compaction_eval -- retention --run --cases corrections --repeats 1
```

Compacts a synthetic conversation 1, 3 or 5 times with a real model, asks for facts planted in it,
and grades the answers by string matching. `full` never compacts and is the ceiling; `blind` sees
no conversation and is the floor, since some answers can be guessed. Retention is the correct
answers as a share of `full`'s. `--arms` and `--concurrency` narrow a run; rate-limited requests are
retried. GLM-5.3 answers every probe of the usual cases after five compactions. `--hard` uses two
dense conversations of about 194k tokens instead; a probe's id names where its answer is (`user`,
`reply`, or the `head`, `middle` or `tail` of a long log). `--run` sends paid requests to the endpoint in `LOCAL_INFERENCE_*`.

## Boundary

- The app's database is opened read-only. Only numbers about a local conversation are printed,
  none are saved, and layer 2 refuses to send one.
- Rejected: using the production estimator as the yardstick, which would hide its own error.
