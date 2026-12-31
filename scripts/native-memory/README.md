# Synthetic French and English memory replay

Run [replay.py](replay.py) from the repository root on macOS or Linux using
Python 3.10+ and a prebuilt `memory-trial` binary. Start a dedicated local model
first. Substitute its full chat completions URL, model name and binary path.

```sh
MEMORY_TRIAL_MODEL_URL=http://127.0.0.1:8080/v1/chat/completions \
MEMORY_TRIAL_MODEL_NAME=local-model \
python3 -I scripts/native-memory/replay.py /absolute/path/to/memory-trial
```

For an embedding run, also set `MEMORY_TRIAL_EMBEDDINGS_URL` and
`MEMORY_TRIAL_EMBEDDINGS_NAME`. Both URLs require HTTP, a loopback host and an
explicit port. Use credential-free endpoints. The script starts one
`--synthetic` process in a fresh temporary directory and passes only these
settings and a system PATH. Each JSON Lines exchange has a 120-second deadline.

The fixed corpus covers seven turns, a correction from Friday to Monday and
an explicit forget. The script drains queued work after each contribution
and checks the old date immediately after the correction receipt, before
draining its replacement. All questions and labels are fixed in the script.

## Reading the JSON report

- `hits` counts the seven labelled questions after correction. Each hit needs
  a complete response, a verbatim excerpt containing the required words,
  the expected speaker and status, and exactly the source ID and revision
  returned by the CLI. `top1` counts hits in first place. Per-probe `rank`
  uses those evidence checks. `words_at` checks only the words. Both ranks
  start at one. A partial response earns zero even if a rank is present.
- `abstained_on_unknown` requires a complete empty result for the ferry
  question. `leak_probes` records retired receipts or date words found in
  results. Check `correction_verified` and `erasure_verified` alongside it.
  The erasure check also requires the independent Orion fact to remain visible.
- `latency_ms` reports sample count, median and maximum by CLI operation.
  `elapsed_ms` includes process startup and shutdown. Byte counts cover the
  JSON Lines pipes. The CLI exposes no provider token usage or price, so both
  fields are null.

A completed run can report missed facts or failed checks. Keep the report
with the binary revision, model versions and settings for each comparison.
This small replay measures one synthetic session. It cannot establish model
quality across domains, physical erasure, or isolation between users.
