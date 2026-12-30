"""Disposable Hindsight 1.3.2 transfer replay. Run with Python 3.11+ and -I.

Only isolated fixtures on 127.0.0.1 with separate local workers and synthetic
embeddings. --synthetic selects 38173 (LLM off), --synthetic-llm selects 38175
(local extraction). This script cannot verify model or storage isolation. No
archives, input files, credentials, proxy settings or redirects are accepted.
The instance owner must discard its storage after the run, including ZIPs.
"""

import io
import json
import re
import sys
import time
import zipfile
from collections import Counter
from http.client import HTTPConnection
from urllib.parse import quote, urlsplit
from uuid import uuid4

API = "/v1/default"
BANKS = API + "/banks"
FLAGS = "include_data=true&include_bank_config=false&include_history=false"
LIMIT = 4 << 20
PORTS = {"--synthetic": 38173, "--synthetic-llm": 38175}
PORT = None


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def request(method, path, body=None, media="application/json", status=200):
    # No proxy, redirects, automatic auth or trust in a URL from a job result.
    require(PORT in PORTS.values(), "explicit opt-in required")
    conn = HTTPConnection("127.0.0.1", PORT, timeout=30)
    try:
        if isinstance(body, dict):
            body = json.dumps(body, separators=(",", ":"), ensure_ascii=False).encode()
        conn.request(method, path, body, {"Content-Type": media})
        reply = conn.getresponse()
        require(reply.status == status, f"{method} returned HTTP {reply.status}")
        raw = reply.read(LIMIT + 1)
        require(len(raw) <= LIMIT, "oversized response")
        return raw if media == "application/zip" else json.loads(raw)
    finally:
        conn.close()


def absent(bank):
    found = request("GET", f"{BANKS}?q={bank}&limit=1")
    return found["total"] == 0 and found["banks"] == []


def transfer(bank, step, data=None, target=None):
    path = f"{BANKS}/{bank}/transfer/{step}?{FLAGS}"
    media = "application/json"
    if target:
        path += f"&mode=restore&target_bank_id={target}"
        boundary = uuid4().hex
        media = f"multipart/form-data; boundary={boundary}"
        data = (
            f'--{boundary}\r\nContent-Disposition: form-data; name="file"; filename="trial.zip"\r\n'
            'Content-Type: application/zip\r\n\r\n'
        ).encode() + data + f"\r\n--{boundary}--\r\n".encode()
    started = time.monotonic()
    op = request("POST", path, data, media, status=202)["operation_id"]
    require(re.fullmatch(r"[a-z0-9-]{1,80}", op), "unexpected operation identifier")
    while time.monotonic() - started < 60:
        result = request("GET", f"{BANKS}/{bank}/operations/{op}")
        require(result["operation_id"] == op, "job mismatch")
        if result["status"] == "completed":
            break
        require(result["status"] in ("pending", "processing", "running"), "transfer failed")
        time.sleep(0.1)
    else:
        raise TimeoutError("transfer pending")
    result = result["result_metadata"]
    if not target:
        url = urlsplit(result["download_url"])
        require(not url.netloc and not url.query and not url.fragment and not url.scheme, "unexpected download URL")
        expected = API + "/files/download/" + quote(result["storage_key"], safe="/")
        require(url.path == expected and ".." not in url.path, "unexpected download route")
        data = request("GET", url.path, media="application/zip")
        require(len(data) == result["byte_size"], "wrong size")
    return data, round((time.monotonic() - started) * 1000), op


def page(path):
    data = request("GET", path + ("&" if "?" in path else "?") + "limit=100")
    require(data["total"] == len(data["items"]) <= 100, "incomplete page")
    return data["items"]


