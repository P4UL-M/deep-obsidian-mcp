"""Opt-in, synthetic, in-memory transfer-format check. See docs/memory-provider-trial.md."""

import asyncio
import hashlib
import io
import sys
import tempfile
import zipfile
from datetime import UTC, datetime
from pathlib import Path

# Only these three pure modules from Hindsight 1.3.2. Do not initialize the
# Hindsight package, its configuration, workers, database, or network stack.
PIN = {
    "stored_dates.py": "a044aa0651b2272c7e54454cf59ec0f0ee8a5a3361a3e6a2cabcbd877e13114f",
    "transfer/schema.py": "cd40075265ad67b79ef3fbb802cc75ddb875c347dc24a256372c95e3272a01ad",
    "transfer/stream_archive.py": "a831cbc71ef92e29b8d22acabeaeda1262a113e5e25c5d2857ab1554f78de5ec",
}
REVISION = "00112233445566778899aabbccddeeff"


async def replay():
    from trial_engine.transfer.schema import (
        TransferChunk,
        TransferDocument,
        TransferFact,
        TransferManifest,
        TransferScopeManifest,
    )
    from trial_engine.transfer.stream_archive import ZipStreamer

    stamp = datetime(2026, 1, 1, tzinfo=UTC)
    scope = TransferScopeManifest(data=True, bank_config=False, history=False)
    manifest = TransferManifest(
        archive_type="bank",
        source_bank_id="v-shared",
        exported_at=stamp,
        document_count=1,
        fact_count=1,
        scope=scope,
    )
    doc = TransferDocument(
        id=REVISION,
        original_text="Reportons à lundi.",
        chunks=[TransferChunk(chunk_index=0, chunk_text="Reportons à lundi.")],
        facts=[TransferFact(text="Release is on Monday", fact_type="world", chunk_index=0)],
    )
    zip_writer = ZipStreamer()
    archive = io.BytesIO()
    for name, model in [("documents/000000.json", doc), ("manifest.json", manifest)]:
        async for part in zip_writer.write_file_bytes(name, model.model_dump_json().encode(), dt=stamp):
            archive.write(part)
    archive.write(zip_writer.finish())

    # Exercise the same per-document decoding as the importer, without a DB.
    with zipfile.ZipFile(archive) as reader:
        restored = TransferManifest.model_validate_json(reader.read("manifest.json"))
        extracted = TransferDocument.model_validate_json(reader.read("documents/000000.json"))
        if restored != manifest or extracted != doc or reader.testzip() is not None:
            raise ValueError("archive round-trip mismatch")
    print(f"ZIP bytes={len(archive.getvalue())}, documents={restored.document_count}, facts={restored.fact_count}")


def main(source):
    with tempfile.TemporaryDirectory() as temp:
        for name, digest in PIN.items():
            body = (source / name).read_bytes()
            if hashlib.sha256(body).hexdigest() != digest:
                raise ValueError(f"unrecognized public source: {name}")
            target = Path(temp, "trial_engine", name)
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(body)
        sys.path.insert(0, temp)
        asyncio.run(replay())


if __name__ == "__main__":
    if not sys.flags.isolated or len(sys.argv) != 2:
        raise SystemExit("python3 -I archive.py PATH_TO_PINNED_ENGINE_SOURCE")
    main(Path(sys.argv[1]))
