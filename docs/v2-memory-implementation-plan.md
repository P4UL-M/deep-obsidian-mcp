# Native memory implementation plan

The [native architecture decision](v2-memory-proposal.md) supersedes provider
selection in earlier proposals. The external comparator runs independently on
fictitious inputs. The durable ledger, the read contract and server permissions
are shared building blocks. The only engine here is Deep Obsidian.

## Scope of this draft

1. **Capture**. A trusted host selects one approved UTF-8 delta, authenticated
   contributor, role and destination. The input transaction verifies live
   authorization and records a scoped receipt, immutable revision and a single
   replacement job. Replays match the digest, parent, scope and trusted dates.
   A correction immediately hides the old head. A tombstone prevents replay.
2. **Projection**. An asynchronous worker takes a 180-second lease and releases
   SQLite before inference. A configurable local model chooses sentences,
   status, kind, dispute group and named mentions. The verifier checks the exact
   evidence bounds, digest, role and literal entities. An optional encoder
   embeds the selected facts. One transaction publishes evidence offsets,
   lexical index, vectors with model identity, entity mentions, preference
   support and model receipt. Failure rolls back publication. A stale worker
   cannot republish erased or replaced evidence. Five attempts exhaust a job.
   A host schedules workers and polls progress. The CLI exposes a deterministic
   single-job drain to inspect the boundary.
3. **Retrieval**. The access contract selects each readable vault once and
   checks grants again before return. The provider filters by vault, optional
   project, recording time and explicitly supplied validity before scoring.
   A bounded scan of 512 candidates combines full-text hits, bilingual term
   matching, compatible embeddings, shared literal entities and time. The
   query may be encoded. No turn extraction or response generation occurs on
   this path. The response carries typed claims, speaker role and source
   revisions. Identical confirmed preferences can share evidence only within
   the same actor, speaker, project and validity interval. Correction or
   forgetting removes that support from the visible snapshot.
4. **Verification**. Run the [replay](../scripts/native-memory/README.md)
   with and without embeddings. Require the exact revision and role, an
   extractive value and expected status for each positive hit. Track partial
   responses and unknown-query abstention separately. The multiuser fixture
   exercises two private profiles, a shared profile, delegated access and
   revocation against the server's control plane. The executable runs in a
   fresh temporary directory. The lower-level worker tests reopen persistent
   state and exercise lease, policy and attribution boundaries.

## Remaining gates

| Area | Evidence required before widening scope |
| --- | --- |
| Capture and operations | An authenticated adapter across real host retries in a sandbox, durable consumer scheduling, bounded retries and repair for exhausted jobs. Demonstrate opt-out and revocation during inference across processes. |
| Attribution and change | Evaluate independent speakers, source-supported experience, trusted event dates, retroactive corrections, complete conflicting groups and paraphrased preferences. Count wrong promotions and loss of evidence separately. |
| Graph and maintenance | Evaluate aliases, person identity, incremental observations, justified causal and temporal edges, and consistency after retraction or restore. Measure each ranking signal on a held-out corpus above the scan budget. |
| Search and privacy | Measure first-hit accuracy, recall at fixed budgets, false positives, latency and resource consumption on unseen mixed-language sessions. Require zero unauthorized results, link metadata leaks and stale or erased citations. Test complete backup restoration with deletion barriers. |
| Notes | Bind validated operation receipts separately. Compare the same questions with and without a pointer and check renamed, modified, deleted and revoked notes. Only explicit knowledge loading may read note contents. |
| Integration | Reuse existing server authentication, mount identities, response fencing and narrow writes. Exercise the external protocol end to end before proposing an opt-in pilot. Keep rollout, weekly reconciliation and operational deployment gated. |

The sandbox has a caller-driven asynchronous worker. There is no installed
background service. The current model selects quotations. It can miss relevant
evidence and misclassify intent. Entity matching uses normalized labels.
The preference projection tracks exact repeated support. More general inference,
identity merging and an evolving persona require further evidence.