def snapshot(bank, approved):
    """Key by local revision and stable evidence, never by a remote unit ID."""
    root = f"{BANKS}/{bank}"
    docs = page(root + "/documents")
    require(len(docs) == len(approved) and {doc["id"] for doc in docs} == approved.keys(), "wrong document set")
    chunks = {}
    for rev, (speaker, text) in approved.items():
        doc = request("GET", root + "/documents/" + rev)
        require(doc["bank_id"] == bank and doc["id"] == rev and doc["original_text"] == text,
                "changed approved revision")
        require(doc["retain_params"]["context"] == speaker, "changed speaker")
        rows = page(root + f"/documents/{rev}/chunks")
        require(len(rows) == 1 and rows[0]["bank_id"] == bank and rows[0]["document_id"] == rev
                and rows[0]["chunk_text"] == text, "missing or mixed chunk")
        chunks[rev] = rows[0]["chunk_id"]
    result = {}
    for row in page(root + "/memories/list?state=valid"):
        key = (row["document_id"], row["fact_type"], row["text"])
        require(key[0] in approved and row["chunk_id"] == chunks[key[0]] and row["state"] == "valid"
                and key[1] in ("world", "experience") and key[2].strip() and not row.get("source_memory_ids")
                and row["id"] and key not in result, "unresolved or duplicated evidence")
        result[key] = (row["id"], row["chunk_id"], row["context"])
    require({k[0] for k in result} == approved.keys(), "missing evidence")
    require(len({v[0] for v in result.values()}) == len(result), "ambiguous unit IDs")
    return result


def inspect_archive(data, bank, approved, units, export_id):
    """Inspect only this process's small, in-memory ZIP. Never extract it to disk."""
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        names = archive.namelist()
        require(len(set(names)) == len(names) <= 32 and sum(i.file_size for i in archive.infolist()) <= LIMIT,
                "duplicate or oversized archive")
        allowed = {"manifest.json", "data/async_operations.json"}
        empty = {"data/invalidated_memory_units.json", "data/graph_maintenance_queue.json",
                 "data/entity_maintenance_queue.json", "mental_models.json", "mental_model_history.json",
                 "knowledge_pages.json"}
        docs = [name for name in names if re.fullmatch(r"documents/[0-9]+\.json", name)]
        require(set(names) == allowed | empty | set(docs), "unexpected archive member")
        parts = {name: archive.read(name) for name in names}
    manifest = json.loads(parts["manifest.json"])
    require(manifest["source_bank_id"] == bank and manifest["scope"] == {
        "data": True, "bank_config": False, "history": False
    }, "wrong export scope")
    require(manifest["document_count"] == len(docs) == len(approved)
            and manifest["fact_count"] == len(units), "manifest count mismatch")
    require(all(json.loads(parts[path]) == [] for path in empty), "unexpected derived or queued content")
    operations = json.loads(parts["data/async_operations.json"])
    # The export includes its own operation, still 'processing' at snapshot time.
    for op in operations:
        own = op["operation_type"] == "export_bank" and op["operation_id"] == export_id
        require(op["bank_id"] == bank and (own or op["status"] == "completed"), "pending foreign work")
    seen, witnesses = set(), set()
    for path in docs:
        row = json.loads(parts[path])
        rev = row["id"]
        require(rev in approved and rev not in seen, "unexpected revision")
        seen.add(rev)
        by, text = approved[rev]
        require(row["original_text"] == text and row["retain_params"]["context"] == by
                and row["chunks"] == [{"chunk_index": 0, "chunk_text": text}], "document drift")
        for fact in row["facts"]:
            key = (rev, fact["fact_type"], fact["text"])
            require(key in units and key not in witnesses and fact["source_id"] == units[key][0]
                    and fact["chunk_index"] == 0 and fact["context"] == units[key][2],
                    "archive source mismatch")
            witnesses.add(key)
    require(seen == approved.keys() and witnesses == units.keys(), "omitted evidence")
    return parts, len(operations)


