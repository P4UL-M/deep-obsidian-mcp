# Memory provider trial, slice 0b

**Decision deferred.** The [loopback results](../scripts/memory-trial/README.md#live-loopback-comparison)
now cover the pinned API, local extraction, bilingual recall, deletion and a
database transfer. Losing the effective day of a correction blocks adoption.
The sections below describe the earlier wire and archive controls. These
experiments run only on synthetic data and add no service to the application.

## Reproduce

```sh
cargo test --locked -p deep-obsidian-memory --test provider -- --nocapture
```

The optional schema test reads the [public API contract](https://github.com/hindsightai/hindsight/blob/a37f1f3bc7541195ffbb1492b34d957198475698/hindsight-docs/static/openapi.json).
Pin commit `a37f1f3bc7541195ffbb1492b34d957198475698` from release
[1.3.2](https://github.com/hindsightai/hindsight/releases/tag/v1.3.2).
Use a fresh scratch directory for the four public files. The archive probe
requires Python 3.11+ and Pydantic 2. It verifies all three module digests
before importing them in isolation. Both tests run offline after setup.

```sh
trial_dir=$(mktemp -d)
src=https://raw.githubusercontent.com/hindsightai/hindsight/a37f1f3bc7541195ffbb1492b34d957198475698
curl -fsSL "$src/hindsight-docs/static/openapi.json" -o "$trial_dir/openapi.json"
shasum -a 256 "$trial_dir/openapi.json"  # d1eeca290a2b844f7d986a647a8130b4a7f5e9d9c9af3cf0154aa1456d0ff807
HINDSIGHT_TRIAL_SCHEMA="$trial_dir/openapi.json" cargo test --locked -p deep-obsidian-memory --test provider pinned_schema -- --ignored
mkdir "$trial_dir/transfer"
for module in stored_dates.py transfer/schema.py transfer/stream_archive.py
do
  curl -fsSL "$src/hindsight-api-slim/hindsight_api/engine/$module" -o "$trial_dir/$module"
done
python3 -I scripts/memory-trial/archive.py "$trial_dir"
```

## Observed offline

| Boundary | Evidence | Remaining work |
| --- | --- | --- |
| HTTP | Seven routes, response references, selected query parameters and fields from eleven schema models matched the pinned OpenAPI file. | Run these requests against a disposable service with bounded transport bytes, timeouts, disabled redirects and per-bank isolation. |
| Delivery | One simulated lost acknowledgement led to one status check and one document lookup. An older completion and a wrong extraction were withheld after a synthetic correction. Mixed documents, incomplete pages and mismatched receipts failed closed. | Crash a real worker after delivery, race retries and measure remote side effects. |
| Retrieval | A French query with two synthetic hits yielded one approved fact. Compact JSON bytes were 151 out, 355 back, 261 for the local fact array. A changed extraction with a reused ID was withheld. | Freeze multilingual labels before extraction. Include all costs of a local validator. |
| Transfer | Upstream ZIP writer and transfer models round-tripped 792 bytes, one synthetic document and one fact with intact CRC on Python 3.15.2 and Pydantic 2.14.3. Synthetic list replay accepted one unique candidate and rejected duplicates, edits and absence. | Exercise database export, import, ID regeneration, re-embedding and migration of bindings. |
| Erasure | The wire test checks the target document. A simulated local erasure barrier blocks a stale hit after a deletion timeout. | Verify remote purge, pending work, derived observations, traces, archive contents, queued retries and backups. |

## Boundaries for a disposable run

* Use two private vaults and one shared vault. The server resolves stable vault
  identity and checks current grants before dispatch. One canonical ID maps to
  one pre-provisioned bank (`v-` plus ID) under exclusive control. Reserve the
  namespace against aliases. Only send the single approved revision and bounded
  speaker context. Its opaque revision is the document key. Preserve its exact
  approved payload in the ledger. A correction gets a new revision and operation.
* The [async replay lookup](https://github.com/hindsightai/hindsight/blob/a37f1f3bc7541195ffbb1492b34d957198475698/hindsight-api-slim/hindsight_api/engine/memory_engine.py#L24505-L24533)
  checks bank and operation type. Even a completed operation requires matching
  the approved payload and output to the journal. Quarantine unknown outcomes,
  content drift, conflicts and ambiguous source mappings.
* Validate exact evidence spans, role, time and authority off the read path.
  Keep a generation-scoped binding by bank, opaque revision, remote unit,
  claim and witness. Resolve locally with current suppression barriers.
  [Recall](https://github.com/hindsightai/hindsight/blob/a37f1f3bc7541195ffbb1492b34d957198475698/hindsight-api-slim/hindsight_api/api/http.py#L595-L610)
  explicitly disables expansions. Only raw world and experience candidates
  enter validation. Provider text only selects verified local claims. The token
  cap has no exhaustive flag, so the trial reports partial coverage. Test
  observations separately once every source fact can be resolved.
* Fence erasures locally before deleting each immutable document. Check stale
  and mixed-origin units, reprocessing, invalidations, LLM logs and backups.
  [Document deletion](https://github.com/hindsightai/hindsight/blob/a37f1f3bc7541195ffbb1492b34d957198475698/hindsight-api-slim/hindsight_api/engine/memory_engine.py#L11950-L11988)
  has separate trace handling and an in-flight writer race. A successful response
  alone cannot prove erasure.
* Quiesce delivery and checkpoint the matching ledger. For both
  [transfer routes](https://github.com/hindsightai/hindsight/blob/a37f1f3bc7541195ffbb1492b34d957198475698/hindsight-api-slim/hindsight_api/api/http.py#L9151-L9339),
  set `include_data=true&include_bank_config=false&include_history=false`.
  Poll each operation on its submitting bank. Inspect the whole-bank archive
  offline, including archived invalidations and operational rows. Refuse
  webhooks and tombstoned inputs. Use multipart field `file`, mode `restore`,
  a fresh target and isolated storage. Keep workers stopped during validation.
  Reapply local barriers and rebuild mappings using unique validated witnesses
  before allowing reads. The [importer](https://github.com/hindsightai/hindsight/blob/a37f1f3bc7541195ffbb1492b34d957198475698/hindsight-api-slim/hindsight_api/engine/transfer/importer.py#L1349-L1379)
  recreates state under target defaults when bank configuration is omitted.

## Decision gate

Pin model, extraction recipe, embedding model and reranker alongside the API.
The [model-disabled setting](https://github.com/hindsightai/hindsight/blob/a37f1f3bc7541195ffbb1492b34d957198475698/hindsight-api-slim/hindsight_api/config.py#L5026-L5034)
switches ingestion to chunks. A facts trial needs actual extraction.
Against the same labeled private/shared questions, measure retrieval and
attribution accuracy, exact revision coverage, truncation, p95 per stage,
generation and embedding calls, bytes, model usage and re-embedding cost.
Compare before and after transfer and erasure. Block adoption on leakage,
false attribution, lost evidence, resurrection or an unverified exit path.
