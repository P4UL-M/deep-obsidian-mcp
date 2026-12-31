"""Frozen, synthetic FR/EN acceptance replay against the actual memory-trial CLI.

python3 -I scripts/native-memory/replay.py /absolute/path/to/memory-trial [--paraphrases]
Supply dedicated loopback endpoints via MEMORY_TRIAL_MODEL_URL and
MEMORY_TRIAL_MODEL_NAME. Optional EMBEDDINGS settings use the same prefix.
No retries, generated questions or model judge. A missing result scores zero.
"""

import json
import os
import signal
import statistics
import subprocess
import sys
import tempfile
import time
from urllib.parse import urlsplit


# Message, authenticated role, approved text, question, required words, status.
# Every positive label requires one extractive answer citing exactly its receipt.
CASES = (
    ("m1", "user", "La livraison du projet Lune est prévue vendredi.",
     "Quand aura lieu la livraison du projet Lune ?", ("Lune", "vendredi"), "confirmed"),
    ("m2", "user", "The Orion project delivery is scheduled for Tuesday.",
     "When is the Orion delivery?", ("Orion", "Tuesday"), "confirmed"),
    ("m3", "user", "I prefer weekly summaries in French.",
     "Which language do I prefer for weekly summaries?", ("weekly", "French"), "confirmed"),
    ("m4", "user", "Lors de mon dernier essai, la conversion du fichier Indigo a échoué.",
     "Quel a été le résultat de la conversion Indigo ?", ("Indigo", "échoué"), "confirmed"),
    ("m5", "user", "Priya approved the Canyon maintenance window.",
     "Who approved maintenance for Canyon?", ("Priya", "approved", "Canyon"), "confirmed"),
    ("m6", "assistant_final", "I propose Thursday for the Beacon design review.",
     "Which day did the assistant suggest for the Beacon review?", ("Thursday", "Beacon"), "proposed"),
    ("m7", "user", "Le manuel de l’imprimante Solstice est disponible en italien.",
     "Dans quelle langue est le manuel Solstice ?", ("Solstice", "italien"), "confirmed"),
)
CORRECTION = ("m1", "user", "Nous corrigeons la date. La livraison du projet Lune est prévue lundi.",
              CASES[0][3], ("Lune", "lundi"), "confirmed")
# Second probe set. The evidence and the expected receipts do not change.
PARAPHRASES = (
    "Which weekday was chosen for the moon programme shipment?",
    "À quelle date arrive la commande du programme Orion ?",
    "Quelle langue pour mes bilans chaque semaine ?",
    "Did the last attempt to transform the document work?",
    "Qui a donné son accord pour le créneau de travaux ?",
    "Quand la revue de conception a-t-elle été suggérée ?",
    "Which language is the printer handbook written in?",
)

UNKNOWN = "Who booked the ferry to Capri?"
MAX_LINE = 1 << 20


def child_env():
    env = {"PATH": os.defpath}
    for model in ("MODEL", "EMBEDDINGS"):
        url = f"MEMORY_TRIAL_{model}_URL"
        name = f"MEMORY_TRIAL_{model}_NAME"
        if model == "EMBEDDINGS" and url not in os.environ and name not in os.environ:
            continue
        endpoint = urlsplit(os.environ.get(url, ""))
        if (endpoint.scheme != "http" or endpoint.hostname not in ("127.0.0.1", "::1", "localhost")
                or not endpoint.port or endpoint.username is not None or endpoint.query
                or endpoint.fragment or not os.environ.get(name)):
            raise SystemExit(f"Expected a local {url} and {name}")
        env[url], env[name] = os.environ[url], os.environ[name]
    return env