def replay():
    source, target = ["v-restore-" + uuid4().hex for _ in range(2)]
    approved = {
        uuid4().hex: ("lead", "Atlas ships on Monday."),
        uuid4().hex: ("assistant", "I propose Sunday for Beacon."),
    }
    owned = []
    summary = {}
    try:
        require(source != target and absent(source) and absent(target), "collision")
        root = f"{BANKS}/{source}"
        marker = "trial-" + uuid4().hex
        info = request("PUT", root, {"name": marker, "enable_observations": False})
        require(info["bank_id"] == source and info["name"] == marker, "creation mismatch")
        owned.append(source)
        require(not absent(source), "unexpected bank search behavior")

        # Synchronous ingestion isolates transfer from async retain retries.
        started = time.monotonic()
        tokens = []
        for rev, (by, text) in approved.items():
            body = {"async": False, "items": [{
                "document_id": rev, "content": text, "context": by, "timestamp": "unset",
            }]}
            receipt = request("POST", root + "/memories", body)
            require(receipt["success"] and receipt["bank_id"] == source and receipt["items_count"] == 1,
                    "retain failed")
            tokens.append((receipt.get("usage") or {}).get("total_tokens"))
        summary["retain_ms"] = round((time.monotonic() - started) * 1000)
        summary["retain_tokens"] = tokens
        original = snapshot(source, approved)
        archive, summary["export_ms"], original_job = transfer(source, "export")
        old, summary["archived_operations"] = inspect_archive(archive, source, approved, original, original_job)
        summary["zip_bytes"] = len(archive)
        summary["documents"] = len(approved)
        summary["units"] = len(original)
        summary["verbatim_units"] = sum(text == approved[rev][1] for rev, _, text in original)

        require(absent(target), "target collision")
        _, summary["restore_ms"], _ = transfer(source, "import", archive, target)
        owned.append(target)
        restored = snapshot(target, approved)
        jobs = request("GET", f"{BANKS}/{target}/operations?limit=100")
        require(jobs["bank_id"] == target and jobs["total"] == len(jobs["operations"]), "incomplete job audit")
        summary["restored_jobs"] = dict(Counter(op["status"] for op in jobs["operations"]))
        require(original.keys() == restored.keys(), "witness drift")
        require(all(original[k][2] == restored[k][2] for k in original), "unit context drift")
        summary["regenerated_units"] = sum(original[k][0] != restored[k][0] for k in original)
        summary["regenerated_chunks"] = len({v[1] for v in restored.values()} - {v[1] for v in original.values()})

        # Fence locally first. Delete from the source only. The copy and old
        # archive should still contain the revision and must stay quarantined.
        removed = next(iter(approved))
        survivors = {key: pair for key, pair in approved.items() if key != removed}
        started = time.monotonic()
        receipt = request("DELETE", root + "/documents/" + removed)
        summary["delete_ms"] = round((time.monotonic() - started) * 1000)
        require(receipt["success"] and receipt["document_id"] == removed, "deletion failed")
        request("GET", root + "/documents/" + removed, status=404)
        require(not page(root + "/memories/list?document_id=" + removed), "active unit after deletion")
        remaining = snapshot(source, survivors)
        require(snapshot(target, approved) == restored, "copy changed during source deletion")

        fresh, summary["reexport_ms"], job = transfer(source, "export")
        summary["post_delete_zip_bytes"] = len(fresh)
        new, summary["post_delete_operations"] = inspect_archive(fresh, source, survivors, remaining, job)
        for label, parts in (("old", old), ("post_delete", new)):
            markers = [removed.encode(), approved[removed][1].encode()]
            for k, (unit, chunk, _) in original.items():
                if k[0] == removed:
                    markers.extend([k[2].encode(), unit.encode(), chunk.encode()])
            summary[label + "_residue"] = [name for name, raw in parts.items() if any(m in raw for m in markers)]
        require(summary["old_residue"] and not summary["post_delete_residue"], "erasure check failed")
        # A stale archive must fail a fresh ledger check *before* upload.
        try:
            inspect_archive(archive, source, survivors, remaining, original_job)
        except ValueError as exc:
            require(str(exc) == "manifest count mismatch", "unexpected rejection")
            summary["stale_restore_blocked"] = True
        else:
            raise ValueError("stale archive accepted")
    finally:
        errors = []
        for bank in reversed(owned):
            try:
                require(request("DELETE", f"{BANKS}/{bank}")["success"] and absent(bank), "cleanup failed")
            except Exception:
                errors.append(bank)
        require(not errors, "check cleanup of synthetic banks: " + ", ".join(errors))
    summary["banks_removed"] = len(owned)
    print(json.dumps(summary, sort_keys=True))


if __name__ == "__main__":
    if not sys.flags.isolated or len(sys.argv) != 2 or sys.argv[1] not in PORTS:
        raise SystemExit("python3 -I scripts/memory-trial/restore.py --synthetic or --synthetic-llm")
    PORT = PORTS[sys.argv[1]]
    require(request("GET", "/openapi.json")["info"]["version"] == "1.3.2", "wrong provider")
    replay()
