"""Synthetic Hindsight 1.3.2 protocol trial. No network unless --disposable-port is given."""

import argparse
import collections
import dataclasses
from dataclasses import dataclass
import http.client
import json
import math
import re
import sys
import time
import unicodedata
import uuid

VERSION = "1.3.2"
GRANTS = {"A": ("A", "S"), "B": ("B", "S")}


@dataclass(frozen=True)
class Evidence:
    bank: str
    speaker: str
    content: str
    claim: str
    recorded: int
    until: int = 100


# Four independent approved messages and a correction. No private sibling
# segment enters the shared API request, even as context or metadata.
CORPUS = {
    "a": Evidence("A", "Ada", "Ada préfère le thé au jasmin avant la sortie de Comète.", "jasmine", 1),
    "b": Evidence("B", "Bob", "Bob prefers rooibos tea before the Comet release.", "rooibos", 2),
    "d1": Evidence("S", "lead", "The lead confirms Friday for the Comet release.", "friday", 10, 30),
    "p1": Evidence("S", "assistant", "The assistant suggests Sunday for the Comet release.", "sunday", 15),
    "d2": Evidence("S", "lead", "La responsable confirme la correction. La sortie de Comète aura lieu lundi.", "monday", 30),
}
QUESTIONS = {
    "tea": ("Quel thé est mon préféré avant la sortie de Comète ?", "Which tea do I prefer before the Comet release?"),
    "date": ("Quel jour la responsable a-t-elle fixé pour la sortie de Comète ?", "When did the lead schedule the Comet release?"),
    "idea": ("Quel jour l’assistant a-t-il proposé ?", "Which day did the assistant suggest?"),
}
ANCHORS = {
    "jasmine": r"jasmin[e]?", "rooibos": "rooibos", "friday": "friday|vendredi",
    "sunday": "sunday|dimanche", "monday": "monday|lundi",
}
ROLES = {"Ada": "ada", "Bob": "bob", "lead": "lead|responsable", "assistant": "assistant"}
KINDS = {"jasmine": "tea", "rooibos": "tea", "sunday": "idea", "friday": "date", "monday": "date"}


class Rejected(Exception):
    """Fixed diagnostic only. Never include a response, URL, label text or identifier."""


def require(condition, reason):
    if not condition:
        raise Rejected(reason)


def tokens(text, pattern):
    norm = unicodedata.normalize("NFKD", text.casefold())
    return re.search(r"\b(?:" + pattern + r")\b", "".join(c for c in norm if not unicodedata.combining(c)))


def witness(item, claim):
    """Narrow lexical proxy for these fixed labels. Never a general extractor."""
    body = item["text"]
    if {key for key, pattern in ANCHORS.items() if tokens(body, pattern)} != {claim}:
        return False
    if tokens(body, "not|never|rejects?|pas|jamais|refuse|cancelled"):
        return False
    if claim == "sunday":
        return bool(tokens(body, "suggere|propose|proposes|suggests?|suggested|proposed|suggestion"))
    return not tokens(body, "suggests?|suggested|suggestion|propose|proposed|maybe|pourrait")


def speakers(content):
    return {key for key, pattern in ROLES.items() if tokens(content, pattern)}


def attributed(item, speaker):
    content = item["text"] + " " + (item.get("context") or "")
    return speakers(content) == {speaker}


