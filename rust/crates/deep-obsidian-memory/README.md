# Offline fact retrieval experiment

Run from the repository root with synthetic data only.

```sh
cargo test --locked -p deep-obsidian-memory
cargo test --locked -p deep-obsidian-server --test memory_replay -- --nocapture
```

This unpublished crate has no vault backend. Only server tests depend on it.
There is no public MCP tool, capture process, scheduler or production configuration
in this experiment. Ordinary note tools, including `load_knowledge`, retain
their existing contracts. Combined fact and note context belongs exclusively
in a future explicit opt-in request to `load_knowledge`.

## Boundaries

* The server supplies a fresh intersection of readable profiles and the
  intended audience. Multiple aliases share a server-issued vault ID. The
  caller may only narrow access. Storage incarnation, project ownership and
  permission checks stay outside the provider.
* Each provider call sees one authorized profile, the query, cutoffs and a
  result limit. Providers must validate attribution, local evidence and
  erasure barriers **before** projecting a fact. The core cannot detect text
  smuggled inside a fact value or resolve foreign opaque IDs by inspection.
  A fact ID identifies an immutable revision inside a profile. Its evidence
  IDs must resolve inside that same profile.
* Recorded time controls what was known. Valid time controls what applied.
  Both ranges include their lower bound and exclude their upper bound.
  The caller resolves UTC cutoffs once. Keep relative expressions in the
  value when the actual date is unknown.
* The experiment requests up to 16 facts per profile, four simultaneous
  requests and one cooperative two-second deadline. Providers must mark
  truncation, supply complete conflict groups and respect transport limits.
  A failed page has no usable content. A partial page cannot settle a dispute.
  The response names only authorized missing profiles when space permits.
* The packer charges one unit per compact JSON byte, including escapes and
  diagnostics. This is a conservative proxy for byte-level tokenizers.
  Links use spare capacity after selection. The metadata resolver must check
  live rights and freshness without opening notes. Passing `None` skips it.
  Out-of-band data reads need their own authorization and revision checks.

## Reproduce the release case

The lead changes Friday to Monday. An assistant's suggestion retains proposal
status. The procedure requires an explicit read. In the server test both arms
share an indexed temporary note. One arm searches before reading, the other
uses a frozen metadata reference if it fits. The test enters the real MCP
dispatcher for the note calls and verifies the returned bytes. The paired
cost is the compact response size, including recall, discovery and reads.

This is a deterministic contract test on one task. Engine accuracy, multilingual
quality, actual model token counts, confidence bounds and a live binding service
remain open. Keep optional links disabled until the larger paired trial.
