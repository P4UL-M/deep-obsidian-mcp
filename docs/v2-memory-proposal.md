# Native agent memory

**Decision, 31 December 2026.** Deep Obsidian owns memory. Hindsight is an
external reference and a separately run benchmark. It never handles runtime
contributions, storage, ranking or fallback. A configurable model selects
structured assertions from approved evidence. Model choice is an experiment
with measurable costs, independent of the memory engine.

A conversation agent can use memory without opening a note. Suppose a user
corrects a Friday delivery date to Monday. Receipt of the correction retires
the old answer immediately. While the replacement waits for inference, a
reader may find nothing. Once the worker validates and indexes the correction,
the answer contains Monday, its speaker, its status and the new receipt.
A proposed alternative stays attributed to the assistant. Each returned
value must be recoverable from the approved contribution at the cited revision.

## Ownership and access

* The authenticated adapter resolves a single stable destination and the
  approved visible delta. One profile belongs to that vault across aliases
  and contributors. Projects narrow retrieval within a profile. Consent,
  principal, speaker, message identity and revision lineage come from the host.
* The server owns authorization. Default recall spans the currently readable
  vaults intersected with the intended audience. Revocation fences retrieval
  and worker publication. Reused mount names require a new storage identity.
* The foreground agent reads and authors notes. Optional note references
  require authenticated operation receipts and live revision checks. Only
  an explicit `load_knowledge` request may combine notes and facts.
  The recall response contains structured evidence and optional pointers.
* Durable capture hands off to an asynchronous worker. Generation belongs
  to extraction. Recall can encode a query, then consults prior projections.
  Failures, timeouts and bounded searches must remain visible.

## Success criteria

Track provenance and attribution separately from relevance. Test independent
FR/EN queries, corrections, uncertainty, preferences, experiences, timeline,
entity joins, deletion, restart and disjoint audiences. Record costs per
contribution and query. Compare retrieval modes on identical turns and
receipts. Evaluate link utility with an explicit note read in both arms.
The [delivery plan](v2-memory-implementation-plan.md) records current limits.