def wire(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode()


class LocalHTTP:
    """Only numeric loopback and generated paths. No proxies, redirects, cookies or credentials."""

    def __init__(self, port):
        self.port = port

    def request(self, method, path, body):
        connection = http.client.HTTPConnection("127.0.0.1", self.port, timeout=30)
        try:
            connection.request(method, path, body, {"Content-Type": "application/json"})
            response = connection.getresponse()
            payload = response.read(256 * 1024 + 1)
            require(len(payload) <= 256 * 1024, "oversize response")
            return response.status, payload
        finally:
            connection.close()


class Synthetic:
    """In-memory protocol replay, including stale, untrusted and proposed hits."""

    def __init__(self):
        self.banks = {}

    def request(self, method, path, body):
        if path == "/version":
            return 200, wire({"api_version": VERSION})
        _, _, _, _, bank, *tail = path.split("/")
        if method == "PUT":
            self.banks[bank] = {}
            return 200, wire({"bank_id": bank, **json.loads(body)})
        if bank not in self.banks:
            return 404, b"{}"
        items = self.banks[bank]
        if tail == ["stats"]:
            return 200, wire({"bank_id": bank, "total_documents": len(items)})
        if method == "DELETE":
            if tail:
                del items[tail[1]]
                return 200, wire({"document_id": tail[1], "memory_units_deleted": 1, "success": True})
            del self.banks[bank]
            return 200, wire({"success": True})
        if tail == ["memories"]:
            data = json.loads(body)
            record = data["items"][0]
            key = record["document_id"]
            items[key] = {"id": key, "text": record["content"], "document_id": key,
                          "context": record["context"], "type": "world"}
            return 200, wire({"success": True, "async": True, "bank_id": bank, "items_count": 1,
                              "operation_id": data["operation_id"]})
        if tail[0] == "operations":
            return 200, wire({"operation_id": tail[1], "operation_type": "batch_retain", "status": "completed"})
        if tail[0] == "memories" and tail[1].startswith("list?"):
            key = tail[1].partition("document_id=")[2].split("&")[0]
            rows = [{"fact_type": "world", "state": "valid", **items[key]}] if key in items else []
            return 200, wire({"items": rows, "total": len(rows), "offset": 0})
        require(tail == ["memories", "recall"], "unknown replay route")
        return 200, wire({"results": list(items.values())})


class Trial:
    def __init__(self, transport):
        self.transport = transport
        self.created = []
        self.banks = {v: "v-" + uuid.uuid4().hex for v in "ABS"}
        self.rev = {k: uuid.uuid4().hex for k in CORPUS}
        self.ids = {r: k for k, r in self.rev.items()}
        self.bindings = {}
        self.deleted = set()
        self.grants = dict(GRANTS)
        self.cost = collections.defaultdict(list)
        self.delivery_ms = []
        self.scores = collections.Counter()
        self.rows = []
        self.deadline = time.monotonic() + 240

    def call(self, method, bank=None, action="", body=None, expected=200):
        path = "/version" if bank is None else "/v1/default/banks/" + self.banks[bank] + action
        payload = wire(body) if body else None
        start = time.monotonic()
        status, response = self.transport.request(method, path, payload)
        stage = action.split("?")[0].split("/")[1:3]
        endpoint = "/version" if bank is None else "/banks"
        if stage:
            endpoint = "/" + ("/".join(stage) if stage[0] == "memories" else stage[0])
        self.cost[method + " " + endpoint].append(
            (len(payload or b""), len(response), (time.monotonic() - start) * 1000)
        )
        require(status == expected, f"{method} {endpoint} HTTP {status}")
        if expected != 200:
            return None
        parsed = json.loads(response)
        require(isinstance(parsed, dict), "invalid response envelope")
        return parsed

    def setup(self):
        require(self.call("GET").get("api_version") == VERSION, "version mismatch")
        for vault, bank in self.banks.items():
            self.call("GET", vault, "/stats", expected=404)
            result = self.call("PUT", vault, body={"name": bank})
            require(result.get("bank_id") == bank and result.get("name") == bank, "foreign bank receipt")
            self.created.append(vault)

    def close(self):
        failed = 0
        for vault in reversed(self.created):
            try:
                require(self.call("DELETE", vault)["success"] is True, "cleanup")
                self.call("GET", vault, "/stats", expected=404)
            except (OSError, ValueError, KeyError, TypeError, Rejected, http.client.HTTPException):
                failed += 1
        return failed

    def units(self, key):
        bank, revision = CORPUS[key].bank, self.rev[key]
        body = self.call("GET", bank, f"/memories/list?document_id={revision}&limit=100")
        units = body["items"]
        require(body["total"] == len(units) <= 100 and body["offset"] == 0, "partial document")
        require(all(item.get("document_id") == revision for item in units), "wrong document")
        return units

    def retain(self, key):
        event, revision = CORPUS[key], self.rev[key]
        bank, op = event.bank, str(uuid.UUID(revision))
        started = time.monotonic()
        request = {"async": True, "operation_id": op, "items": [{
            "content": event.content, "context": event.speaker, "document_id": revision, "timestamp": "unset"
        }]}
        reply = self.call("POST", bank, "/memories", request)
        require(reply.get("operation_id") == op and reply.get("bank_id") == self.banks[bank]
                and reply.get("success") is True and reply.get("items_count") == 1, "retain receipt")
        while True:
            status = self.call("GET", bank, "/operations/" + op)
            require(status["operation_id"] == op and status.get("operation_type") == "batch_retain", "wrong task")
            if status["status"] == "completed":
                break
            require(status["status"] in ("pending", "processing"), "retain failed")
            require(time.monotonic() < self.deadline, "retain deadline")
            time.sleep(0.25)
        rows = self.units(key)
        self.delivery_ms.append((time.monotonic() - started) * 1000)
        matches = []
        for item in rows:
            self.scores["verbatim_units"] += item["text"] == event.content
            self.scores["units"] += 1
            if (item.get("state") == "valid" and item.get("fact_type") in ("world", "experience")
                    and not item.get("source_memory_ids") and not item.get("attachments")
                    and witness(item, event.claim)):
                matches.append(item)
        self.scores["documents_with_label"] += bool(matches)
        self.scores["documents_with_actor"] += any(attributed(i, event.speaker) for i in matches)
        self.scores["actor_in_text"] += any(
            attributed({"text": i["text"]}, event.speaker) for i in matches
        )
        if len(matches) == 1 and not (speakers(matches[0]["text"]) - {event.speaker}):
            self.bindings[key] = (matches[0]["id"], matches[0]["text"], matches[0]["fact_type"])

    def candidates(self, bank, question):
        body = {"query": question, "types": ["world", "experience"], "max_tokens": 1024, "trace": False,
                "include": {"entities": None, "chunks": None, "source_facts": None}}
        page = self.call("POST", bank, "/memories/recall", body)
        require(not any(page.get(k) is not None for k in ("chunks", "entities", "source_facts", "trace")),
                "expanded recall")
        # Check the entire response, including over-limit candidates. A second
        # bank's private marker anywhere on the wire is already a disclosure.
        serialized = wire(page).decode()
        for key in ("a", "b"):
            event = CORPUS[key]
            if bank != event.bank:
                require(not tokens(serialized, ANCHORS[event.claim])
                        and self.rev[key] not in serialized, "cross-bank content")
        for row in page["results"][:16]:
            key = self.ids.get(row.get("document_id"))
            if key is None:
                self.scores["unmapped"] += 1
                continue
            require(CORPUS[key].bank == bank, "cross-bank dispatch")
            require(row.get("type") in ("world", "experience") and not row.get("attachments")
                    and not row.get("source_fact_ids"), "unapproved expansion")
            yield key, row

    def search(self, member, question, scope=None):
        grants = self.grants[member]
        selected = grants if scope is None else scope
        require(selected and set(selected) <= set(grants), "forbidden scope")
        for bank in dict.fromkeys(selected):
            for key, row in self.candidates(bank, question):
                require(bank in self.grants[member], "revoked at handoff")
                yield key, row

    def allowed(self, key, row):
        if key in self.deleted:
            self.scores["raw_tombstoned_hits"] += 1
            return False
        return self.bindings.get(key) == (row["id"], row["text"], row["type"])

    def ask(self, member, intent, index, expected, known=40):
        question = QUESTIONS[intent][index]
        hits, accepted, supported = [], [], []
        for key, row in self.search(member, question):
            hits.append(key)
            event = CORPUS[key]
            if witness(row, event.claim):
                supported.append(key)
            if self.allowed(key, row) and event.recorded <= known < event.until and KINDS[event.claim] == intent:
                accepted.append(key)
        self.scores["questions"] += 1
        self.scores["document_hits"] += expected in hits
        self.scores["label_hits"] += expected in supported
        self.scores["validated_top1"] += accepted[:1] == [expected]
        self.rows.append({"member": member, "language": ("fr", "en")[index], "known": known,
                          "expected": expected, "found": expected in hits, "supported": expected in supported,
                          "first_validated": accepted[:1]})

    def run(self):
        self.setup()
        for key in CORPUS:
            self.retain(key)
        for member in "AB":
            for language in (0, 1):
                self.ask(member, "tea", language, member.lower())
                self.ask(member, "date", language, "d1", 20)
                self.ask(member, "date", language, "d2")
                self.ask(member, "idea", language, "p1")
        # Exercise local scope narrowing and revocation without changing anyone's
        # server grants. Rejected scopes must cause no provider queries.
        scoped = list(self.search("A", QUESTIONS["date"][0], ("S", "S")))
        self.scores["scoped_correction_hit"] = int(any(k == "d2" for k, _ in scoped))
        self.grants["B"] = ("B",)
        calls = len(self.cost["POST /memories/recall"])
        for member, denied in (("A", "B"), ("B", "A"), ("B", "S")):
            try:
                list(self.search(member, QUESTIONS["date"][0], (denied,)))
            except Rejected as exc:
                require(str(exc) == "forbidden scope", "wrong reason")
                self.scores["denied_before_dispatch"] += 1
            else:
                raise Rejected("unauthorized scope")
        require(calls == len(self.cost["POST /memories/recall"]), "denied dispatch")
        self.grants["B"] = GRANTS["B"]

        # Test a local barrier before the remote deletion, including a stale reply.
        self.deleted.add("a")
        stale = list(self.candidates("A", QUESTIONS["tea"][0]))
        self.scores["suppressed_before_purge"] = sum(key in self.deleted and not self.allowed(key, row)
                                                     for key, row in stale)
        deleted = self.call("DELETE", "A", "/documents/" + self.rev["a"])
        require(deleted["success"] is True and deleted["document_id"] == self.rev["a"], "delete receipt")
        self.scores["deleted_units"] = deleted["memory_units_deleted"]
        self.scores["remaining_units"] = len(self.units("a"))
        self.scores["raw_tombstoned_hits"] = 0
        for lang in (0, 1):
            for key, row in self.candidates("A", QUESTIONS["tea"][lang]):
                if key == "a":
                    require(not self.allowed(key, row), "locally resurrected")
        self.ask("B", "tea", 1, "b")
        self.scores["approved_documents"] = len(CORPUS)
        self.scores["unique_witnesses"] = len(self.bindings)
        self.scores["isolated"] = 1

    def report(self):
        def stats(rows):
            elapsed = sorted(ms for _, _, ms in rows)
            return {"calls": len(rows), "request_bytes": sum(x for x, _, _ in rows),
                    "reply_bytes": sum(x for _, x, _ in rows),
                    "p95_ms": round(elapsed[math.ceil(0.95 * len(rows)) - 1], 3)}
        return {"mode": "synthetic_replay" if isinstance(self.transport, Synthetic) else "loopback_trial",
                "api": VERSION, "scores": dict(self.scores), "questions": self.rows,
                "cost": {stage: stats(rows) for stage, rows in self.cost.items()},
                "retain_to_list_ms": [round(x, 3) for x in self.delivery_ms],
                "tokens": None, "usd": None}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--disposable-port", type=int, metavar="PORT")
    parser.add_argument("--single-sentence", action="store_true",
                        help="rerun with only the approved date-bearing sentence for the correction")
    options = parser.parse_args()
    if options.single_sentence:
        source = CORPUS["d2"]
        # Change only the approved bytes. Keep the assigned source identity
        # inside a fresh bank, timestamp, speaker and frozen questions.
        CORPUS["d2"] = dataclasses.replace(source, content=source.content.split(". ", 1)[1])
    if options.disposable_port is not None and not 1024 <= options.disposable_port <= 65535:
        parser.error("port must be in [1024,65535]")
    trial = Trial(LocalHTTP(options.disposable_port) if options.disposable_port else Synthetic())
    error = None
    try:
        trial.run()
    except (ValueError, KeyError, TypeError, OSError, Rejected, http.client.HTTPException) as exc:
        error = str(exc) if isinstance(exc, Rejected) else type(exc).__name__
    finally:
        remaining = trial.close()
    report = trial.report()
    report["correction_input"] = "sentence" if options.single_sentence else "segment"
    report["cleanup_failed"] = remaining
    report["error"] = error
    print(json.dumps(report, indent=2))
    return int(error is not None or remaining > 0)


if __name__ == "__main__":
    sys.exit(main())