def run(client):
    timings, scores = {}, {}
    retired, leaks, evidence = [], [], []
    counts = {"jsonl_sent_bytes": 0, "jsonl_received_bytes": 0, "facts_seen": 0,
              "partial_responses": 0, "facts_without_sources": 0, "unverified_origins": 0}

    def call(op, **fields):
        line = (json.dumps({"op": op, **fields}, ensure_ascii=False) + "\n").encode()
        start = time.perf_counter()
        signal.alarm(120)
        try:
            client.stdin.write(line)
            client.stdin.flush()
            raw = client.stdout.readline(MAX_LINE + 1)
        finally:
            signal.alarm(0)
        timings.setdefault(op, []).append((time.perf_counter() - start) * 1000)
        counts["jsonl_sent_bytes"] += len(line)
        counts["jsonl_received_bytes"] += len(raw)
        if len(raw) > MAX_LINE or not raw.endswith(b"\n"):
            raise RuntimeError(f"invalid {op} reply framing")
        return json.loads(raw)

    def store(case, parent=None):
        key, speaker, text = case[:3]
        receipt = (call("correct", id=key, text=text, parent=parent) if parent
                   else call("retain", id=key, text=text, speaker=speaker))
        source = receipt.get("source") if receipt.get("ok") is True else None
        if not (isinstance(source, dict) and source.get("sourceId") and source.get("revision")):
            return None
        evidence.append((source, text, speaker))
        return source

    def probe(label, query, case=None, source=None):
        reply = call("recall", query=query)
        complete = reply.get("partial") is False
        counts["partial_responses"] += reply.get("partial") is True
        facts = reply.get("facts")
        if not isinstance(facts, list):
            scores[label] = {"hit": False, "error": True}
            return False
        counts["facts_seen"] += len(facts)
        rank = literal_rank = None
        for n, fact in enumerate(facts, start=1):
            sources = fact.get("sources") or []
            counts["facts_without_sources"] += not sources
            value = fact.get("value") or ""
            if not any(sources == [receipt] and value and value in text and fact.get("by") == speaker
                       for receipt, text, speaker in evidence):
                counts["unverified_origins"] += 1
            for receipt, word in retired:
                if receipt in sources or word in value.casefold():
                    leaks.append(label)
            if not case or not value:
                continue
            _, by, text, _, words, status = case
            if not all(word.casefold() in value.casefold() for word in words):
                continue
            literal_rank = literal_rank or n
            if (source and value in text and fact.get("status") == status and fact.get("by") == by
                    and sources == [source] and rank is None):
                rank = n
        scores[label] = {"rank": rank, "words_at": literal_rank, "facts": len(facts), "complete": complete}
        return complete and (rank is not None if case else not facts)

    def drain():
        return call("drain") == {"ok": True}

    receipts, commits = {}, []
    for case in CASES:
        receipts[case[0]] = store(case)
        commits.append(drain())
    original = receipts["m1"]
    initial = probe("prior", CASES[0][3], CASES[0], original)
    new = store(CORRECTION, original) if original else None
    corrected = bool(new and new["sourceId"] == original["sourceId"] and new != original)
    if corrected:
        retired.append((original, "vendredi"))
    probe("pending", "vendredi")
    commits.append(drain() if corrected else False)
    active = [CORRECTION, *CASES[1:]]
    receipts["m1"] = new if corrected else None
    if sys.argv[2:] == ["--paraphrases"]:
        active = [(c[0], c[1], c[2], q, *c[4:]) for c, q in zip(active, PARAPHRASES, strict=True)]
    hits = [probe(c[0], c[3], c, receipts[c[0]]) for c in active]
    probe("historical", "vendredi")
    abstained = probe("unanswerable", UNKNOWN)
    correction_checked = initial and corrected and hits[0] and not leaks and all(
        scores[label].get("complete") for label in ("pending", "historical"))
    forgotten = corrected and call("forget", source=new) == {"ok": True}
    if forgotten:
        retired.append((new, "lundi"))
    probe("after_forget", "livraison Lune")
    probe("removed_revision", "lundi")
    probe("old_revision", "vendredi")
    erasure_checked = forgotten and hits[0] and not leaks and all(
        scores[label].get("complete") for label in ("after_forget", "removed_revision", "old_revision"))
    intact = probe("unrelated", CASES[1][3], CASES[1], receipts["m2"])

    return {
        "hits": sum(hits), "possible": len(active),
        "top1": sum(ok and scores[c[0]]["rank"] == 1 for c, ok in zip(active, hits)),
        "drains_ok": sum(commits), "drains_expected": len(commits), "abstained_on_unknown": abstained,
        "old_fact_seen_before_correction": initial, "new_revision_accepted": corrected,
        "forget_acknowledged": forgotten, "leak_probes": leaks, "independent_fact_after_forget": intact,
        "correction_verified": correction_checked,
        "erasure_verified": erasure_checked and not leaks and intact,
        "probes": scores, **counts,
        "latency_ms": {op: {"n": len(t), "median": round(statistics.median(t), 1),
                            "max": round(max(t), 1)} for op, t in timings.items()},
        "provider_tokens": None, "price": None,
    }


def timeout(*_):
    raise TimeoutError("CLI deadline")


if __name__ == "__main__":
    if len(sys.argv) < 2 or sys.argv[2:] not in ([], ["--paraphrases"]) or not os.path.isabs(sys.argv[1]):
        raise SystemExit("python3 -I scripts/native-memory/replay.py /absolute/path/to/memory-trial [--paraphrases]")
    signal.signal(signal.SIGALRM, timeout)
    with tempfile.TemporaryDirectory() as work:
        started = time.perf_counter()
        with subprocess.Popen([sys.argv[1], "--synthetic"], cwd=work, env=child_env(),
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as child:
            try:
                report = run(child)
                child.stdin.close()
                if child.wait(timeout=10) or child.stdout.read(1):
                    raise RuntimeError("unexpected CLI exit or trailing output")
            finally:
                if child.poll() is None:
                    child.kill()
    report["paraphrases"] = bool(sys.argv[2:])
    report["elapsed_ms"] = round((time.perf_counter() - started) * 1000, 1)
    print(json.dumps(report, sort_keys=True))
