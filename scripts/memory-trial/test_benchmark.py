"""Only the offline transport is instantiated. Run with python3 -I -B."""

import json
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import benchmark as bench


class Faults(bench.Synthetic):
    """Apply a single response mutation after creating the response."""

    def __init__(self, mutate):
        super().__init__()
        self.mutate = mutate

    def request(self, method, path, body):
        status, response = super().request(method, path, body)
        result = json.loads(response)
        self.mutate(method, path, result)
        return status, bench.wire(result)


class ReplayTests(unittest.TestCase):
    def execute(self, transport):
        trial = bench.Trial(transport)
        try:
            trial.run()
            return trial
        finally:
            self.assertEqual(trial.close(), 0)
            self.assertEqual(transport.banks, {})

    def test_scopes_corrections_and_erase(self):
        trial = self.execute(bench.Synthetic())
        self.assertEqual(trial.scores["validated_top1"], 17)
        self.assertEqual(trial.scores["suppressed_before_purge"], 1)
        self.assertEqual(trial.scores["raw_tombstoned_hits"], 0)
        self.assertEqual(trial.scores["denied_before_dispatch"], 3)
        self.assertEqual(len(trial.cost["POST /memories/recall"]), 38)
        for row in trial.rows:
            if row["known"] == 20:
                self.assertEqual(row["first_validated"], ["d1"])
        summary = json.dumps(trial.report())
        for marker in list(trial.banks.values()) + list(trial.rev.values()):
            self.assertNotIn(marker, summary)

    def test_rejects_private_marker_even_beyond_the_consumed_window(self):
        def contaminate(method, path, result):
            if path.endswith("/recall"):
                result["results"] += [{"text": "rooibos"}] * 17

        with self.assertRaisesRegex(bench.Rejected, "cross-bank content"):
            self.execute(Faults(contaminate))

    def test_version_failure_prevents_all_mutations(self):
        def unexpected_version(method, path, result):
            self.assertEqual((method, path), ("GET", "/version"))
            result["api_version"] = "0.0.0"

        with self.assertRaisesRegex(bench.Rejected, "version mismatch"):
            self.execute(Faults(unexpected_version))

    def test_refuses_chunks_even_when_correct_facts_are_also_returned(self):
        def expand(method, path, result):
            if path.endswith("/recall"):
                result["chunks"] = {"x": {"text": "expanded source"}}

        with self.assertRaisesRegex(bench.Rejected, "expanded recall"):
            self.execute(Faults(expand))

    def test_edited_extraction_with_a_valid_remote_id_loses_its_binding(self):
        def change_claim(method, path, result):
            if path.endswith("/recall"):
                for item in result["results"]:
                    if "lundi" in item["text"]:
                        item["text"] = "Vendredi."

        trial = self.execute(Faults(change_claim))
        self.assertEqual(trial.scores["document_hits"], 17)
        self.assertEqual(trial.scores["label_hits"], 13)
        self.assertEqual(trial.scores["validated_top1"], 13)
        self.assertTrue(all(not r["first_validated"] for r in trial.rows if r["expected"] == "d2"))

    def test_direct_assignment_never_promotes_a_proposal(self):
        def promote(method, path, result):
            if "/memories/list?" in path and result["items"]:
                item = result["items"][0]
                if "Sunday" in item["text"]:
                    item["text"] = "The lead approved Sunday."

        trial = self.execute(Faults(promote))
        self.assertNotIn("p1", trial.bindings)
        self.assertEqual(trial.scores["validated_top1"], 13)

    def test_synthetic_foreign_names_keep_their_owner(self):
        trial = bench.Trial(bench.Synthetic())
        bank = trial.banks["B"]
        trial.transport.banks[bank] = {}
        with self.assertRaisesRegex(bench.Rejected, "HTTP 200"):
            trial.setup()
        self.assertEqual(trial.close(), 0)
        self.assertEqual(trial.transport.banks, {bank: {}})


if __name__ == "__main__":
    unittest.main()
